#![forbid(unsafe_code)]

mod catalog_service;
mod clean;
mod cli;
mod cli_style;
mod config_io;
mod doctor;
mod export;
mod local_apps;
mod local_pkg;
mod multi_source;
mod ops;
mod paths;
mod runtime;
mod self_update;
mod setup;
mod status;
mod terminal_guard;
mod updates;

use std::env;
use std::fs::{self, File};
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;

use rig_backends::read_os_release;
use rig_core::{AurHelperMode, BackendId, MissingSourceKind, PkgKey, PkgScope, ThemeId, TxRequest};
use rig_exec::{InstanceLock, PtyCommandSpec, run_askpass_client};
use rig_tui::{
    AppState, ColorEnv, ThemeOverride, detect_color_depth, detect_icon_mode, resolve_custom_theme,
    resolve_theme, theme_contrast_warnings,
};
use rustix::fs::{Mode, OFlags};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::EnvFilter;

use crate::catalog_service::{
    CliListOpts, CliTxOpts, HostBackends, TargetRoute, classify_target_route, empty_prefix_error,
    is_arch_host, resolve_pkg_keys, run_cli_aur_search, run_cli_complete, run_cli_info,
    run_cli_list, run_cli_non_arch_tx, run_cli_search, run_cli_tx,
};
use crate::cli::{Commands, HostCliProfile, parse_cli};
use crate::cli_style::{
    BOLD_CYAN, BOLD_GREEN, CYAN, DIM, Tone, clap_color_choice, eprintln_error, fmt_status,
    init_cli_style, paint, pre_scan_cli_color, resolve_color_decision, stdout_styled,
};
use crate::config_io::{load_config, load_custom_themes};
use crate::multi_source::{
    print_shell_completion, run_cli_all_list, run_cli_all_search, run_cli_aur_list,
    run_cli_info_all, run_cli_info_aur, run_cli_install_all, run_cli_install_aur,
    run_cli_remove_all, run_cli_remove_aur, run_cli_update_all, run_cli_update_aur,
};
use crate::paths::{detect_distro_id, resolve_app_paths};
use crate::runtime::{InitialExec, RuntimeContext, TuiSourceMode};
use crate::terminal_guard::{TerminalSession, install_panic_hook};

const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;

fn rotate_log_if_oversized(path: &Path, max_bytes: u64) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_symlink() || meta.len() <= max_bytes {
        return;
    }
    let backup = path.with_extension("log.1");
    let _ = fs::remove_file(&backup);
    let _ = fs::rename(path, &backup);
}

fn init_file_tracing(log_path: Option<&Path>) -> Option<WorkerGuard> {
    let path = log_path?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent);
    }

    rotate_log_if_oversized(path, MAX_LOG_BYTES);

    let fd = rustix::fs::open(
        path,
        OFlags::CREATE | OFlags::APPEND | OFlags::WRONLY | OFlags::NOFOLLOW,
        Mode::from_raw_mode(0o600),
    )
    .ok()?;
    let file = File::from(fd);
    let (non_blocking, guard) = tracing_appender::non_blocking(file);

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(non_blocking)
        .with_ansi(false)
        .try_init();

    Some(guard)
}

fn command_requests_flatpak(cmd: &Option<Commands>) -> bool {
    matches!(
        cmd,
        Some(
            Commands::Search { flatpak: true, .. }
                | Commands::List { flatpak: true, .. }
                | Commands::Info { flatpak: true, .. }
                | Commands::Install { flatpak: true, .. }
                | Commands::Remove { flatpak: true, .. }
                | Commands::Update { flatpak: true, .. }
        )
    )
}

fn non_empty_env(key: &str) -> Option<String> {
    env::var(key).ok()
}

fn env_truthy(key: &str) -> bool {
    match env::var(key) {
        Ok(v) => {
            let trimmed = v.trim();
            !trimmed.is_empty() && trimmed != "0" && !trimmed.eq_ignore_ascii_case("false")
        }
        Err(_) => false,
    }
}

fn resolve_configured_theme(
    theme_id: &ThemeId,
    custom_themes: &[ThemeOverride],
    color_depth: rig_tui::ColorDepth,
) -> (rig_tui::ResolvedTheme, Option<String>) {
    if let ThemeId::Custom(name) = theme_id {
        if let Some(spec) = custom_themes
            .iter()
            .find(|t| t.id.eq_ignore_ascii_case(name))
        {
            match resolve_custom_theme(spec, color_depth) {
                Ok(resolved) => return (resolved, None),
                Err(err) => {
                    return (
                        resolve_theme(&ThemeId::Terminal, color_depth),
                        Some(format!("Invalid custom theme '{name}': {err}")),
                    );
                }
            }
        }
        return (
            resolve_theme(theme_id, color_depth),
            Some(format!(
                "Custom theme '{name}' not found under ~/.config/rig/themes/"
            )),
        );
    }
    (resolve_theme(theme_id, color_depth), None)
}

fn main() -> color_eyre::Result<()> {
    let os_release_path = Path::new("/etc/os-release");
    let os = read_os_release(os_release_path);
    let is_arch = is_arch_host(os_release_path);
    let is_debian = !is_arch && os.matches_family("debian");
    let is_fedora =
        !is_arch && !is_debian && (os.matches_family("fedora") || os.matches_family("rhel"));
    let has_flatpak = rig_backends::FlatpakBackend::probe_system().is_some();
    let cli_profile = HostCliProfile {
        is_arch,
        is_debian,
        is_fedora,
        has_flatpak,
    };
    let args_os: Vec<std::ffi::OsString> = env::args_os().collect();
    let early_cli_color = pre_scan_cli_color(&args_os);
    let early_decision = resolve_color_decision(
        early_cli_color,
        rig_core::ColorMode::Auto,
        non_empty_env("CLICOLOR_FORCE").as_deref(),
        non_empty_env("NO_COLOR").as_deref(),
        non_empty_env("CLICOLOR").as_deref(),
        non_empty_env("TERM").as_deref(),
    );
    init_cli_style(early_decision);
    let help_styled = match early_decision {
        cli_style::ColorDecision::Always => true,
        cli_style::ColorDecision::Never => false,
        cli_style::ColorDecision::Auto => std::io::IsTerminal::is_terminal(&std::io::stdout()),
    };
    let cli = parse_cli(cli_profile, clap_color_choice(early_decision), help_styled);

    // Synchronous fast paths: zero Tokio worker threads, zero backend probing for askpass (`P-03`).
    if let Some(sock_path) = cli.askpass_client {
        run_askpass_client(&sock_path)?;
        return Ok(());
    }

    // Fast shell-completion script output: zero tracing init, zero Tokio, zero lock, zero network.
    if let Some(Commands::Completions { shell }) = cli.command {
        print_shell_completion(shell, is_arch, has_flatpak);
        return Ok(());
    }

    let distro = detect_distro_id();
    let app_paths = resolve_app_paths(cli.config.clone(), &distro);
    let cfg_outcome = load_config(app_paths.config_file.as_deref());
    let cfg = cfg_outcome.config.clone();

    let effective_backend = cli
        .backend
        .clone()
        .or_else(|| command_requests_flatpak(&cli.command).then(|| "flatpak".to_owned()));
    let host_backends = HostBackends::probe(
        Path::new("/etc/os-release"),
        cfg.general.aur_helper,
        effective_backend.as_deref(),
    );

    // Fast cache-only completion path: zero Tokio, zero tracing init, zero subprocesses (`RT-21`, `P-03`).
    if let Some(Commands::Complete { args }) = cli.command {
        let stamps = host_backends.primary_source_stamps();
        run_cli_complete(
            &stamps,
            app_paths.cache_file.as_deref(),
            &args,
            is_arch,
            has_flatpak,
        );
        return Ok(());
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(async_main(
        cli,
        is_arch,
        distro,
        app_paths,
        cfg_outcome,
        host_backends,
    ))
}

async fn async_main(
    cli: cli::Cli,
    is_arch: bool,
    distro: String,
    app_paths: paths::AppPaths,
    cfg_outcome: config_io::ConfigLoadOutcome,
    host_backends: HostBackends,
) -> color_eyre::Result<()> {
    let mut cfg = cfg_outcome.config;
    if cli.official && !is_arch {
        eprintln_error("--official is only available on Arch-based Linux distributions.");
        std::process::exit(1);
    }
    if let Some(ref helper_raw) = cli.aur_helper {
        if !is_arch {
            eprintln_error("AUR is only available on Arch-based Linux distributions.");
            std::process::exit(1);
        }
        let Some(mode) = AurHelperMode::parse(helper_raw) else {
            eprintln_error(&format!(
                "invalid --aur-helper value '{helper_raw}' (expected auto, paru, yay, or none)"
            ));
            std::process::exit(2);
        };
        cfg.general.aur_helper = mode;
    }
    let effective_backend = cli
        .backend
        .clone()
        .or_else(|| command_requests_flatpak(&cli.command).then(|| "flatpak".to_owned()));
    let host_backends = if cli.aur_helper.is_some() {
        HostBackends::probe(
            Path::new("/etc/os-release"),
            cfg.general.aur_helper,
            effective_backend.as_deref(),
        )
    } else {
        host_backends
    };
    let registry = host_backends.to_registry();

    if cli.backends {
        let cancel = CancellationToken::new();
        let list = registry.list();
        let styled = !cli.json && stdout_styled();
        if list.is_empty() {
            println!("0 backends available for filter {:?}", cli.backend);
            std::process::exit(1);
        }
        let mut entries = Vec::new();
        for b in list {
            let det = b.detect(&cancel).await;
            entries.push(serde_json::json!({
                "id": b.id().to_string(),
                "available": det.available,
                "version": det.version,
            }));
            if !cli.json {
                let id_str = b.id().to_string();
                let id_disp = paint(&id_str, BOLD_CYAN, styled);
                let sep = paint(":", DIM, styled);
                if det.available {
                    let av = fmt_status("available", Tone::Ok, styled);
                    match det.version.as_deref() {
                        Some(v) => {
                            let ver = paint(v, CYAN, styled);
                            println!("{id_disp}{sep} {av} ({ver})");
                        }
                        None => println!("{id_disp}{sep} {av}"),
                    }
                } else {
                    println!(
                        "{id_disp}{sep} {}",
                        fmt_status("unavailable", Tone::Err, styled)
                    );
                }
            }
        }
        if cli.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "schema": 1,
                    "is_arch": is_arch,
                    "backends": entries,
                    "aur_missing": is_arch && host_backends.aur.is_none() && cfg.general.aur_helper != AurHelperMode::None,
                    "flatpak_missing": host_backends.flatpak.is_none(),
                }))?
            );
            return Ok(());
        }
        if cli.backend.is_none() {
            let sep = paint(":", DIM, styled);
            if is_arch && host_backends.aur.is_none() {
                let id_disp = paint("aur", BOLD_CYAN, styled);
                if cfg.general.aur_helper == AurHelperMode::None {
                    println!(
                        "{id_disp}{sep} {} {}",
                        fmt_status("disabled", Tone::Muted, styled),
                        paint("(aur_helper = \"none\")", DIM, styled)
                    );
                } else {
                    println!(
                        "{id_disp}{sep} {} (install {} or {} to enable AUR)",
                        fmt_status("missing", Tone::Warn, styled),
                        paint("paru", BOLD_GREEN, styled),
                        paint("yay", BOLD_GREEN, styled)
                    );
                }
            }
            if host_backends.flatpak.is_none() {
                let id_disp = paint("flatpak", BOLD_CYAN, styled);
                println!(
                    "{id_disp}{sep} {} (install {} to enable Flatpak)",
                    fmt_status("missing", Tone::Warn, styled),
                    paint("flatpak", BOLD_GREEN, styled)
                );
            }
        }
        return Ok(());
    }

    let aur_requested = cli.aur
        || matches!(
            &cli.command,
            Some(
                Commands::Search { aur: true, .. }
                    | Commands::List { aur: true, .. }
                    | Commands::Info { aur: true, .. }
                    | Commands::Install { aur: true, .. }
                    | Commands::Remove { aur: true, .. }
                    | Commands::Update { aur: true, .. }
            )
        )
        || matches!(
            &cli.command,
            Some(Commands::Info { package, .. } | Commands::Files { package })
                if package.starts_with("aur/")
        )
        || matches!(
            &cli.command,
            Some(Commands::Remove { packages, .. })
                if packages.iter().any(|p| p.starts_with("aur/"))
        );
    if aur_requested && !is_arch {
        eprintln_error(
            "AUR packages ('aur/...') and --aur are only available on Arch-based Linux distributions.",
        );
        std::process::exit(1);
    }

    let log_path = app_paths.state_dir.as_ref().map(|d| d.join("rig.log"));
    let _log_guard = init_file_tracing(log_path.as_deref());

    if cli.backend.is_some() && registry.list().is_empty() {
        eprintln_error(&format!(
            "backend {:?} is not available on this host",
            cli.backend.as_deref().unwrap_or("")
        ));
        std::process::exit(1);
    }

    if let Some(color) = cli.color {
        cfg.general.color = color.into();
    }
    if let Some(icons) = cli.icons {
        cfg.general.icons = icons.into();
    }
    if let Some(theme_str) = cli.theme {
        cfg.general.theme = ThemeId::parse(&theme_str);
    }

    let term = non_empty_env("TERM");
    let color_env = ColorEnv {
        cli_color: cli.color.map(Into::into).unwrap_or_default(),
        config_color: cfg.general.color,
        clicolor_force: non_empty_env("CLICOLOR_FORCE"),
        no_color: non_empty_env("NO_COLOR"),
        clicolor: non_empty_env("CLICOLOR"),
        term: term.clone(),
        colorterm: non_empty_env("COLORTERM"),
    };
    let color_depth = detect_color_depth(&color_env);
    let (custom_themes, mut startup_warnings) = load_custom_themes(app_paths.themes_dir.as_deref());
    if let Some(ref w) = cfg_outcome.warning {
        startup_warnings.push(w.clone());
    }
    let (theme, theme_warning) =
        resolve_configured_theme(&cfg.general.theme, &custom_themes, color_depth);
    let cli_color_decision = if theme.monochrome {
        cli_style::ColorDecision::Never
    } else {
        resolve_color_decision(
            color_env.cli_color,
            color_env.config_color,
            color_env.clicolor_force.as_deref(),
            color_env.no_color.as_deref(),
            color_env.clicolor.as_deref(),
            color_env.term.as_deref(),
        )
    };
    init_cli_style(cli_color_decision);
    if let Some(w) = theme_warning {
        startup_warnings.push(w);
    }
    if matches!(cfg.general.theme, ThemeId::Custom(_)) {
        startup_warnings.extend(theme_contrast_warnings(&theme));
    }

    let mut host_backends = host_backends;
    let mut aur = host_backends.aur.clone();
    let aur_requested_subcmd = matches!(
        &cli.command,
        Some(
            Commands::Search { aur: true, .. }
                | Commands::List { aur: true, .. }
                | Commands::Info { aur: true, .. }
                | Commands::Install { aur: true, .. }
                | Commands::Remove { aur: true, .. }
                | Commands::Update { aur: true, .. }
        )
    );
    if aur_requested_subcmd
        && is_arch
        && aur.is_none()
        && cfg.general.aur_helper != AurHelperMode::None
    {
        let installed = multi_source::prompt_missing_source_cli(
            MissingSourceKind::AurHelper,
            &host_backends,
            &mut cfg,
            app_paths.config_file.as_deref(),
            app_paths.cache_file.as_deref(),
            &distro,
            CliTxOpts {
                dry_run: false,
                yes: false,
                no_color: theme.monochrome,
                aur_scoped: true,
            },
        )
        .await?;
        if installed {
            host_backends.aur = rig_backends::AurBackend::probe_system(cfg.general.aur_helper)
                .map(std::sync::Arc::new);
            aur = host_backends.aur.clone();
        }
    }
    let aur_label = aur.as_ref().map(|a| a.helper_kind().as_str().to_owned());

    match cli.command {
        Some(Commands::Setup { dry_run, yes }) => {
            let _lock = match (!dry_run)
                .then_some(app_paths.lock_file.as_deref())
                .flatten()
            {
                Some(path) => Some(InstanceLock::try_acquire(path)?),
                None => None,
            };
            let code =
                setup::run_cli_setup(&app_paths, &cfg, dry_run, yes, theme.monochrome).await?;
            drop(_log_guard);
            std::process::exit(code);
        }
        Some(Commands::Search {
            aur: aur_only,
            all,
            query,
            ..
        }) => {
            let joined = query.join(" ");
            if all {
                let primary = host_backends.primary_backend();
                let stamps = host_backends.primary_source_stamps();
                run_cli_all_search(
                    primary.as_deref(),
                    aur.as_deref(),
                    host_backends.flatpak.as_deref(),
                    host_backends.snap.as_deref(),
                    stamps,
                    app_paths.cache_file.as_deref(),
                    &distro,
                    cfg.search.clone(),
                    &joined,
                )
                .await?;
            } else if aur_only {
                let helper = aur
                    .as_deref()
                    .ok_or_else(|| color_eyre::eyre::eyre!("No AUR helper (paru/yay) found"))?;
                run_cli_aur_search(
                    helper,
                    app_paths.cache_file.as_deref(),
                    cfg.search.clone(),
                    cfg.general.aur_fetch_policy,
                    cfg.general.cache_ttl_hours,
                    &joined,
                )
                .await?;
            } else {
                let primary = host_backends
                    .primary_backend()
                    .ok_or_else(|| color_eyre::eyre::eyre!("No supported backend available"))?;
                let stamps = host_backends.primary_source_stamps();
                run_cli_search(
                    primary.as_ref(),
                    stamps,
                    app_paths.cache_file.as_deref(),
                    &distro,
                    cfg.search.clone(),
                    &joined,
                )
                .await?;
            }
            return Ok(());
        }
        Some(Commands::List {
            aur: aur_only,
            flatpak: flatpak_only,
            all,
            installed,
            updates,
            orphans,
            explicit,
            foreign,
            info,
            json,
        }) => {
            let list_opts = CliListOpts {
                installed,
                updates,
                orphans,
                explicit,
                foreign,
            };
            if info || json {
                let stamps = host_backends.primary_source_stamps();
                status::run_cli_list_extended(
                    &host_backends,
                    aur_only,
                    flatpak_only,
                    all,
                    stamps,
                    app_paths.cache_file.as_deref(),
                    &distro,
                    list_opts,
                    info,
                    json,
                )
                .await?;
            } else if all {
                let primary = host_backends.primary_backend();
                let stamps = host_backends.primary_source_stamps();
                run_cli_all_list(
                    primary.as_deref(),
                    aur.as_deref(),
                    host_backends.flatpak.as_deref(),
                    host_backends.snap.as_deref(),
                    stamps,
                    app_paths.cache_file.as_deref(),
                    &distro,
                    list_opts,
                )
                .await?;
            } else if aur_only {
                let helper = aur
                    .as_deref()
                    .ok_or_else(|| color_eyre::eyre::eyre!("No AUR helper (paru/yay) found"))?;
                run_cli_aur_list(helper).await?;
            } else {
                let primary = host_backends
                    .primary_backend()
                    .ok_or_else(|| color_eyre::eyre::eyre!("No supported backend available"))?;
                let stamps = host_backends.primary_source_stamps();
                run_cli_list(
                    primary.as_ref(),
                    stamps,
                    app_paths.cache_file.as_deref(),
                    &distro,
                    list_opts,
                )
                .await?;
            }
            return Ok(());
        }
        Some(Commands::Info {
            aur: aur_only,
            all,
            package,
            ..
        }) => {
            let route = classify_target_route(&package, host_backends.flatpak.is_some());
            if let TargetRoute::EmptyPrefix(prefix) = route {
                eprintln_error(&empty_prefix_error(prefix, "info"));
                std::process::exit(2);
            }
            let auto_multi_info = !all
                && !aur_only
                && matches!(
                    route,
                    TargetRoute::Aur(_)
                        | TargetRoute::Flatpak(_)
                        | TargetRoute::Snap(_)
                        | TargetRoute::ReverseDnsFlatpak(_)
                );
            let info_result = if all || auto_multi_info {
                let primary = host_backends.primary_backend();
                let stamps = host_backends.primary_source_stamps();
                run_cli_info_all(
                    primary.as_deref(),
                    aur.as_deref(),
                    host_backends.flatpak.as_deref(),
                    host_backends.snap.as_deref(),
                    stamps,
                    app_paths.cache_file.as_deref(),
                    &distro,
                    &package,
                )
                .await
            } else if aur_only {
                match aur.as_deref() {
                    Some(helper) => {
                        run_cli_info_aur(helper, app_paths.cache_file.as_deref(), &package).await
                    }
                    None => Err(color_eyre::eyre::eyre!(
                        "No AUR helper (paru/yay) found in PATH. Run 'rig setup' to install or configure one."
                    )),
                }
            } else {
                match host_backends.primary_backend() {
                    Some(primary) => {
                        let stamps = host_backends.primary_source_stamps();
                        run_cli_info(
                            primary.as_ref(),
                            aur.as_deref(),
                            host_backends.flatpak.is_some(),
                            stamps,
                            app_paths.cache_file.as_deref(),
                            &distro,
                            &package,
                        )
                        .await
                    }
                    None => Err(color_eyre::eyre::eyre!(
                        "No supported package manager backend was detected on this host."
                    )),
                }
            };
            if let Err(err) = info_result {
                eprintln_error(&err.to_string());
                drop(_log_guard);
                std::process::exit(1);
            }
            return Ok(());
        }
        Some(Commands::Install {
            aur: aur_only,
            all,
            dry_run,
            yes,
            packages,
            ..
        }) => {
            let packages = ops::expand_stdin_targets(&packages)?;
            if packages.is_empty() {
                eprintln_error("no packages provided");
                std::process::exit(2);
            }
            for raw in &packages {
                if let TargetRoute::EmptyPrefix(prefix) =
                    classify_target_route(raw, host_backends.flatpak.is_some())
                {
                    eprintln_error(&empty_prefix_error(prefix, "install"));
                    std::process::exit(2);
                }
            }
            let local_targets: Vec<(&str, local_pkg::LocalTargetKind)> = packages
                .iter()
                .filter_map(|p| local_pkg::classify_local_target(p).map(|kind| (p.as_str(), kind)))
                .collect();
            if !local_targets.is_empty() && local_targets.len() != packages.len() {
                eprintln_error(
                    "Do not mix local package/archive paths with repository package names in one 'rig install' command. Run them separately.",
                );
                std::process::exit(2);
            }
            if !local_targets.is_empty() {
                let has_manifest = local_targets
                    .iter()
                    .any(|(_, k)| *k == local_pkg::LocalTargetKind::ExportManifest);
                if has_manifest && local_targets.len() != 1 {
                    eprintln_error(
                        "Pass a single export manifest JSON file to 'rig install' without mixing other local files.",
                    );
                    std::process::exit(2);
                }
                let _lock = match (!dry_run)
                    .then_some(app_paths.lock_file.as_deref())
                    .flatten()
                {
                    Some(path) => Some(InstanceLock::try_acquire(path)?),
                    None => None,
                };
                if has_manifest {
                    let (manifest_path, _) = local_targets[0];
                    let opts = CliTxOpts {
                        dry_run,
                        yes,
                        no_color: theme.monochrome,
                        aur_scoped: host_backends.aur_scoped || aur_only,
                    };
                    let rc = export::install_export_manifest(
                        Path::new(manifest_path),
                        &host_backends,
                        &cfg,
                        &app_paths,
                        &distro,
                        opts,
                    )
                    .await?;
                    drop(_log_guard);
                    std::process::exit(rc);
                }
                let mut final_code = 0i32;
                for (raw_path, kind) in local_targets {
                    let rc = local_pkg::install_local_target(
                        raw_path,
                        kind,
                        &host_backends,
                        &cfg,
                        &app_paths,
                        local_pkg::LocalInstallOpts {
                            dry_run,
                            yes,
                            no_color: theme.monochrome,
                        },
                    )
                    .await?;
                    if rc != 0 {
                        final_code = rc;
                        break;
                    }
                }
                drop(_log_guard);
                std::process::exit(final_code);
            }
            let _lock = match (!dry_run)
                .then_some(app_paths.lock_file.as_deref())
                .flatten()
            {
                Some(path) => Some(InstanceLock::try_acquire(path)?),
                None => None,
            };
            if !dry_run {
                tracing::info!(packages = ?packages, aur_only, all, "planning CLI install");
            } else {
                tracing::info!(packages = ?packages, aur_only, all, "running CLI install dry-run");
            }
            let opts = CliTxOpts {
                dry_run,
                yes,
                no_color: theme.monochrome,
                aur_scoped: host_backends.aur_scoped || aur_only,
            };
            let state_dir = app_paths.state_dir.as_deref();
            let auto_multi_install = !all
                && !aur_only
                && packages.iter().any(|raw| {
                    matches!(
                        classify_target_route(raw, host_backends.flatpak.is_some()),
                        TargetRoute::Flatpak(_)
                            | TargetRoute::Snap(_)
                            | TargetRoute::ReverseDnsFlatpak(_)
                    )
                });
            let outcome = if all || auto_multi_install {
                let stamps = host_backends.primary_source_stamps();
                run_cli_install_all(
                    &host_backends,
                    stamps,
                    app_paths.cache_file.as_deref(),
                    state_dir,
                    &distro,
                    &cfg,
                    &packages,
                    opts,
                )
                .await?
            } else if aur_only {
                let helper = aur
                    .as_deref()
                    .ok_or_else(|| color_eyre::eyre::eyre!("No AUR helper (paru/yay) found"))?;
                run_cli_install_aur(
                    host_backends.arch.as_deref(),
                    helper,
                    app_paths.cache_file.as_deref(),
                    state_dir,
                    &cfg,
                    &packages,
                    opts,
                )
                .await?
            } else if let Some(arch) = &host_backends.arch {
                run_cli_tx(
                    arch,
                    aur.as_deref(),
                    app_paths.cache_file.as_deref(),
                    state_dir,
                    &distro,
                    &cfg,
                    |cat| TxRequest {
                        install: resolve_pkg_keys(cat, &packages, false, BackendId::Arch),
                        remove: Vec::new(),
                        upgrade: false,
                    },
                    opts,
                )
                .await?
            } else if let Some(apt) = &host_backends.apt {
                let req = TxRequest {
                    install: packages
                        .iter()
                        .map(|n| PkgKey::new(BackendId::Apt, "apt", PkgScope::System, n.as_str()))
                        .collect(),
                    remove: Vec::new(),
                    upgrade: false,
                };
                run_cli_non_arch_tx(apt.as_ref(), Some(apt.as_ref()), state_dir, &cfg, req, opts)
                    .await?
            } else if let Some(dnf) = &host_backends.dnf {
                let req = TxRequest {
                    install: packages
                        .iter()
                        .map(|n| PkgKey::new(BackendId::Dnf, "dnf", PkgScope::System, n.as_str()))
                        .collect(),
                    remove: Vec::new(),
                    upgrade: false,
                };
                run_cli_non_arch_tx(dnf.as_ref(), None, state_dir, &cfg, req, opts).await?
            } else if let Some(zypper) = &host_backends.zypper {
                let req = TxRequest {
                    install: packages
                        .iter()
                        .map(|n| {
                            PkgKey::new(BackendId::Zypper, "zypp", PkgScope::System, n.as_str())
                        })
                        .collect(),
                    remove: Vec::new(),
                    upgrade: false,
                };
                run_cli_non_arch_tx(zypper.as_ref(), None, state_dir, &cfg, req, opts).await?
            } else if let Some(apk) = &host_backends.apk {
                let req = TxRequest {
                    install: packages
                        .iter()
                        .map(|n| PkgKey::new(BackendId::Apk, "apk", PkgScope::System, n.as_str()))
                        .collect(),
                    remove: Vec::new(),
                    upgrade: false,
                };
                run_cli_non_arch_tx(apk.as_ref(), None, state_dir, &cfg, req, opts).await?
            } else if let Some(fp) = &host_backends.flatpak {
                let req = TxRequest {
                    install: packages
                        .iter()
                        .map(|n| {
                            PkgKey::new(BackendId::Flatpak, "flatpak", PkgScope::System, n.as_str())
                        })
                        .collect(),
                    remove: Vec::new(),
                    upgrade: false,
                };
                multi_source::run_cli_flatpak_tx(fp, state_dir, &cfg, req, opts).await?
            } else if let Some(s) = &host_backends.snap {
                let req = TxRequest {
                    install: packages
                        .iter()
                        .map(|n| PkgKey::new(BackendId::Snap, "snap", PkgScope::System, n.as_str()))
                        .collect(),
                    remove: Vec::new(),
                    upgrade: false,
                };
                run_cli_non_arch_tx(s.as_ref(), None, state_dir, &cfg, req, opts).await?
            } else {
                return Err(color_eyre::eyre::eyre!("No supported backend available"));
            };
            if !dry_run && outcome.executed {
                ops::clear_active_run_marker(state_dir);
                ops::record_tx_history(
                    state_dir,
                    &ops::HistoryEntry {
                        timestamp_secs: ops::now_unix_secs(),
                        action: "install".to_owned(),
                        packages: packages.clone(),
                        exit_code: Some(outcome.exit_code),
                        success: outcome.exit_code == 0,
                    },
                );
                tracing::info!(
                    packages = ?packages,
                    exit_code = outcome.exit_code,
                    success = (outcome.exit_code == 0),
                    "finished CLI install"
                );
            }
            drop(_log_guard);
            std::process::exit(outcome.exit_code);
        }
        Some(Commands::Remove {
            aur: aur_only,
            all,
            dry_run,
            yes,
            packages,
            ..
        }) => {
            for raw in &packages {
                if let TargetRoute::EmptyPrefix(prefix) =
                    classify_target_route(raw, host_backends.flatpak.is_some())
                {
                    eprintln_error(&empty_prefix_error(prefix, "remove"));
                    std::process::exit(2);
                }
            }
            let _lock = match (!dry_run)
                .then_some(app_paths.lock_file.as_deref())
                .flatten()
            {
                Some(path) => Some(InstanceLock::try_acquire(path)?),
                None => None,
            };
            if !dry_run {
                tracing::info!(packages = ?packages, aur_only, all, "planning CLI remove");
            } else {
                tracing::info!(packages = ?packages, aur_only, all, "running CLI remove dry-run");
            }
            let opts = CliTxOpts {
                dry_run,
                yes,
                no_color: theme.monochrome,
                aur_scoped: host_backends.aur_scoped || aur_only,
            };
            let state_dir = app_paths.state_dir.as_deref();
            let auto_multi_remove = !all
                && !aur_only
                && packages.iter().any(|raw| {
                    matches!(
                        classify_target_route(raw, host_backends.flatpak.is_some()),
                        TargetRoute::Aur(_)
                            | TargetRoute::Flatpak(_)
                            | TargetRoute::Snap(_)
                            | TargetRoute::ReverseDnsFlatpak(_)
                    )
                });
            let outcome = if all || auto_multi_remove {
                let stamps = host_backends.primary_source_stamps();
                match run_cli_remove_all(
                    &host_backends,
                    stamps,
                    app_paths.cache_file.as_deref(),
                    state_dir,
                    &distro,
                    &cfg,
                    &packages,
                    opts,
                )
                .await
                {
                    Ok(outcome) => outcome,
                    Err(err) => {
                        eprintln_error(&err.to_string());
                        drop(_log_guard);
                        std::process::exit(1);
                    }
                }
            } else if aur_only {
                let arch = host_backends
                    .arch
                    .as_deref()
                    .ok_or_else(|| color_eyre::eyre::eyre!("AUR remove requires pacman"))?;
                let helper = aur
                    .as_deref()
                    .ok_or_else(|| color_eyre::eyre::eyre!("No AUR helper (paru/yay) found"))?;
                run_cli_remove_aur(
                    arch,
                    helper,
                    app_paths.cache_file.as_deref(),
                    state_dir,
                    &distro,
                    &cfg,
                    &packages,
                    opts,
                )
                .await?
            } else if let Some(arch) = &host_backends.arch {
                run_cli_tx(
                    arch,
                    aur.as_deref(),
                    app_paths.cache_file.as_deref(),
                    state_dir,
                    &distro,
                    &cfg,
                    |cat| TxRequest {
                        install: Vec::new(),
                        remove: resolve_pkg_keys(cat, &packages, true, BackendId::Arch),
                        upgrade: false,
                    },
                    opts,
                )
                .await?
            } else if let Some(apt) = &host_backends.apt {
                let req = TxRequest {
                    install: Vec::new(),
                    remove: packages
                        .iter()
                        .map(|n| PkgKey::new(BackendId::Apt, "apt", PkgScope::System, n.as_str()))
                        .collect(),
                    upgrade: false,
                };
                run_cli_non_arch_tx(apt.as_ref(), Some(apt.as_ref()), state_dir, &cfg, req, opts)
                    .await?
            } else if let Some(dnf) = &host_backends.dnf {
                let req = TxRequest {
                    install: Vec::new(),
                    remove: packages
                        .iter()
                        .map(|n| PkgKey::new(BackendId::Dnf, "dnf", PkgScope::System, n.as_str()))
                        .collect(),
                    upgrade: false,
                };
                run_cli_non_arch_tx(dnf.as_ref(), None, state_dir, &cfg, req, opts).await?
            } else if let Some(zypper) = &host_backends.zypper {
                let req = TxRequest {
                    install: Vec::new(),
                    remove: packages
                        .iter()
                        .map(|n| {
                            PkgKey::new(BackendId::Zypper, "zypp", PkgScope::System, n.as_str())
                        })
                        .collect(),
                    upgrade: false,
                };
                run_cli_non_arch_tx(zypper.as_ref(), None, state_dir, &cfg, req, opts).await?
            } else if let Some(apk) = &host_backends.apk {
                let req = TxRequest {
                    install: Vec::new(),
                    remove: packages
                        .iter()
                        .map(|n| PkgKey::new(BackendId::Apk, "apk", PkgScope::System, n.as_str()))
                        .collect(),
                    upgrade: false,
                };
                run_cli_non_arch_tx(apk.as_ref(), None, state_dir, &cfg, req, opts).await?
            } else if let Some(fp) = &host_backends.flatpak {
                let req = TxRequest {
                    install: Vec::new(),
                    remove: packages
                        .iter()
                        .map(|n| {
                            PkgKey::new(BackendId::Flatpak, "flatpak", PkgScope::System, n.as_str())
                        })
                        .collect(),
                    upgrade: false,
                };
                multi_source::run_cli_flatpak_tx(fp, state_dir, &cfg, req, opts).await?
            } else if let Some(s) = &host_backends.snap {
                let req = TxRequest {
                    install: Vec::new(),
                    remove: packages
                        .iter()
                        .map(|n| PkgKey::new(BackendId::Snap, "snap", PkgScope::System, n.as_str()))
                        .collect(),
                    upgrade: false,
                };
                run_cli_non_arch_tx(s.as_ref(), None, state_dir, &cfg, req, opts).await?
            } else {
                return Err(color_eyre::eyre::eyre!("No supported backend available"));
            };
            if !dry_run && outcome.executed {
                ops::clear_active_run_marker(state_dir);
                ops::record_tx_history(
                    state_dir,
                    &ops::HistoryEntry {
                        timestamp_secs: ops::now_unix_secs(),
                        action: "remove".to_owned(),
                        packages: packages.clone(),
                        exit_code: Some(outcome.exit_code),
                        success: outcome.exit_code == 0,
                    },
                );
                tracing::info!(
                    packages = ?packages,
                    exit_code = outcome.exit_code,
                    success = (outcome.exit_code == 0),
                    "finished CLI remove"
                );
            }
            drop(_log_guard);
            std::process::exit(outcome.exit_code);
        }
        Some(Commands::Update {
            aur: aur_only,
            all,
            dry_run,
            yes,
            ..
        }) => {
            let _lock = match (!dry_run)
                .then_some(app_paths.lock_file.as_deref())
                .flatten()
            {
                Some(path) => Some(InstanceLock::try_acquire(path)?),
                None => None,
            };
            if !dry_run {
                tracing::info!(aur_only, all, "planning CLI update");
                updates::print_pre_update_checklist(&host_backends, &cfg);
            } else {
                tracing::info!(aur_only, all, "running CLI update dry-run");
            }
            let opts = CliTxOpts {
                dry_run,
                yes,
                no_color: theme.monochrome,
                aur_scoped: host_backends.aur_scoped || aur_only,
            };
            let state_dir = app_paths.state_dir.as_deref();
            let outcome = if all {
                run_cli_update_all(
                    &host_backends,
                    app_paths.cache_file.as_deref(),
                    state_dir,
                    &distro,
                    &cfg,
                    opts,
                )
                .await?
            } else if aur_only {
                let helper = aur
                    .as_deref()
                    .ok_or_else(|| color_eyre::eyre::eyre!("No AUR helper (paru/yay) found"))?;
                run_cli_update_aur(helper, state_dir, &cfg, opts).await?
            } else if let Some(arch) = &host_backends.arch {
                run_cli_tx(
                    arch,
                    aur.as_deref(),
                    app_paths.cache_file.as_deref(),
                    state_dir,
                    &distro,
                    &cfg,
                    |_| TxRequest {
                        install: Vec::new(),
                        remove: Vec::new(),
                        upgrade: true,
                    },
                    opts,
                )
                .await?
            } else if let Some(apt) = &host_backends.apt {
                let req = TxRequest {
                    install: Vec::new(),
                    remove: Vec::new(),
                    upgrade: true,
                };
                run_cli_non_arch_tx(apt.as_ref(), Some(apt.as_ref()), state_dir, &cfg, req, opts)
                    .await?
            } else if let Some(dnf) = &host_backends.dnf {
                let req = TxRequest {
                    install: Vec::new(),
                    remove: Vec::new(),
                    upgrade: true,
                };
                run_cli_non_arch_tx(dnf.as_ref(), None, state_dir, &cfg, req, opts).await?
            } else if let Some(zypper) = &host_backends.zypper {
                let req = TxRequest {
                    install: Vec::new(),
                    remove: Vec::new(),
                    upgrade: true,
                };
                run_cli_non_arch_tx(zypper.as_ref(), None, state_dir, &cfg, req, opts).await?
            } else if let Some(apk) = &host_backends.apk {
                let req = TxRequest {
                    install: Vec::new(),
                    remove: Vec::new(),
                    upgrade: true,
                };
                run_cli_non_arch_tx(apk.as_ref(), None, state_dir, &cfg, req, opts).await?
            } else if let Some(fp) = &host_backends.flatpak {
                let req = TxRequest {
                    install: Vec::new(),
                    remove: Vec::new(),
                    upgrade: true,
                };
                multi_source::run_cli_flatpak_tx(fp, state_dir, &cfg, req, opts).await?
            } else if let Some(s) = &host_backends.snap {
                let req = TxRequest {
                    install: Vec::new(),
                    remove: Vec::new(),
                    upgrade: true,
                };
                run_cli_non_arch_tx(s.as_ref(), None, state_dir, &cfg, req, opts).await?
            } else {
                return Err(color_eyre::eyre::eyre!("No supported backend available"));
            };
            if !dry_run && outcome.executed {
                ops::clear_active_run_marker(state_dir);
                ops::record_tx_history(
                    state_dir,
                    &ops::HistoryEntry {
                        timestamp_secs: ops::now_unix_secs(),
                        action: "update".to_owned(),
                        packages: Vec::new(),
                        exit_code: Some(outcome.exit_code),
                        success: outcome.exit_code == 0,
                    },
                );
                if outcome.exit_code == 0 {
                    updates::print_post_update_checklist(&host_backends, &cfg);
                }
                tracing::info!(
                    exit_code = outcome.exit_code,
                    success = (outcome.exit_code == 0),
                    "finished CLI update"
                );
            }
            drop(_log_guard);
            std::process::exit(outcome.exit_code);
        }
        Some(Commands::CheckUpdates {
            notify,
            refresh_cache,
            force,
            from_timer,
            json,
        }) => {
            let code = updates::run_cli_check_updates(
                &host_backends,
                &cfg,
                &app_paths,
                &distro,
                updates::CheckUpdatesOpts {
                    notify,
                    refresh_cache,
                    force,
                    from_timer,
                    json,
                },
            )
            .await?;
            drop(_log_guard);
            std::process::exit(code);
        }
        Some(Commands::Schedule { command }) => {
            let code = updates::run_cli_schedule(command, &cfg, &app_paths)?;
            drop(_log_guard);
            std::process::exit(code);
        }
        Some(Commands::Status {
            offline,
            updates,
            json,
        }) => {
            let code = status::run_cli_status(
                &host_backends,
                &app_paths,
                &distro,
                is_arch,
                status::StatusOpts {
                    offline,
                    show_updates: updates,
                    json,
                },
            )
            .await?;
            drop(_log_guard);
            std::process::exit(code);
        }
        Some(Commands::SelfUpdate {
            check,
            dry_run,
            yes,
            json,
        }) => {
            let code = self_update::run_cli_self_update(self_update::SelfUpdateOpts {
                check_only: check,
                dry_run,
                yes,
                json,
            })?;
            drop(_log_guard);
            std::process::exit(code);
        }
        Some(Commands::Doctor { json }) => {
            let lc_all = non_empty_env("LC_ALL");
            let lang = non_empty_env("LANG");
            let icons = detect_icon_mode(
                cfg.general.icons,
                term.as_deref(),
                lc_all.as_deref(),
                lang.as_deref(),
            );
            ops::run_cli_doctor(
                &host_backends,
                &cfg,
                cfg_outcome.warning.as_deref(),
                &app_paths,
                &distro,
                color_depth,
                icons,
                is_arch,
                json,
            )
            .await?;
            return Ok(());
        }
        Some(Commands::Config { action }) => {
            tracing::info!(action = ?action, "running CLI config");
            let code = ops::run_cli_config(action, &app_paths, is_arch)?;
            drop(_log_guard);
            std::process::exit(code);
        }
        Some(Commands::Clean {
            cache,
            orphans,
            uninstalled,
            aur_cache,
            flatpak,
            rig_cache,
            all,
            keep,
            dry_run,
            yes,
            json,
        }) => {
            let _lock = match (!dry_run)
                .then_some(app_paths.lock_file.as_deref())
                .flatten()
            {
                Some(path) => Some(InstanceLock::try_acquire(path)?),
                None => None,
            };
            tracing::info!(
                cache,
                orphans,
                uninstalled,
                aur_cache,
                flatpak,
                rig_cache,
                all,
                keep,
                dry_run,
                "starting CLI clean"
            );
            let code = clean::run_cli_clean(
                &host_backends,
                &cfg,
                &app_paths,
                &distro,
                clean::CleanOpts {
                    cache,
                    orphans,
                    uninstalled,
                    aur_cache,
                    flatpak,
                    rig_cache,
                    all,
                    keep,
                    dry_run,
                    yes,
                    json,
                    no_color: theme.monochrome,
                },
            )
            .await?;
            tracing::info!(
                cache,
                orphans,
                all,
                dry_run,
                exit_code = code,
                "finished CLI clean"
            );
            drop(_log_guard);
            std::process::exit(code);
        }
        Some(Commands::App { action }) => {
            let code = match action {
                cli::AppCommand::Install {
                    file,
                    name,
                    bin_name,
                    exec_rel,
                    version_label,
                    no_link,
                    no_desktop,
                    dry_run,
                    yes,
                } => {
                    let _lock = match (!dry_run)
                        .then_some(app_paths.lock_file.as_deref())
                        .flatten()
                    {
                        Some(path) => Some(InstanceLock::try_acquire(path)?),
                        None => None,
                    };
                    local_apps::install_local_app(
                        &file,
                        &app_paths,
                        local_apps::AppInstallOpts {
                            name,
                            bin_name,
                            exec_rel,
                            version_label,
                            no_link,
                            no_desktop,
                            dry_run,
                            yes,
                        },
                    )?
                }
                cli::AppCommand::Update {
                    name,
                    file,
                    exec_rel,
                    version_label,
                    dry_run,
                    yes,
                } => {
                    let _lock = match (!dry_run)
                        .then_some(app_paths.lock_file.as_deref())
                        .flatten()
                    {
                        Some(path) => Some(InstanceLock::try_acquire(path)?),
                        None => None,
                    };
                    local_apps::update_local_app(
                        &name,
                        &file,
                        &app_paths,
                        local_apps::AppUpdateOpts {
                            exec_rel,
                            version_label,
                            dry_run,
                            yes,
                        },
                    )?
                }
                cli::AppCommand::List { json } => local_apps::list_local_apps(&app_paths, json)?,
                cli::AppCommand::Info { name, json } => {
                    local_apps::info_local_app(&app_paths, &name, json)?
                }
                cli::AppCommand::Verify { name, json } => {
                    local_apps::verify_local_apps(&app_paths, name.as_deref(), json)?
                }
                cli::AppCommand::Remove { name, dry_run, yes } => {
                    let _lock = match (!dry_run)
                        .then_some(app_paths.lock_file.as_deref())
                        .flatten()
                    {
                        Some(path) => Some(InstanceLock::try_acquire(path)?),
                        None => None,
                    };
                    local_apps::remove_local_app(&app_paths, &name, dry_run, yes)?
                }
            };
            drop(_log_guard);
            std::process::exit(code);
        }
        Some(Commands::Files { package }) => {
            let code = ops::run_cli_files(&host_backends, &package)?;
            std::process::exit(code);
        }
        Some(Commands::Owns { path }) => {
            let code = ops::run_cli_owns(&host_backends, &path)?;
            std::process::exit(code);
        }
        Some(Commands::Export {
            explicit,
            include_deps,
            no_aur,
            no_flatpak,
            no_snap,
            no_local_apps,
            json: _,
            plain,
            output,
            interactive,
        }) => {
            export::run_cli_export_command(
                &host_backends,
                &app_paths,
                &distro,
                export::ExportCliOpts {
                    explicit,
                    include_deps,
                    no_aur,
                    no_flatpak,
                    no_snap,
                    no_local_apps,
                    plain,
                    output,
                    interactive,
                },
            )
            .await?;
            return Ok(());
        }
        Some(Commands::History { limit, json }) => {
            ops::run_cli_history(app_paths.state_dir.as_deref(), limit, json)?;
            return Ok(());
        }
        Some(Commands::Exec { interactive, cmd }) => {
            let _instance_lock = match app_paths.lock_file.as_deref() {
                Some(path) => Some(InstanceLock::try_acquire(path)?),
                None => None,
            };
            install_panic_hook(log_path)?;
            let reduced_motion = cli.reduced_motion
                || cfg.general.reduced_motion
                || env_truthy("NO_MOTION")
                || env_truthy("REDUCED_MOTION")
                || term.as_deref() == Some("dumb");
            let lc_all = non_empty_env("LC_ALL");
            let lang = non_empty_env("LANG");
            let icons = detect_icon_mode(
                cfg.general.icons,
                term.as_deref(),
                lc_all.as_deref(),
                lang.as_deref(),
            );
            let program = cmd[0].clone();
            let args = cmd[1..].to_vec();
            let label = cmd.join(" ");
            let mut spec = PtyCommandSpec::new(program).args(args);
            spec.no_color = theme.monochrome;
            spec.scrollback_rows = cfg.general.scrollback_rows;

            let backend_name = host_backends
                .primary_backend_id()
                .map_or("exec", |id| match id {
                    BackendId::Arch => "pacman",
                    BackendId::Apt => "apt",
                    BackendId::Dnf => "dnf",
                    _ => "exec",
                });
            let mut state = AppState::new(
                distro.clone(),
                backend_name,
                theme,
                color_depth,
                icons,
                reduced_motion,
            );
            let key_warnings = state.apply_config(&cfg);
            startup_warnings.extend(key_warnings);
            state.reduced_motion = reduced_motion;
            if !startup_warnings.is_empty() {
                state.status_notice = Some(startup_warnings.join(" | "));
            }
            let _session = TerminalSession::enter()?;
            let (msg_tx, mut msg_rx) = mpsc::channel(128);
            runtime::run_event_loop(
                &mut state,
                msg_tx,
                &mut msg_rx,
                RuntimeContext {
                    backends: host_backends,
                    cfg,
                    config_file: app_paths.config_file,
                    cache_file: app_paths.cache_file,
                    data_dir: app_paths.data_dir,
                    state_dir: app_paths.state_dir,
                    distro_id: distro,
                    initial_exec: Some(InitialExec {
                        spec,
                        interactive,
                        label,
                    }),
                    tui_mode: TuiSourceMode::Default,
                },
            )
            .await?;
            return Ok(());
        }
        Some(Commands::Complete { .. } | Commands::Completions { .. }) => {
            unreachable!("handled above")
        }
        None => {}
    }

    install_panic_hook(log_path)?;
    let _instance_lock = match app_paths.lock_file.as_deref() {
        Some(path) => Some(InstanceLock::try_acquire(path)?),
        None => None,
    };

    let reduced_motion = cli.reduced_motion
        || cfg.general.reduced_motion
        || env_truthy("NO_MOTION")
        || env_truthy("REDUCED_MOTION")
        || term.as_deref() == Some("dumb");
    let lc_all = non_empty_env("LC_ALL");
    let lang = non_empty_env("LANG");
    let icons = detect_icon_mode(
        cfg.general.icons,
        term.as_deref(),
        lc_all.as_deref(),
        lang.as_deref(),
    );

    tracing::info!(
        distro = %distro,
        theme = %theme.id,
        color_depth = ?color_depth,
        reduced_motion,
        "starting rig TUI"
    );

    let mut state = AppState::new(
        distro.clone(),
        "detecting backends...",
        theme,
        color_depth,
        icons,
        reduced_motion,
    );
    let key_warnings = state.apply_config(&cfg);
    startup_warnings.extend(key_warnings);
    state.reduced_motion = reduced_motion;
    state.has_aur_helper = aur_label.is_some();
    state.has_flatpak = host_backends.flatpak.is_some();
    state.has_snap = host_backends.snap.is_some();
    state.source_status = runtime::build_source_status(&host_backends, &cfg, is_arch);
    state.repo_caps = runtime::build_repo_caps(&host_backends);
    state.recompute_chips();
    if let Some(stale) = ops::check_stale_active_run(app_paths.state_dir.as_deref()) {
        startup_warnings.push(stale);
        ops::clear_active_run_marker(app_paths.state_dir.as_deref());
    }
    if !startup_warnings.is_empty() {
        state.status_notice = Some(startup_warnings.join(" | "));
    }

    let tui_mode = if cli.all {
        TuiSourceMode::All
    } else if cli.aur || host_backends.aur_scoped {
        TuiSourceMode::Aur
    } else if cli.official
        || cli
            .backend
            .as_deref()
            .is_some_and(|b| matches!(b.to_ascii_lowercase().as_str(), "pacman" | "arch"))
    {
        TuiSourceMode::Official
    } else if (is_arch && host_backends.aur.is_some())
        || host_backends.flatpak.is_some()
        || host_backends.snap.is_some()
    {
        // Interactive TUI lazy-loads installed AUR/Flatpak/Snap packages in background and
        // queries live remote search on demand (never in non-TUI CLI mode unless --aur/--all).
        TuiSourceMode::Default
    } else {
        TuiSourceMode::Official
    };
    if tui_mode == TuiSourceMode::Official {
        state.has_aur_helper = false;
        state.has_flatpak = false;
        state.has_snap = false;
        state.recompute_chips();
        if cli.official && startup_warnings.is_empty() {
            state.status_notice = Some("Official repositories only (--official).".to_owned());
        }
    } else if tui_mode == TuiSourceMode::Aur {
        state.has_flatpak = false;
        state.has_snap = false;
        state.recompute_chips();
    }
    let mut missing = state.source_status.unignored_missing();
    let initial_prompt = if !missing.is_empty() {
        let first = missing.remove(0);
        let aur_in_repo = if first == MissingSourceKind::AurHelper {
            multi_source::is_pkg_in_pacman_repo("paru")
        } else {
            false
        };
        Some((first, aur_in_repo, missing))
    } else {
        None
    };
    let _session = TerminalSession::enter()?;
    let (msg_tx, mut msg_rx) = mpsc::channel(128);
    if let Some((kind, aur_in_repo, remaining)) = initial_prompt {
        let _ = msg_tx.try_send(rig_tui::Msg::OpenMissingSourcePrompt {
            kind,
            aur_in_repo,
            remaining,
        });
    }
    runtime::run_event_loop(
        &mut state,
        msg_tx,
        &mut msg_rx,
        RuntimeContext {
            backends: host_backends,
            cfg,
            config_file: app_paths.config_file,
            cache_file: app_paths.cache_file,
            data_dir: app_paths.data_dir,
            state_dir: app_paths.state_dir,
            distro_id: distro,
            initial_exec: None,
            tui_mode,
        },
    )
    .await?;
    tracing::info!("exiting rig TUI");

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use tempfile::TempDir;

    #[test]
    fn rotate_log_if_oversized_handles_missing_small_large_and_symlink() {
        let tmp = TempDir::new().unwrap();
        let log = tmp.path().join("rig.log");
        rotate_log_if_oversized(&log, 10);
        assert!(!log.exists());

        fs::write(&log, "small").unwrap();
        rotate_log_if_oversized(&log, 10);
        assert!(log.exists());
        assert!(!tmp.path().join("rig.log.1").exists());

        fs::write(&log, "0123456789abcdef").unwrap();
        rotate_log_if_oversized(&log, 10);
        assert!(!log.exists());
        assert_eq!(
            fs::read_to_string(tmp.path().join("rig.log.1")).unwrap(),
            "0123456789abcdef"
        );

        let target = tmp.path().join("real.log");
        fs::write(&target, "0123456789abcdef").unwrap();
        std::os::unix::fs::symlink(&target, &log).unwrap();
        rotate_log_if_oversized(&log, 10);
        assert!(log.is_symlink());
        assert!(target.exists());
    }

    #[test]
    fn init_file_tracing_creates_private_dir_and_log_file() {
        let tmp = TempDir::new().unwrap();
        let log = tmp.path().join("state/rig.log");
        let guard = init_file_tracing(Some(&log));
        assert!(log.is_file());
        let dir_mode = fs::metadata(tmp.path().join("state"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let file_mode = fs::metadata(&log).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);
        drop(guard);
        assert!(init_file_tracing(None).is_none());
    }

    #[test]
    fn command_requests_flatpak_and_resolve_configured_theme_cover_all_cases() {
        assert!(!command_requests_flatpak(&None));
        assert!(command_requests_flatpak(&Some(Commands::Search {
            aur: false,
            flatpak: true,
            all: false,
            query: vec!["calc".to_owned()],
        })));
        assert!(!command_requests_flatpak(&Some(Commands::Search {
            aur: true,
            flatpak: false,
            all: false,
            query: vec!["paru".to_owned()],
        })));

        let depth = rig_tui::ColorDepth::Truecolor;
        let (_, warn) = resolve_configured_theme(&ThemeId::TokyoNight, &[], depth);
        assert!(warn.is_none());

        let (_, missing_warn) =
            resolve_configured_theme(&ThemeId::Custom("missing".to_owned()), &[], depth);
        assert!(missing_warn.unwrap().contains("not found"));

        let bad_spec = ThemeOverride {
            id: "bad".to_owned(),
            display_name: Some("Bad".to_owned()),
            base: Some("tokyo-night".to_owned()),
            bg: Some("not-a-color".to_owned()),
            surface: None,
            surface_alt: None,
            border: None,
            border_ui: None,
            border_focus: None,
            text: None,
            text_muted: None,
            accent: None,
            accent_alt: None,
            success: None,
            warning: None,
            danger: None,
            info: None,
            selection_bg: None,
            selection_fg: None,
            repo_core: None,
            repo_extra: None,
            repo_multilib: None,
            repo_aur: None,
            repo_thirdparty: None,
        };
        let (fallback, invalid_warn) =
            resolve_configured_theme(&ThemeId::Custom("bad".to_owned()), &[bad_spec], depth);
        assert_eq!(fallback.id, "terminal");
        assert!(invalid_warn.unwrap().contains("Invalid custom theme"));
    }
}
