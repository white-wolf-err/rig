mod catalog_service;
mod cli;
mod config_io;
mod paths;
mod runtime;
mod terminal_guard;

use std::env;
use std::fs::{self, OpenOptions};
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;

use clap::Parser;
use rig_core::{BackendId, PkgKey, PkgScope, ThemeId, TxRequest};
use rig_exec::{InstanceLock, PtyCommandSpec, run_askpass_client};
use rig_tui::{
    AppState, ColorEnv, ThemeOverride, detect_color_depth, detect_icon_mode, resolve_custom_theme,
    resolve_theme,
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::EnvFilter;

use crate::catalog_service::{
    CliListOpts, CliTxOpts, HostBackends, resolve_pkg_keys, run_cli_aur_search, run_cli_complete,
    run_cli_info, run_cli_list, run_cli_non_arch_tx, run_cli_search, run_cli_tx,
};
use crate::cli::{Cli, Commands};
use crate::config_io::{load_config, load_custom_themes};
use crate::paths::{detect_distro_id, resolve_app_paths};
use crate::runtime::{InitialExec, RuntimeContext};
use crate::terminal_guard::{TerminalSession, install_panic_hook};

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

    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .ok()?;
    let (non_blocking, guard) = tracing_appender::non_blocking(file);

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(non_blocking)
        .with_ansi(false)
        .try_init();

    Some(guard)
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

#[tokio::main]
async fn main() -> color_eyre::Result<()> {
    let cli = Cli::parse();

    if let Some(sock_path) = cli.askpass_client {
        run_askpass_client(&sock_path)?;
        return Ok(());
    }

    let distro = detect_distro_id();
    let app_paths = resolve_app_paths(cli.config, &distro);
    let cfg_outcome = load_config(app_paths.config_file.as_deref());
    let mut cfg = cfg_outcome.config;

    let host_backends = HostBackends::probe(
        Path::new("/etc/os-release"),
        cfg.general.aur_helper,
        cli.backend.as_deref(),
    );
    let registry = host_backends.to_registry();

    if cli.backends {
        let cancel = CancellationToken::new();
        let list = registry.list();
        if list.is_empty() {
            println!("0 backends available for filter {:?}", cli.backend);
            std::process::exit(1);
        }
        for b in list {
            let det = b.detect(&cancel).await;
            let status = if det.available {
                det.version
                    .as_deref()
                    .map_or_else(|| "available".to_owned(), |v| format!("available ({v})"))
            } else {
                "unavailable".to_owned()
            };
            println!("{}: {}", b.id(), status);
        }
        return Ok(());
    }

    // Fast cache-only completion path: zero tracing init, zero subprocesses, zero network (`RT-21`).
    if let Some(Commands::Complete { scope, prefix }) = cli.command {
        let stamps = host_backends.primary_source_stamps();
        if !stamps.is_empty() {
            run_cli_complete(&stamps, app_paths.cache_file.as_deref(), &scope, &prefix);
        }
        return Ok(());
    }

    let log_path = app_paths.state_dir.as_ref().map(|d| d.join("rig.log"));
    let _log_guard = init_file_tracing(log_path.as_deref());

    if cli.backend.is_some()
        && registry.list().is_empty()
        && !matches!(cli.command, Some(Commands::Exec { .. }))
    {
        eprintln!(
            "error: backend {:?} is not available on this host",
            cli.backend.as_deref().unwrap_or("")
        );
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
    if let Some(w) = cfg_outcome.warning {
        startup_warnings.push(w);
    }
    let (theme, theme_warning) =
        resolve_configured_theme(&cfg.general.theme, &custom_themes, color_depth);
    if let Some(w) = theme_warning {
        startup_warnings.push(w);
    }

    let aur = host_backends.aur.clone();
    let aur_label = aur.as_ref().map(|a| a.helper_kind().as_str().to_owned());

    match cli.command {
        Some(Commands::Search {
            aur: aur_only,
            query,
        }) => {
            let joined = query.join(" ");
            if aur_only {
                let helper = aur
                    .as_deref()
                    .ok_or_else(|| color_eyre::eyre::eyre!("No AUR helper (paru/yay) found"))?;
                run_cli_aur_search(helper, &joined).await?;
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
            installed,
            updates,
            orphans,
            explicit,
            foreign,
        }) => {
            let primary = host_backends
                .primary_backend()
                .ok_or_else(|| color_eyre::eyre::eyre!("No supported backend available"))?;
            let stamps = host_backends.primary_source_stamps();
            run_cli_list(
                primary.as_ref(),
                stamps,
                app_paths.cache_file.as_deref(),
                &distro,
                CliListOpts {
                    installed,
                    updates,
                    orphans,
                    explicit,
                    foreign,
                },
            )
            .await?;
            return Ok(());
        }
        Some(Commands::Info { package }) => {
            let primary = host_backends
                .primary_backend()
                .ok_or_else(|| color_eyre::eyre::eyre!("No supported backend available"))?;
            let stamps = host_backends.primary_source_stamps();
            run_cli_info(
                primary.as_ref(),
                aur.as_deref(),
                stamps,
                app_paths.cache_file.as_deref(),
                &distro,
                &package,
            )
            .await?;
            return Ok(());
        }
        Some(Commands::Install {
            dry_run,
            yes,
            packages,
        }) => {
            let _lock = match (!dry_run)
                .then_some(app_paths.lock_file.as_deref())
                .flatten()
            {
                Some(path) => Some(InstanceLock::try_acquire(path)?),
                None => None,
            };
            let opts = CliTxOpts {
                dry_run,
                yes,
                no_color: theme.monochrome,
                aur_scoped: host_backends.aur_scoped,
            };
            let code = if let Some(arch) = &host_backends.arch {
                run_cli_tx(
                    arch,
                    aur.as_deref(),
                    app_paths.cache_file.as_deref(),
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
                run_cli_non_arch_tx(apt.as_ref(), Some(apt.as_ref()), &cfg, req, opts).await?
            } else if let Some(dnf) = &host_backends.dnf {
                let req = TxRequest {
                    install: packages
                        .iter()
                        .map(|n| PkgKey::new(BackendId::Dnf, "dnf", PkgScope::System, n.as_str()))
                        .collect(),
                    remove: Vec::new(),
                    upgrade: false,
                };
                run_cli_non_arch_tx(dnf.as_ref(), None, &cfg, req, opts).await?
            } else {
                return Err(color_eyre::eyre::eyre!("No supported backend available"));
            };
            std::process::exit(code);
        }
        Some(Commands::Remove {
            dry_run,
            yes,
            packages,
        }) => {
            let _lock = match (!dry_run)
                .then_some(app_paths.lock_file.as_deref())
                .flatten()
            {
                Some(path) => Some(InstanceLock::try_acquire(path)?),
                None => None,
            };
            let opts = CliTxOpts {
                dry_run,
                yes,
                no_color: theme.monochrome,
                aur_scoped: host_backends.aur_scoped,
            };
            let code = if let Some(arch) = &host_backends.arch {
                run_cli_tx(
                    arch,
                    aur.as_deref(),
                    app_paths.cache_file.as_deref(),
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
                run_cli_non_arch_tx(apt.as_ref(), Some(apt.as_ref()), &cfg, req, opts).await?
            } else if let Some(dnf) = &host_backends.dnf {
                let req = TxRequest {
                    install: Vec::new(),
                    remove: packages
                        .iter()
                        .map(|n| PkgKey::new(BackendId::Dnf, "dnf", PkgScope::System, n.as_str()))
                        .collect(),
                    upgrade: false,
                };
                run_cli_non_arch_tx(dnf.as_ref(), None, &cfg, req, opts).await?
            } else {
                return Err(color_eyre::eyre::eyre!("No supported backend available"));
            };
            std::process::exit(code);
        }
        Some(Commands::Update { dry_run, yes }) => {
            let _lock = match (!dry_run)
                .then_some(app_paths.lock_file.as_deref())
                .flatten()
            {
                Some(path) => Some(InstanceLock::try_acquire(path)?),
                None => None,
            };
            let opts = CliTxOpts {
                dry_run,
                yes,
                no_color: theme.monochrome,
                aur_scoped: host_backends.aur_scoped,
            };
            let code = if let Some(arch) = &host_backends.arch {
                run_cli_tx(
                    arch,
                    aur.as_deref(),
                    app_paths.cache_file.as_deref(),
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
                run_cli_non_arch_tx(apt.as_ref(), Some(apt.as_ref()), &cfg, req, opts).await?
            } else if let Some(dnf) = &host_backends.dnf {
                let req = TxRequest {
                    install: Vec::new(),
                    remove: Vec::new(),
                    upgrade: true,
                };
                run_cli_non_arch_tx(dnf.as_ref(), None, &cfg, req, opts).await?
            } else {
                return Err(color_eyre::eyre::eyre!("No supported backend available"));
            };
            std::process::exit(code);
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
                    distro_id: distro,
                    initial_exec: Some(InitialExec {
                        spec,
                        interactive,
                        label,
                    }),
                },
            )
            .await?;
            return Ok(());
        }
        Some(Commands::Complete { .. }) => unreachable!("handled above"),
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
    state.recompute_chips();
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
            distro_id: distro,
            initial_exec: None,
        },
    )
    .await?;

    Ok(())
}
