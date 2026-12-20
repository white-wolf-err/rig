use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use compact_str::CompactString;
use rig_backends::{
    AptBackend, ArchBackend, AurBackend, Backend, BackendError, BackendRegistry, CacheReadOutcome,
    CachedCatalog, CommandSpec, DnfBackend, ExecOpts, ProgressExtractor, QueryContext,
    load_catalog_validated, read_os_release, with_validated_archive, write_catalog_atomic,
};
use rig_core::{
    AurHelperMode, BackendId, Catalog, Config, LockStatus, Package, PkgKey, PkgScope,
    ProgressState, Tab, TermSnapshot, TxPlan, TxRequest, format_bytes_iec, parse_query,
};
use rig_exec::{
    AskpassSocketGuard, EscalatorKind, PtyCommandSpec, PtyHandle, build_elevated_pty_spec,
    detect_escalator, has_cached_credentials,
};
use rig_tui::{NucleoSearchEngine, SearchEngine};
use rustix::fs::{FileType, Mode, mknodat};
use rustix::termios::{LocalModes, OptionalActions, tcgetattr, tcsetattr};
use secrecy::SecretString;
use tempfile::{Builder, TempDir};
use tokio_util::sync::CancellationToken;

/// Discovered host backends filtered by optional `--backend` / `--source` scoping (`RT-20`).
pub struct HostBackends {
    pub arch: Option<Arc<ArchBackend>>,
    pub aur: Option<Arc<AurBackend>>,
    pub apt: Option<Arc<AptBackend>>,
    pub dnf: Option<Arc<DnfBackend>>,
}

impl HostBackends {
    #[must_use]
    pub fn probe(
        os_release_path: &Path,
        aur_mode: AurHelperMode,
        scope_filter: Option<&str>,
    ) -> Self {
        let filter = scope_filter.map(str::to_ascii_lowercase);
        if let Some(ref f) = filter {
            return match f.as_str() {
                "pacman" | "arch" => Self {
                    arch: Some(Arc::new(ArchBackend::default())),
                    aur: None,
                    apt: None,
                    dnf: None,
                },
                "aur" => Self {
                    arch: Some(Arc::new(ArchBackend::default())),
                    aur: AurBackend::probe_system(aur_mode).map(Arc::new),
                    apt: None,
                    dnf: None,
                },
                "apt" => Self {
                    arch: None,
                    aur: None,
                    apt: AptBackend::probe_system().map(Arc::new),
                    dnf: None,
                },
                "dnf" | "dnf5" => Self {
                    arch: None,
                    aur: None,
                    apt: None,
                    dnf: DnfBackend::probe_system().map(Arc::new),
                },
                _ => Self {
                    arch: None,
                    aur: None,
                    apt: None,
                    dnf: None,
                },
            };
        }

        let os = read_os_release(os_release_path);
        let is_arch = os.matches_family("arch") || Path::new("/usr/bin/pacman").is_file();
        let is_debian = !is_arch && os.matches_family("debian");
        let is_fedora =
            !is_arch && !is_debian && (os.matches_family("fedora") || os.matches_family("rhel"));

        let arch = is_arch.then(|| Arc::new(ArchBackend::default()));
        let aur = if is_arch {
            AurBackend::probe_system(aur_mode).map(Arc::new)
        } else {
            None
        };
        let apt = if is_debian || !is_arch {
            AptBackend::probe_system().map(Arc::new)
        } else {
            None
        };
        let dnf = if is_fedora || (!is_arch && apt.is_none()) {
            DnfBackend::probe_system().map(Arc::new)
        } else {
            None
        };

        Self {
            arch,
            aur,
            apt,
            dnf,
        }
    }

    #[must_use]
    pub fn to_registry(&self) -> BackendRegistry {
        let mut reg = BackendRegistry::new();
        if let Some(a) = &self.arch {
            reg.register(a.clone() as Arc<dyn Backend>);
        }
        if let Some(a) = &self.aur {
            reg.register(a.clone() as Arc<dyn Backend>);
        }
        if let Some(a) = &self.apt {
            reg.register(a.clone() as Arc<dyn Backend>);
        }
        if let Some(d) = &self.dnf {
            reg.register(d.clone() as Arc<dyn Backend>);
        }
        reg
    }
}

/// Creates a private `0700` temp dir containing a `0600` FIFO for `APT::Status-Fd=3` (`D-02` / `RT-11`).
pub fn create_status_fd_fifo() -> io::Result<(TempDir, PathBuf)> {
    let dir = Builder::new()
        .prefix("rig-apt-fifo-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()?;
    let dir_file = File::open(dir.path())?;
    mknodat(
        &dir_file,
        "status.fifo",
        FileType::Fifo,
        Mode::from_raw_mode(0o600),
        0,
    )
    .map_err(io::Error::from)?;
    let fifo_path = dir.path().join("status.fifo");
    Ok((dir, fifo_path))
}

/// Loads a stamp-validated `rkyv` catalog when fresh, or returns `None` if cold/stale/corrupt.
#[must_use]
pub fn try_load_warm_catalog(arch: &ArchBackend, cache_file: Option<&Path>) -> Option<Catalog> {
    let path = cache_file?;
    let stamps = arch.source_stamps();
    match load_catalog_validated(path, &stamps) {
        CacheReadOutcome::Hit(cat) => Some(cat),
        CacheReadOutcome::Miss(_) => None,
    }
}

/// Synchronizes fresh catalog state from the Arch backend and atomically updates `cache_file`.
pub async fn sync_and_cache_catalog(
    arch: &ArchBackend,
    cache_file: Option<&Path>,
    distro_id: &str,
    cancel: &CancellationToken,
) -> Result<Catalog, BackendError> {
    let ctx = QueryContext::new();
    let snap = arch.sync_snapshot(&ctx, cancel).await?;
    let mut catalog = Catalog {
        distro_id: CompactString::new(distro_id),
        packages: snap.packages,
        repo_counts: Vec::new(),
    };
    catalog.recompute_repo_counts();

    if let Some(path) = cache_file {
        let stamps = arch.source_stamps();
        let cached = CachedCatalog {
            stamps,
            catalog: catalog.clone(),
        };
        if let Err(err) = write_catalog_atomic(path, &cached) {
            tracing::warn!(error = %err, path = %path.display(), "failed writing catalog cache");
        }
    }

    Ok(catalog)
}

pub async fn load_or_sync_catalog(
    arch: &ArchBackend,
    cache_file: Option<&Path>,
    distro_id: &str,
    cancel: &CancellationToken,
) -> Result<Arc<Catalog>, BackendError> {
    if let Some(cat) = try_load_warm_catalog(arch, cache_file) {
        return Ok(Arc::new(cat));
    }
    let fresh = sync_and_cache_catalog(arch, cache_file, distro_id, cancel).await?;
    Ok(Arc::new(fresh))
}

#[must_use]
pub fn resolve_pkg_keys(
    catalog: &Catalog,
    specs: &[String],
    prefer_installed: bool,
) -> Vec<PkgKey> {
    let mut keys = Vec::with_capacity(specs.len());
    for raw in specs {
        if let Some((repo, name)) = raw.split_once('/') {
            let backend = if repo.eq_ignore_ascii_case("aur") {
                BackendId::Aur
            } else {
                BackendId::Arch
            };
            keys.push(PkgKey::new(backend, repo, PkgScope::System, name));
            continue;
        }
        let found = if prefer_installed {
            catalog
                .packages
                .iter()
                .find(|p| p.key.name == raw.as_str() && p.installed)
                .or_else(|| catalog.packages.iter().find(|p| p.key.name == raw.as_str()))
        } else {
            catalog.packages.iter().find(|p| p.key.name == raw.as_str())
        };
        if let Some(pkg) = found {
            keys.push(pkg.key.clone());
        } else {
            keys.push(PkgKey::new(
                BackendId::Arch,
                "",
                PkgScope::System,
                raw.as_str(),
            ));
        }
    }
    keys
}

/// Computes `protected_targets` present in `plan.to_remove`.
#[must_use]
pub fn protected_targets_for_plan(
    arch: &ArchBackend,
    catalog: &Catalog,
    plan: &TxPlan,
) -> Vec<PkgKey> {
    let protected_set = arch.protected_packages(&catalog.packages);
    let protected_names: BTreeSet<&str> = protected_set.iter().map(|k| k.name.as_str()).collect();
    plan.to_remove
        .iter()
        .filter(|k| protected_set.contains(*k) || protected_names.contains(k.name.as_str()))
        .cloned()
        .collect()
}

/// Observes rendered VT rows from `snap` into a backend `ProgressExtractor` without raw regex byte splitting.
pub fn observe_snapshot_progress(
    snap: &TermSnapshot,
    extractor: &mut dyn ProgressExtractor,
    state: &mut ProgressState,
) {
    for line in extract_non_empty_lines(snap) {
        extractor.observe_line(&line, state);
    }
}

/// Formats lock errors clearly without deleting lockfiles (`RT-27b`).
#[must_use]
pub fn format_lock_error(lock: &LockStatus) -> Option<String> {
    match lock {
        LockStatus::Unlocked => None,
        LockStatus::Locked {
            path,
            holder_pid,
            holder_cmd,
            possibly_stale,
        } => {
            let pid_info = match (holder_pid, holder_cmd) {
                (Some(pid), Some(cmd)) => format!("held by pid {pid} ({cmd})"),
                (Some(pid), None) => format!("held by pid {pid}"),
                _ if *possibly_stale => {
                    "no active pacman process detected — possibly stale; inspect before removing manually"
                        .to_owned()
                }
                _ => "active database lock".to_owned(),
            };
            Some(format!("Database locked at {path} ({pid_info})"))
        }
    }
}

/// Builds a `PtyCommandSpec` for `CommandSpec` using `rig_exec` privilege isolation (`RT-17` / `RT-19`).
pub fn wrap_command_with_privilege(
    cmd: &CommandSpec,
    cfg: &Config,
    askpass_guard: Option<&AskpassSocketGuard>,
    scrollback_rows: usize,
    no_color: bool,
    pty_size: (u16, u16),
) -> Result<(PtyCommandSpec, EscalatorKind), String> {
    if !cmd.needs_root {
        let mut spec = PtyCommandSpec::new(&cmd.program)
            .args(cmd.args.iter().cloned())
            .size(pty_size.0, pty_size.1);
        spec.no_color = no_color;
        spec.scrollback_rows = scrollback_rows;
        spec.scrub_askpass_env = true;
        return Ok((spec, EscalatorKind::DirectRoot));
    }

    let escalator = detect_escalator(cfg.general.privilege_escalator)
        .ok_or_else(|| "Neither sudo nor doas was found in $PATH".to_owned())?;
    let debian_noninteractive = cmd
        .env
        .iter()
        .any(|(k, v)| k == "DEBIAN_FRONTEND" && v == "noninteractive");

    let mut spec = build_elevated_pty_spec(
        escalator,
        askpass_guard.map(|g| (g, rig_core::AskpassMode::Socket)),
        &cmd.program,
        &cmd.args,
        debian_noninteractive,
    )
    .size(pty_size.0, pty_size.1);
    if escalator == EscalatorKind::DirectRoot {
        for (k, v) in &cmd.env {
            spec.env.push((k.clone(), v.clone()));
        }
    }
    spec.no_color = no_color;
    spec.scrollback_rows = scrollback_rows;
    Ok((spec, escalator))
}

/// Prints matching packages cleanly in headless `rig search <query>` mode.
pub async fn run_cli_search(
    arch: &ArchBackend,
    cache_file: Option<&Path>,
    distro_id: &str,
    query: &str,
) -> color_eyre::Result<()> {
    let cancel = CancellationToken::new();
    let catalog = load_or_sync_catalog(arch, cache_file, distro_id, &cancel).await?;
    let ast = parse_query(query);
    let mut engine = NucleoSearchEngine::new(Arc::new(|| {}));
    engine.set_catalog(&catalog);

    let mut outcome = engine.query(&catalog, Tab::Install, &ast, 50);
    while outcome.running {
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        outcome = engine.tick(&catalog, Tab::Install, &ast, 20);
    }

    for &idx in &outcome.indices {
        let pkg = &catalog.packages[idx];
        let mut tags = Vec::new();
        if pkg.installed {
            tags.push("installed");
        }
        if pkg.has_update {
            tags.push("update");
        }
        if pkg.foreign {
            tags.push("foreign");
        }
        let tag_str = if tags.is_empty() {
            String::new()
        } else {
            format!(" [{}]", tags.join(", "))
        };
        println!(
            "{}/{} {}{} — {}",
            pkg.key.repo, pkg.key.name, pkg.version, tag_str, pkg.desc
        );
    }
    println!("({} matches)", outcome.indices.len());
    Ok(())
}

/// On-demand unprivileged AUR search (`paru`/`yay`, scrubbed env; zero eager preload).
pub async fn run_cli_aur_search(aur: &AurBackend, query: &str) -> color_eyre::Result<()> {
    let cancel = CancellationToken::new();
    let results = aur.search_aur(query, &cancel).await?;
    for pkg in &results {
        println!("aur/{} {} — {}", pkg.key.name, pkg.version, pkg.desc);
    }
    println!("({} AUR matches)", results.len());
    Ok(())
}

/// Filter flags for `rig list`.
#[derive(Debug, Clone, Copy)]
pub struct CliListOpts {
    pub installed: bool,
    pub updates: bool,
    pub orphans: bool,
    pub explicit: bool,
    pub foreign: bool,
}

pub async fn run_cli_list(
    arch: &ArchBackend,
    cache_file: Option<&Path>,
    distro_id: &str,
    opts: CliListOpts,
) -> color_eyre::Result<()> {
    let cancel = CancellationToken::new();
    let catalog = load_or_sync_catalog(arch, cache_file, distro_id, &cancel).await?;
    let mut count = 0usize;
    for pkg in &catalog.packages {
        if opts.installed && !pkg.installed {
            continue;
        }
        if opts.updates && !pkg.has_update {
            continue;
        }
        if opts.orphans && !pkg.orphan {
            continue;
        }
        if opts.explicit && !(pkg.installed && pkg.explicit) {
            continue;
        }
        if opts.foreign && !pkg.foreign {
            continue;
        }
        println!("{}/{} {}", pkg.key.repo, pkg.key.name, pkg.version);
        count += 1;
    }
    println!("({count} packages)");
    Ok(())
}

/// Cache-only zero-copy shell completion output (`< 50 ms`, zero subprocess or network calls, `RT-21`).
pub fn run_cli_complete(arch: &ArchBackend, cache_file: Option<&Path>, scope: &str, prefix: &str) {
    let Some(path) = cache_file else {
        return;
    };
    let stamps = arch.source_stamps();
    let lower_prefix = prefix.to_ascii_lowercase();
    let only_installed = scope.eq_ignore_ascii_case("remove");
    let only_updates = scope.eq_ignore_ascii_case("update");

    let _ = with_validated_archive(path, &stamps, |archived| {
        let mut emitted = 0usize;
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        for pkg in archived.catalog.packages.iter() {
            if only_installed && !pkg.installed {
                continue;
            }
            if only_updates && !pkg.has_update {
                continue;
            }
            let name = pkg.key.name.as_str();
            if !lower_prefix.is_empty() && !name.to_ascii_lowercase().starts_with(&lower_prefix) {
                continue;
            }
            if seen.insert(name) {
                println!("{name}");
                emitted += 1;
                if emitted >= 200 {
                    break;
                }
            }
        }
    });
}

/// Prints `pacman -Si`/`-Qi` or `paru`/`yay -Sia` detail cleanly in headless `rig info <pkg>` mode.
pub async fn run_cli_info(
    arch: &ArchBackend,
    aur: Option<&AurBackend>,
    cache_file: Option<&Path>,
    distro_id: &str,
    package: &str,
) -> color_eyre::Result<()> {
    let cancel = CancellationToken::new();
    let catalog = load_or_sync_catalog(arch, cache_file, distro_id, &cancel).await?;
    let key = resolve_pkg_keys(&catalog, &[package.to_owned()], false)
        .into_iter()
        .next()
        .expect("one resolved key");
    let detail = if key.backend == BackendId::Aur {
        let helper = aur.ok_or_else(|| color_eyre::eyre::eyre!("No AUR helper found in $PATH"))?;
        helper.inspect(&key, &cancel).await?
    } else {
        arch.inspect(&key, &cancel).await?
    };

    println!("Package   : {}/{}", key.repo, key.name);
    if let Some(m) = detail.maintainer {
        println!("Packager  : {m}");
    }
    if let Some(l) = detail.license {
        println!("License   : {l}");
    }
    if let Some(u) = detail.url {
        println!("URL       : {u}");
    }
    println!(
        "Download  : {}",
        detail
            .download_size
            .map_or_else(|| "unknown".to_owned(), format_bytes_iec)
    );
    println!(
        "Installed : {}",
        detail
            .installed_size
            .map_or_else(|| "unknown".to_owned(), format_bytes_iec)
    );
    if !detail.depends.is_empty() {
        let deps: Vec<&str> = detail.depends.iter().map(|d| d.as_str()).collect();
        println!("Depends   : {}", deps.join("  "));
    }
    if !detail.conflicts.is_empty() {
        let c: Vec<&str> = detail.conflicts.iter().map(|s| s.as_str()).collect();
        println!("Conflicts : {}", c.join("  "));
    }
    Ok(())
}

/// Options for headless CLI transaction execution.
#[derive(Debug, Clone, Copy)]
pub struct CliTxOpts {
    pub dry_run: bool,
    pub yes: bool,
    pub no_color: bool,
}

/// Plans, checks locks/protected targets, and executes native/mixed-AUR transactions via `PtyHandle`.
pub async fn run_cli_tx(
    arch: &ArchBackend,
    aur: Option<&AurBackend>,
    cache_file: Option<&Path>,
    distro_id: &str,
    cfg: &Config,
    req_builder: impl FnOnce(&Catalog) -> TxRequest,
    opts: CliTxOpts,
) -> color_eyre::Result<i32> {
    let cancel = CancellationToken::new();
    if let Some(lock_err) = format_lock_error(&arch.check_locks()) {
        eprintln!("error: {lock_err}");
        return Ok(1);
    }

    let catalog = load_or_sync_catalog(arch, cache_file, distro_id, &cancel).await?;
    let req = req_builder(&catalog);
    let has_aur = req.install.iter().any(|k| k.backend == BackendId::Aur);

    let remote_updates = if req.upgrade {
        let ctx = QueryContext::new();
        let updates = arch.query_remote_updates(&ctx, &cancel).await?;
        if updates.is_empty() {
            println!("System is up to date.");
            return Ok(0);
        }
        Some(updates)
    } else {
        None
    };

    let mut plan = if has_aur {
        let native_req = TxRequest {
            install: req
                .install
                .iter()
                .filter(|k| k.backend != BackendId::Aur)
                .cloned()
                .collect(),
            remove: req.remove.clone(),
            upgrade: req.upgrade,
        };
        let mut p = if !native_req.install.is_empty()
            || !native_req.remove.is_empty()
            || native_req.upgrade
        {
            arch.plan_tx(&native_req, &cancel).await?
        } else {
            TxPlan::default()
        };
        for aur_key in req.install.iter().filter(|k| k.backend == BackendId::Aur) {
            p.explicit_targets.push(aur_key.clone());
            p.to_install.push(aur_key.clone());
        }
        p.warnings.push(
            "AUR targets run unprivileged after native packages with askpass env scrubbed."
                .to_owned(),
        );
        p
    } else {
        arch.plan_tx(&req, &cancel).await?
    };

    if let Some(updates) = remote_updates
        && plan.to_upgrade.is_empty()
    {
        for name in updates.keys() {
            plan.to_upgrade.push(PkgKey::new(
                BackendId::Arch,
                "sync",
                PkgScope::System,
                name.as_str(),
            ));
        }
    }
    if plan.to_install.is_empty()
        && plan.to_upgrade.is_empty()
        && plan.to_remove.is_empty()
        && plan.conflicts.is_empty()
    {
        println!("Nothing to apply.");
        return Ok(0);
    }

    println!("Transaction Plan (dry-run):");
    if !plan.to_install.is_empty() {
        println!(
            "  Install ({}): {}",
            plan.to_install.len(),
            format_keys(&plan.to_install)
        );
    }
    if !plan.to_upgrade.is_empty() {
        println!(
            "  Upgrade ({}): {}",
            plan.to_upgrade.len(),
            format_keys(&plan.to_upgrade)
        );
    }
    if !plan.to_remove.is_empty() {
        println!(
            "  Remove ({}):  {}",
            plan.to_remove.len(),
            format_keys(&plan.to_remove)
        );
    }
    println!(
        "  Download size: {}",
        plan.download_size
            .map_or_else(|| "unknown".to_owned(), format_bytes_iec)
    );

    for w in &plan.warnings {
        eprintln!("warning: {w}");
    }
    if !plan.conflicts.is_empty() {
        for c in &plan.conflicts {
            eprintln!("conflict: {c}");
        }
        return Ok(1);
    }

    if opts.dry_run {
        return Ok(0);
    }

    let protected = protected_targets_for_plan(arch, &catalog, &plan);
    if !protected.is_empty() {
        if !io::stdin().is_terminal() {
            eprintln!(
                "error: protected packages ({}) require interactive CONFIRM verification.",
                format_keys(&protected)
            );
            return Ok(1);
        }
        eprint!(
            "Protected targets: {}. Type exact CONFIRM to proceed: ",
            format_keys(&protected)
        );
        io::stderr().flush()?;
        let mut line = String::new();
        io::stdin().lock().read_line(&mut line)?;
        if line.trim() != "CONFIRM" {
            println!("Cancelled.");
            return Ok(1);
        }
    } else if !opts.yes {
        if !io::stdin().is_terminal() {
            eprintln!("error: non-interactive execution requires --yes.");
            return Ok(1);
        }
        eprint!("Proceed? [y/N] ");
        io::stderr().flush()?;
        let mut line = String::new();
        io::stdin().lock().read_line(&mut line)?;
        let ans = line.trim().to_ascii_lowercase();
        if ans != "y" && ans != "yes" {
            println!("Cancelled.");
            return Ok(1);
        }
    }

    let cmds: Vec<CommandSpec> = if has_aur {
        let helper = aur.ok_or_else(|| color_eyre::eyre::eyre!("No AUR helper found in $PATH"))?;
        helper.build_mixed_commands(
            arch,
            &plan,
            &ExecOpts {
                interactive: true,
                no_color: opts.no_color,
            },
        )
    } else {
        let escalator = detect_escalator(cfg.general.privilege_escalator)
            .ok_or_else(|| color_eyre::eyre::eyre!("Neither sudo nor doas found in $PATH"))?;
        let interactive_pty = matches!(escalator, EscalatorKind::Doas);
        vec![arch.build_tx_command(
            &plan,
            &ExecOpts {
                interactive: interactive_pty,
                no_color: opts.no_color,
            },
        )]
    };

    let mut exit_code = 0;
    for cmd in cmds {
        let mut askpass_guard = None;
        if cmd.needs_root {
            let escalator = detect_escalator(cfg.general.privilege_escalator)
                .ok_or_else(|| color_eyre::eyre::eyre!("Neither sudo nor doas found in $PATH"))?;
            if escalator == EscalatorKind::Sudo && !has_cached_credentials(EscalatorKind::Sudo) {
                let secret = read_password_from_tty("[rig] sudo password: ")?;
                let exe = std::env::current_exe()?;
                askpass_guard = Some(AskpassSocketGuard::start(&exe, secret)?);
            }
        }

        let term_size = crossterm::terminal::size().unwrap_or((100, 30));
        let (pty_spec, _) = wrap_command_with_privilege(
            &cmd,
            cfg,
            askpass_guard.as_ref(),
            cfg.general.scrollback_rows,
            opts.no_color,
            term_size,
        )
        .map_err(|e| color_eyre::eyre::eyre!(e))?;

        let handle = PtyHandle::spawn(pty_spec)?;
        exit_code = run_pty_streaming(handle).await?;
        drop(askpass_guard);
        if exit_code != 0 {
            break;
        }
    }

    Ok(exit_code)
}

async fn run_pty_streaming(handle: PtyHandle) -> color_eyre::Result<i32> {
    let ctrl = handle.controller();
    let mut snap_rx = handle.subscribe_snapshots();
    let mut wait_task = tokio::task::spawn_blocking(move || handle.wait());
    let mut emitter = StreamLineEmitter::default();

    let completion = loop {
        tokio::select! {
            res = &mut wait_task => {
                break res??;
            }
            _ = tokio::signal::ctrl_c() => {
                let _ = ctrl.interrupt();
            }
            changed = snap_rx.changed() => {
                if changed.is_ok() {
                    let snap = snap_rx.borrow().clone();
                    let cur_lines = extract_non_empty_lines(&snap);
                    if cur_lines.len() > 1 {
                        let stable = &cur_lines[..cur_lines.len() - 1];
                        for line in emitter.observe_live(stable) {
                            println!("{line}");
                        }
                    }
                }
            }
        }
    };

    let final_lines = extract_non_empty_lines(&completion.final_snapshot);
    for line in emitter.finish(&final_lines) {
        println!("{line}");
    }
    Ok(completion.exit_status.code().unwrap_or(1))
}

#[derive(Default)]
struct StreamLineEmitter {
    emitted_history: Vec<String>,
    last_snapshot: Vec<String>,
}

impl StreamLineEmitter {
    fn observe_live(&mut self, lines: &[String]) -> Vec<String> {
        let mut out = Vec::new();
        if self.emitted_history.is_empty() {
            out.extend(lines.iter().cloned());
            self.record_emitted(lines);
            self.last_snapshot = lines.to_vec();
            return out;
        }

        let overlap = suffix_prefix_overlap(&self.emitted_history, lines);
        if overlap > 0 {
            let new_slice = &lines[overlap..];
            out.extend(new_slice.iter().cloned());
            self.record_emitted(new_slice);
            self.last_snapshot = lines.to_vec();
            return out;
        }

        // Multi-line in-place redraw (e.g. `dnf5` updating a progress row above a separator):
        // if the top lines match the previous snapshot, do not re-emit unchanged headers.
        let common_prefix = self
            .last_snapshot
            .iter()
            .zip(lines.iter())
            .take_while(|(a, b)| a == b)
            .count();
        if common_prefix >= 2 {
            self.last_snapshot = lines.to_vec();
            return out;
        }

        out.extend(lines.iter().cloned());
        self.record_emitted(lines);
        self.last_snapshot = lines.to_vec();
        out
    }

    fn finish(&mut self, final_lines: &[String]) -> Vec<String> {
        let mut out = Vec::new();
        let overlap = suffix_prefix_overlap(&self.emitted_history, final_lines);
        if overlap > 0 {
            out.extend(final_lines[overlap..].iter().cloned());
        } else {
            let start = self
                .emitted_history
                .iter()
                .zip(final_lines.iter())
                .take_while(|(a, b)| a == b)
                .count();
            let last_emitted_prefix = self
                .last_snapshot
                .iter()
                .zip(final_lines.iter())
                .take_while(|(a, b)| a == b)
                .count();
            let skip = start.max(last_emitted_prefix);
            for line in &final_lines[skip..] {
                if !self
                    .emitted_history
                    .iter()
                    .rev()
                    .take(64)
                    .any(|e| e == line)
                {
                    out.push(line.clone());
                }
            }
        }
        self.record_emitted(&out);
        out
    }

    fn record_emitted(&mut self, lines: &[String]) {
        for line in lines {
            self.emitted_history.push(line.clone());
        }
        if self.emitted_history.len() > 256 {
            let excess = self.emitted_history.len() - 256;
            self.emitted_history.drain(..excess);
        }
    }
}

fn suffix_prefix_overlap(history: &[String], lines: &[String]) -> usize {
    let max_overlap = history.len().min(lines.len());
    for k in (1..=max_overlap).rev() {
        if history[history.len() - k..] == lines[..k] {
            return k;
        }
    }
    0
}

fn extract_non_empty_lines(snap: &TermSnapshot) -> Vec<String> {
    let cols = usize::from(snap.cols);
    let rows = usize::from(snap.rows);
    if cols == 0 || rows == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut buf = String::with_capacity(cols);
    for r in 0..rows {
        let start = r * cols;
        let end = (start + cols).min(snap.cells.len());
        buf.clear();
        for cell in &snap.cells[start..end] {
            if cell.width > 0 {
                buf.push(cell.ch);
            }
        }
        let trimmed = buf.trim_end();
        if !trimmed.is_empty() {
            out.push(trimmed.to_owned());
        }
    }
    out
}

fn format_keys(keys: &[PkgKey]) -> String {
    keys.iter()
        .map(|k| {
            if k.repo.is_empty() {
                k.name.to_string()
            } else {
                format!("{}/{}", k.repo, k.name)
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn read_password_from_tty(prompt: &str) -> color_eyre::Result<SecretString> {
    let mut tty = OpenOptions::new().read(true).write(true).open("/dev/tty")?;
    tty.write_all(prompt.as_bytes())?;
    tty.flush()?;

    struct EchoGuard<'a> {
        file: &'a File,
        orig: rustix::termios::Termios,
    }
    impl Drop for EchoGuard<'_> {
        fn drop(&mut self) {
            let _ = tcsetattr(self.file, OptionalActions::Now, &self.orig);
            let mut f = self.file;
            let _ = f.write_all(b"\n");
        }
    }

    let orig = tcgetattr(&tty)?;
    let mut hidden = orig.clone();
    hidden.local_modes.remove(LocalModes::ECHO);
    tcsetattr(&tty, OptionalActions::Now, &hidden)?;
    let _guard = EchoGuard { file: &tty, orig };

    let mut buf = String::new();
    io::BufReader::new(&tty).read_line(&mut buf)?;
    while buf.ends_with(['\n', '\r']) {
        buf.pop();
    }
    Ok(SecretString::from(buf))
}

/// Executes an `apt` or `dnf` CLI transaction through the unified PTY engine.
/// For `apt`, creates a private `0700`/`0600` FIFO for `APT::Status-Fd=3` to bypass
/// `sudoers closefrom=3` (`D-02` / `RT-11`).
pub async fn run_cli_non_arch_tx(
    backend: &dyn Backend,
    apt_for_fifo: Option<&AptBackend>,
    cfg: &Config,
    req: TxRequest,
    opts: CliTxOpts,
) -> color_eyre::Result<i32> {
    let cancel = CancellationToken::new();
    if let Some(lock_err) = format_lock_error(&backend.check_locks()) {
        eprintln!("error: {lock_err}");
        return Ok(1);
    }

    let plan = backend.plan_tx(&req, &cancel).await?;
    if plan.to_install.is_empty()
        && plan.to_upgrade.is_empty()
        && plan.to_remove.is_empty()
        && plan.conflicts.is_empty()
    {
        println!("Nothing to apply.");
        return Ok(0);
    }

    println!("Transaction Plan (dry-run):");
    if !plan.to_install.is_empty() {
        println!(
            "  Install ({}): {}",
            plan.to_install.len(),
            format_keys(&plan.to_install)
        );
    }
    if !plan.to_upgrade.is_empty() {
        println!(
            "  Upgrade ({}): {}",
            plan.to_upgrade.len(),
            format_keys(&plan.to_upgrade)
        );
    }
    if !plan.to_remove.is_empty() {
        println!(
            "  Remove ({}):  {}",
            plan.to_remove.len(),
            format_keys(&plan.to_remove)
        );
    }
    println!(
        "  Download size: {}",
        plan.download_size
            .map_or_else(|| "unknown".to_owned(), format_bytes_iec)
    );
    if !plan.conflicts.is_empty() {
        for c in &plan.conflicts {
            eprintln!("conflict: {c}");
        }
        return Ok(1);
    }
    if opts.dry_run {
        return Ok(0);
    }

    let protected = if !plan.to_remove.is_empty() {
        let installed_pkgs = match backend.sync_snapshot(&QueryContext::new(), &cancel).await {
            Ok(snap) => snap.packages,
            Err(_) => plan
                .to_remove
                .iter()
                .map(|k| Package {
                    key: k.clone(),
                    version: CompactString::new(""),
                    installed_version: None,
                    desc: CompactString::new(""),
                    installed_size: None,
                    download_size: None,
                    installed: true,
                    explicit: false,
                    orphan: false,
                    foreign: false,
                    has_update: false,
                })
                .collect(),
        };
        let protected_set = backend.protected_packages(&installed_pkgs);
        let protected_names: BTreeSet<&str> =
            protected_set.iter().map(|k| k.name.as_str()).collect();
        plan.to_remove
            .iter()
            .filter(|k| protected_set.contains(*k) || protected_names.contains(k.name.as_str()))
            .cloned()
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };

    if !protected.is_empty() {
        if !io::stdin().is_terminal() {
            eprintln!(
                "error: protected packages ({}) require interactive CONFIRM verification.",
                format_keys(&protected)
            );
            return Ok(1);
        }
        eprint!(
            "Protected targets: {}. Type exact CONFIRM to proceed: ",
            format_keys(&protected)
        );
        io::stderr().flush()?;
        let mut line = String::new();
        io::stdin().lock().read_line(&mut line)?;
        if line.trim() != "CONFIRM" {
            println!("Cancelled.");
            return Ok(1);
        }
    } else if !opts.yes {
        if !io::stdin().is_terminal() {
            eprintln!("error: non-interactive execution requires --yes.");
            return Ok(1);
        }
        eprint!("Proceed? [y/N] ");
        io::stderr().flush()?;
        let mut line = String::new();
        io::stdin().lock().read_line(&mut line)?;
        let ans = line.trim().to_ascii_lowercase();
        if ans != "y" && ans != "yes" {
            println!("Cancelled.");
            return Ok(1);
        }
    }

    let exec_opts = ExecOpts {
        interactive: false,
        no_color: opts.no_color,
    };
    let (_fifo_dir, cmd, fifo_reader) = if let Some(apt) = apt_for_fifo {
        let (dir, fifo_path) = create_status_fd_fifo()?;
        let reader_fd = rustix::fs::open(
            &fifo_path,
            rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::NONBLOCK,
            Mode::empty(),
        )
        .map_err(io::Error::from)?;
        let mut reader_file = File::from(reader_fd);
        let fifo_done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let reader_done = Arc::clone(&fifo_done);
        let reader = std::thread::Builder::new()
            .name("rig-apt-statusfd".to_owned())
            .spawn(move || {
                let mut extractor = rig_backends::AptStatusFdExtractor::default();
                let mut state = ProgressState::new(None);
                let mut buf = [0u8; 4096];
                let mut pending = String::new();
                loop {
                    match reader_file.read(&mut buf) {
                        Ok(0) => {
                            if reader_done.load(std::sync::atomic::Ordering::Acquire) {
                                break;
                            }
                            std::thread::sleep(std::time::Duration::from_millis(10));
                        }
                        Ok(n) => {
                            pending.push_str(&String::from_utf8_lossy(&buf[..n]));
                            while let Some(pos) = pending.find('\n') {
                                let line = pending[..pos].to_owned();
                                pending.drain(..=pos);
                                extractor.observe_status_line(&line, &mut state);
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            if reader_done.load(std::sync::atomic::Ordering::Acquire) {
                                break;
                            }
                            std::thread::sleep(std::time::Duration::from_millis(10));
                        }
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
                if !pending.is_empty() {
                    extractor.observe_status_line(&pending, &mut state);
                }
            })
            .ok();
        let spec = apt.build_status_fd_fifo_command(&plan, &exec_opts, &fifo_path);
        (Some((dir, fifo_done)), spec, reader)
    } else {
        (None, backend.build_tx_command(&plan, &exec_opts), None)
    };

    let mut askpass_guard = None;
    if cmd.needs_root {
        let escalator = detect_escalator(cfg.general.privilege_escalator)
            .ok_or_else(|| color_eyre::eyre::eyre!("Neither sudo nor doas found in $PATH"))?;
        if escalator == EscalatorKind::Sudo && !has_cached_credentials(EscalatorKind::Sudo) {
            let secret = read_password_from_tty("[rig] sudo password: ")?;
            let exe = std::env::current_exe()?;
            askpass_guard = Some(AskpassSocketGuard::start(&exe, secret)?);
        }
    }

    let term_size = crossterm::terminal::size().unwrap_or((100, 30));
    let (pty_spec, _) = wrap_command_with_privilege(
        &cmd,
        cfg,
        askpass_guard.as_ref(),
        cfg.general.scrollback_rows,
        opts.no_color,
        term_size,
    )
    .map_err(|e| color_eyre::eyre::eyre!(e))?;

    let handle = PtyHandle::spawn(pty_spec)?;
    let exit_code = run_pty_streaming(handle).await?;
    drop(askpass_guard);
    if let Some((_dir, fifo_done)) = _fifo_dir {
        fifo_done.store(true, std::sync::atomic::Ordering::Release);
        if let Some(r) = fifo_reader {
            let _ = r.join();
        }
    }
    Ok(exit_code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rt11_status_fd_fifo_has_private_permissions() {
        let (dir, fifo) = create_status_fd_fifo().expect("create fifo");
        let dir_mode = std::fs::metadata(dir.path())
            .expect("dir meta")
            .permissions()
            .mode()
            & 0o777;
        let fifo_mode = std::fs::metadata(&fifo)
            .expect("fifo meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(fifo_mode, 0o600);
    }

    #[test]
    fn stream_emitter_suppresses_dnf5_multiline_redraw_spam() {
        let mut emitter = StreamLineEmitter::default();
        let hdr = vec![
            "Updating and loading repositories:".to_owned(),
            "Repositories loaded.".to_owned(),
            "Installing: figlet".to_owned(),
        ];
        let mut frame1 = hdr.clone();
        frame1.push("[1/1] figlet 11%".to_owned());
        let mut frame2 = hdr.clone();
        frame2.push("[1/1] figlet 45%".to_owned());
        let mut frame_final = hdr.clone();
        frame_final.push("[1/1] figlet 100%".to_owned());
        frame_final.push("Complete!".to_owned());

        let out1 = emitter.observe_live(&frame1);
        let out2 = emitter.observe_live(&frame2);
        let out3 = emitter.finish(&frame_final);
        let all: Vec<String> = out1.into_iter().chain(out2).chain(out3).collect();
        let hdr_count = all
            .iter()
            .filter(|l| l.as_str() == "Repositories loaded.")
            .count();
        assert_eq!(hdr_count, 1, "header duplicated in {all:?}");
        assert!(all.iter().any(|l| l == "Complete!"));
    }
}
