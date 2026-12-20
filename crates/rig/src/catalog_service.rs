use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use compact_str::CompactString;
use rig_backends::{
    AptBackend, AptStatusFdExtractor, ArchBackend, AurBackend, Backend, BackendError,
    BackendRegistry, CacheReadOutcome, CachedCatalog, CommandSpec, DnfBackend, ExecOpts,
    ProgressExtractor, QueryContext, SourceStamp, load_catalog_validated, read_os_release,
    with_validated_archive, write_catalog_atomic,
};
use rig_core::{
    AskpassMode, AurHelperMode, BackendId, Catalog, Config, LockStatus, Package, PhaseStatus,
    PkgKey, PkgScope, ProgressSignal, ProgressState, SearchConfig, Tab, TermSnapshot, TxPlan,
    TxRequest, format_bytes_iec, parse_query,
};
use rig_exec::{
    AskpassSocketGuard, EscalatorKind, PtyCommandSpec, PtyController, PtyHandle,
    build_elevated_pty_spec, detect_escalator, has_cached_credentials,
};
use rig_tui::{ChipFilter, NucleoSearchEngine, SearchEngine};
use rustix::event::{PollFd, PollFlags, poll};
use rustix::fs::{FileType, Mode, mknodat};
use rustix::termios::{LocalModes, OptionalActions, tcgetattr, tcsetattr};
use secrecy::SecretString;
use tempfile::{Builder, TempDir};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// Discovered host backends filtered by optional `--backend` / `--source` scoping (`RT-20`).
#[derive(Clone)]
pub struct HostBackends {
    pub arch: Option<Arc<ArchBackend>>,
    pub aur: Option<Arc<AurBackend>>,
    pub apt: Option<Arc<AptBackend>>,
    pub dnf: Option<Arc<DnfBackend>>,
    pub aur_scoped: bool,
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
                    aur_scoped: false,
                },
                "aur" => Self {
                    arch: Some(Arc::new(ArchBackend::default())),
                    aur: AurBackend::probe_system(aur_mode).map(Arc::new),
                    apt: None,
                    dnf: None,
                    aur_scoped: true,
                },
                "apt" => Self {
                    arch: None,
                    aur: None,
                    apt: AptBackend::probe_system().map(Arc::new),
                    dnf: None,
                    aur_scoped: false,
                },
                "dnf" | "dnf5" | "dnf4" => Self {
                    arch: None,
                    aur: None,
                    apt: None,
                    dnf: DnfBackend::probe_system().map(Arc::new),
                    aur_scoped: false,
                },
                _ => Self {
                    arch: None,
                    aur: None,
                    apt: None,
                    dnf: None,
                    aur_scoped: false,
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
            aur_scoped: false,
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

    /// Returns the primary system backend (`arch` -> `apt` -> `dnf`) as a trait object.
    #[must_use]
    pub fn primary_backend(&self) -> Option<Arc<dyn Backend>> {
        if let Some(a) = &self.arch {
            return Some(a.clone() as Arc<dyn Backend>);
        }
        if let Some(a) = &self.apt {
            return Some(a.clone() as Arc<dyn Backend>);
        }
        if let Some(d) = &self.dnf {
            return Some(d.clone() as Arc<dyn Backend>);
        }
        None
    }

    #[must_use]
    pub fn primary_source_stamps(&self) -> Vec<SourceStamp> {
        if let Some(a) = &self.arch {
            return a.source_stamps();
        }
        if let Some(a) = &self.apt {
            return a.source_stamps();
        }
        if let Some(d) = &self.dnf {
            return d.source_stamps();
        }
        Vec::new()
    }

    #[must_use]
    pub fn primary_backend_id(&self) -> Option<BackendId> {
        self.primary_backend().map(|b| b.id())
    }
}

/// Active `APT::Status-Fd=3` FIFO reader handle shared by CLI and TUI execution paths.
pub struct StatusFdSession {
    pub fifo_path: PathBuf,
    pub rx: watch::Receiver<ProgressState>,
    _dir: TempDir,
    done: Arc<AtomicBool>,
    reader: Option<JoinHandle<()>>,
}

impl StatusFdSession {
    /// Signals the reader thread to exit after draining buffered bytes and joins it.
    pub fn finish(mut self) {
        self.done.store(true, Ordering::Release);
        if let Some(handle) = self.reader.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for StatusFdSession {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        if let Some(handle) = self.reader.take() {
            let _ = handle.join();
        }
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

/// Spawns a non-blocking `O_RDONLY | O_NONBLOCK` reader on a private `APT::Status-Fd=3` FIFO
/// and publishes extracted `ProgressState` updates over a coalesced `watch` channel.
pub fn spawn_apt_statusfd_session() -> io::Result<StatusFdSession> {
    let (dir, fifo_path) = create_status_fd_fifo()?;
    let reader_fd = rustix::fs::open(
        &fifo_path,
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::NONBLOCK,
        Mode::empty(),
    )
    .map_err(io::Error::from)?;
    let mut reader_file = File::from(reader_fd);
    let done = Arc::new(AtomicBool::new(false));
    let reader_done = Arc::clone(&done);
    let initial = ProgressState::new(None);
    let (tx, rx) = watch::channel(initial.clone());

    let reader = std::thread::Builder::new()
        .name("rig-apt-statusfd".to_owned())
        .spawn(move || {
            let mut extractor = AptStatusFdExtractor::default();
            let mut state = initial;
            let mut buf = [0u8; 4096];
            let mut pending = String::new();
            loop {
                match reader_file.read(&mut buf) {
                    Ok(0) => {
                        if reader_done.load(Ordering::Acquire) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Ok(n) => {
                        pending.push_str(&String::from_utf8_lossy(&buf[..n]));
                        let mut changed = false;
                        while let Some(pos) = pending.find('\n') {
                            let line = pending[..pos].to_owned();
                            pending.drain(..=pos);
                            extractor.observe_status_line(&line, &mut state);
                            changed = true;
                        }
                        if changed {
                            let _ = tx.send(state.clone());
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        if reader_done.load(Ordering::Acquire) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            if !pending.is_empty() {
                extractor.observe_status_line(&pending, &mut state);
                let _ = tx.send(state);
            }
        })?;

    Ok(StatusFdSession {
        fifo_path,
        rx,
        _dir: dir,
        done,
        reader: Some(reader),
    })
}

/// Loads a stamp-validated `rkyv` catalog when fresh, or returns `None` if cold/stale/corrupt.
#[must_use]
pub fn try_load_warm_catalog(stamps: &[SourceStamp], cache_file: Option<&Path>) -> Option<Catalog> {
    let path = cache_file?;
    match load_catalog_validated(path, stamps) {
        CacheReadOutcome::Hit(cat) => Some(cat),
        CacheReadOutcome::Miss(_) => None,
    }
}

/// Synchronizes fresh catalog state from any `Backend` and atomically updates `cache_file`.
pub async fn sync_and_cache_catalog(
    backend: &dyn Backend,
    stamps: Vec<SourceStamp>,
    cache_file: Option<&Path>,
    distro_id: &str,
    cancel: &CancellationToken,
) -> Result<Catalog, BackendError> {
    let ctx = QueryContext::new();
    let snap = backend.sync_snapshot(&ctx, cancel).await?;
    let mut catalog = Catalog {
        distro_id: CompactString::new(distro_id),
        packages: snap.packages,
        repo_counts: Vec::new(),
    };
    catalog.recompute_repo_counts();

    if let Some(path) = cache_file {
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
    backend: &dyn Backend,
    stamps: Vec<SourceStamp>,
    cache_file: Option<&Path>,
    distro_id: &str,
    cancel: &CancellationToken,
) -> Result<Arc<Catalog>, BackendError> {
    if let Some(cat) = try_load_warm_catalog(&stamps, cache_file) {
        return Ok(Arc::new(cat));
    }
    let fresh = sync_and_cache_catalog(backend, stamps, cache_file, distro_id, cancel).await?;
    Ok(Arc::new(fresh))
}

#[must_use]
pub fn resolve_pkg_keys(
    catalog: &Catalog,
    specs: &[String],
    prefer_installed: bool,
    default_backend: BackendId,
) -> Vec<PkgKey> {
    let mut keys = Vec::with_capacity(specs.len());
    for raw in specs {
        if let Some((repo, name)) = raw.split_once('/') {
            let backend = match repo.to_ascii_lowercase().as_str() {
                "aur" => BackendId::Aur,
                "apt" => BackendId::Apt,
                "dnf" | "dnf5" | "dnf4" => BackendId::Dnf,
                _ => {
                    if let Some(pkg) = catalog
                        .packages
                        .iter()
                        .find(|p| p.key.repo.eq_ignore_ascii_case(repo) && p.key.name == name)
                    {
                        keys.push(pkg.key.clone());
                        continue;
                    }
                    default_backend
                }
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
            let fallback_repo = match default_backend {
                BackendId::Apt => "apt",
                BackendId::Dnf => "dnf",
                BackendId::Aur => "aur",
                _ => "",
            };
            keys.push(PkgKey::new(
                default_backend,
                fallback_repo,
                PkgScope::System,
                raw.as_str(),
            ));
        }
    }
    keys
}

/// Computes `protected_targets` present in `plan.to_remove` across any backend.
#[must_use]
pub fn protected_targets_for_plan(
    backend: &dyn Backend,
    catalog: &Catalog,
    plan: &TxPlan,
) -> Vec<PkgKey> {
    let protected_set = backend.protected_packages(&catalog.packages);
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

/// Result of checking database lock state before planning or executing a mutation.
#[derive(Debug, PartialEq, Eq)]
pub enum LockDecision {
    Clear,
    /// Unprivileged caller could not inspect the lockfile (e.g. `0640 root:root` dpkg lock):
    /// warn honestly and let the elevated package manager enforce its own lock.
    Warn(String),
    /// Confirmed active (or stale pacman) lockfile: hard-block without deleting it (`RT-27b`).
    Block(String),
}

/// Evaluates lock status honestly without deleting lockfiles (`RT-27b`).
#[must_use]
pub fn evaluate_lock(lock: &LockStatus) -> LockDecision {
    match lock {
        LockStatus::Unlocked => LockDecision::Clear,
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
                    "no active package-manager process detected — possibly stale; inspect before removing manually"
                        .to_owned()
                }
                _ => "active database lock".to_owned(),
            };
            LockDecision::Block(format!("Database locked at {path} ({pid_info})"))
        }
        LockStatus::Unknown { path, reason } => LockDecision::Warn(format!(
            "Could not pre-check database lock at {path} ({reason}); the package manager will enforce it under elevation"
        )),
    }
}

/// Formats lock errors clearly when hard-blocking (tests & callers).
#[cfg(test)]
#[must_use]
pub fn format_lock_error(lock: &LockStatus) -> Option<String> {
    match evaluate_lock(lock) {
        LockDecision::Clear => None,
        LockDecision::Warn(msg) | LockDecision::Block(msg) => Some(msg),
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
        for (k, v) in &cmd.env {
            spec.env.push((k.clone(), v.clone()));
        }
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
    let extra_env: Vec<String> = cmd
        .env
        .iter()
        .filter(|(k, _)| {
            k != "DEBIAN_FRONTEND"
                && k != "LC_ALL"
                && k != "LANG"
                && k != "COLUMNS"
                && k != "LINES"
                && k != "RIG_SUDO_PASS"
                && k != "SUDO_ASKPASS"
                && k != "SSH_ASKPASS"
        })
        .map(|(k, v)| format!("{k}={v}"))
        .collect();

    let (eff_prog, eff_args) = if escalator != EscalatorKind::DirectRoot && !extra_env.is_empty() {
        let mut args = extra_env;
        args.push(cmd.program.clone());
        args.extend(cmd.args.iter().cloned());
        ("env".to_owned(), args)
    } else {
        (cmd.program.clone(), cmd.args.clone())
    };

    let mut spec = build_elevated_pty_spec(
        escalator,
        askpass_guard.map(|g| (g, AskpassMode::Socket)),
        &eff_prog,
        &eff_args,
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

/// Prints matching packages cleanly in headless `rig search <query>` mode across any backend.
pub async fn run_cli_search(
    backend: &dyn Backend,
    stamps: Vec<SourceStamp>,
    cache_file: Option<&Path>,
    distro_id: &str,
    search_cfg: SearchConfig,
    query: &str,
) -> color_eyre::Result<()> {
    let cancel = CancellationToken::new();
    let catalog = load_or_sync_catalog(backend, stamps, cache_file, distro_id, &cancel).await?;
    let ast = parse_query(query);
    let mut engine = NucleoSearchEngine::with_config(Arc::new(|| {}), search_cfg);
    engine.set_catalog(&catalog);

    let mut outcome = engine.query(&catalog, Tab::Install, &ChipFilter::All, &ast, 50);
    while outcome.running {
        tokio::time::sleep(Duration::from_millis(2)).await;
        outcome = engine.tick(&catalog, Tab::Install, &ChipFilter::All, &ast, 20);
    }

    for diag in &ast.diagnostics {
        let _ = writeln!(
            io::stderr(),
            "warning: filter '{}' ignored — {}",
            diag.token,
            diag.message
        );
    }

    let mut out = io::stdout().lock();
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
        if let Err(err) = writeln!(
            out,
            "{}/{} {}{} — {}",
            pkg.key.repo, pkg.key.name, pkg.version, tag_str, pkg.desc
        ) && err.kind() == io::ErrorKind::BrokenPipe
        {
            return Ok(());
        }
    }
    let _ = writeln!(out, "({} matches)", outcome.indices.len());
    Ok(())
}

/// On-demand unprivileged AUR search (`paru`/`yay`, scrubbed env; zero eager preload).
pub async fn run_cli_aur_search(aur: &AurBackend, query: &str) -> color_eyre::Result<()> {
    let cancel = CancellationToken::new();
    let results = aur.search_aur(query, &cancel).await?;
    let mut out = io::stdout().lock();
    for pkg in &results {
        if let Err(err) = writeln!(out, "aur/{} {} — {}", pkg.key.name, pkg.version, pkg.desc)
            && err.kind() == io::ErrorKind::BrokenPipe
        {
            return Ok(());
        }
    }
    let _ = writeln!(out, "({} AUR matches)", results.len());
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
    backend: &dyn Backend,
    stamps: Vec<SourceStamp>,
    cache_file: Option<&Path>,
    distro_id: &str,
    opts: CliListOpts,
) -> color_eyre::Result<()> {
    let cancel = CancellationToken::new();
    let catalog = load_or_sync_catalog(backend, stamps, cache_file, distro_id, &cancel).await?;
    let mut out = io::stdout().lock();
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
        if let Err(err) = writeln!(out, "{}/{} {}", pkg.key.repo, pkg.key.name, pkg.version)
            && err.kind() == io::ErrorKind::BrokenPipe
        {
            return Ok(());
        }
        count += 1;
    }
    let _ = writeln!(out, "({count} packages)");
    Ok(())
}

/// Cache-only zero-copy shell completion output (`< 50 ms`, zero subprocess or network calls, `RT-21`).
pub fn run_cli_complete(
    stamps: &[SourceStamp],
    cache_file: Option<&Path>,
    scope: &str,
    prefix: &str,
) {
    let Some(path) = cache_file else {
        return;
    };
    let lower_prefix = prefix.to_ascii_lowercase();
    let only_installed = scope.eq_ignore_ascii_case("remove");
    let only_updates = scope.eq_ignore_ascii_case("update");

    let _ = with_validated_archive(path, stamps, |archived| {
        let mut emitted = 0usize;
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        let mut out = io::stdout().lock();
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
                if writeln!(out, "{name}").is_err() {
                    break;
                }
                emitted += 1;
                if emitted >= 200 {
                    break;
                }
            }
        }
    });
}

/// Prints detailed package metadata cleanly in headless `rig info <pkg>` mode across any backend.
pub async fn run_cli_info(
    backend: &dyn Backend,
    aur: Option<&AurBackend>,
    stamps: Vec<SourceStamp>,
    cache_file: Option<&Path>,
    distro_id: &str,
    package: &str,
) -> color_eyre::Result<()> {
    let cancel = CancellationToken::new();
    let catalog = load_or_sync_catalog(backend, stamps, cache_file, distro_id, &cancel).await?;
    let key = resolve_pkg_keys(&catalog, &[package.to_owned()], false, backend.id())
        .into_iter()
        .next()
        .expect("one resolved key");
    let detail = if key.backend == BackendId::Aur {
        let helper = aur.ok_or_else(|| color_eyre::eyre::eyre!("No AUR helper found in $PATH"))?;
        helper.inspect(&key, &cancel).await?
    } else {
        backend.inspect(&key, &cancel).await?
    };

    println!("Package     : {}/{}", key.repo, key.name);
    if let Some(a) = detail.architecture {
        println!("Architecture: {a}");
    }
    if let Some(m) = detail.maintainer {
        println!("Packager    : {m}");
    }
    if let Some(l) = detail.license {
        println!("License     : {l}");
    }
    if let Some(u) = detail.url {
        println!("URL         : {u}");
    }
    if let Some(d) = detail.build_date {
        println!("Build Date  : {d}");
    }
    if let Some(d) = detail.install_date {
        println!("Install Date: {d}");
    }
    if let Some(r) = detail.install_reason {
        println!("Reason      : {r}");
    }
    if let Some(v) = detail.validated_by {
        println!("Validated By: {v}");
    }
    println!(
        "Download    : {}",
        detail
            .download_size
            .map_or_else(|| "unknown".to_owned(), format_bytes_iec)
    );
    println!(
        "Installed   : {}",
        detail
            .installed_size
            .map_or_else(|| "unknown".to_owned(), format_bytes_iec)
    );
    let print_list = |label: &str, items: &[CompactString]| {
        if !items.is_empty() {
            let vals: Vec<&str> = items.iter().map(|s| s.as_str()).collect();
            println!("{label:<12}: {}", vals.join("  "));
        }
    };
    print_list("Groups", &detail.groups);
    print_list("Provides", &detail.provides);
    print_list("Depends", &detail.depends);
    if !detail.optional_deps.is_empty() {
        println!("Optional    :");
        for opt in &detail.optional_deps {
            println!("  {opt}");
        }
    }
    print_list("Required By", &detail.required_by);
    print_list("Conflicts", &detail.conflicts);
    print_list("Replaces", &detail.replaces);
    Ok(())
}

/// Options for headless CLI transaction execution.
#[derive(Debug, Clone, Copy)]
pub struct CliTxOpts {
    pub dry_run: bool,
    pub yes: bool,
    pub no_color: bool,
    pub aur_scoped: bool,
}

fn should_use_interactive_pty(escalator: EscalatorKind, askpass_mode: AskpassMode) -> bool {
    matches!(escalator, EscalatorKind::Doas)
        || (escalator == EscalatorKind::Sudo && askpass_mode == AskpassMode::Pty)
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
    let aur_scoped = opts.aur_scoped;
    let cancel = CancellationToken::new();
    if !opts.dry_run {
        match evaluate_lock(&arch.check_locks()) {
            LockDecision::Clear => {}
            LockDecision::Warn(msg) => eprintln!("warning: {msg}"),
            LockDecision::Block(lock_err) => {
                eprintln!("error: {lock_err}");
                return Ok(1);
            }
        }
    }

    let catalog =
        load_or_sync_catalog(arch, arch.source_stamps(), cache_file, distro_id, &cancel).await?;
    let req = req_builder(&catalog);
    let has_aur = req.install.iter().any(|k| k.backend == BackendId::Aur)
        || (aur_scoped && req.upgrade && aur.is_some());

    let remote_updates = if req.upgrade && !aur_scoped {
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

    let mut plan = if has_aur && !(aur_scoped && req.upgrade) {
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
    } else if aur_scoped && req.upgrade {
        let mut p = arch.plan_tx(&req, &cancel).await?;
        p.warnings.push(
            "Full native + AUR upgrade delegated to configured AUR helper (unprivileged, askpass env scrubbed)."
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
        && !(aur_scoped && req.upgrade)
    {
        println!("Nothing to apply.");
        return Ok(0);
    }

    print_plan_summary(&plan);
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
    if !confirm_cli_plan(&protected, opts.yes)? {
        return Ok(1);
    }

    let cmds: Vec<CommandSpec> = if aur_scoped && req.upgrade {
        let helper = aur.ok_or_else(|| color_eyre::eyre::eyre!("No AUR helper found in $PATH"))?;
        vec![helper.build_tx_command(
            &plan,
            &ExecOpts {
                interactive: true,
                no_color: opts.no_color,
            },
        )]
    } else if has_aur {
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
        // Keep package-manager flags non-interactive (--noconfirm) after plan confirmation;
        // PTY stdin forwarding for sudo/doas password prompts is tracked separately below.
        arch.build_tx_commands(
            &plan,
            &ExecOpts {
                interactive: false,
                no_color: opts.no_color,
            },
        )
    };

    let mut exit_code = 0;
    for cmd in cmds {
        let mut askpass_guard = None;
        let mut interactive_pty = !cmd.needs_root;
        if cmd.needs_root {
            let escalator = detect_escalator(cfg.general.privilege_escalator)
                .ok_or_else(|| color_eyre::eyre::eyre!("Neither sudo nor doas found in $PATH"))?;
            interactive_pty = should_use_interactive_pty(escalator, cfg.general.sudo_askpass_mode);
            if escalator == EscalatorKind::Sudo
                && cfg.general.sudo_askpass_mode == AskpassMode::Socket
                && !has_cached_credentials(EscalatorKind::Sudo)
            {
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
        exit_code = run_pty_streaming(handle, interactive_pty, None).await?;
        drop(askpass_guard);
        if exit_code != 0 {
            break;
        }
    }

    Ok(exit_code)
}

fn print_plan_summary(plan: &TxPlan) {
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
    if let Some(delta) = plan.installed_size_delta {
        let sign = if delta >= 0 { "+" } else { "-" };
        println!(
            "  Net size     : {sign}{}",
            format_bytes_iec(rig_core::ByteSize(delta.unsigned_abs()))
        );
    }
    for w in &plan.warnings {
        eprintln!("warning: {w}");
    }
}

fn confirm_cli_plan(protected: &[PkgKey], yes: bool) -> color_eyre::Result<bool> {
    if !protected.is_empty() {
        if !io::stdin().is_terminal() {
            eprintln!(
                "error: protected packages ({}) require interactive CONFIRM verification.",
                format_keys(protected)
            );
            return Ok(false);
        }
        eprint!(
            "Protected targets: {}. Type exact CONFIRM to proceed: ",
            format_keys(protected)
        );
        io::stderr().flush()?;
        let mut line = String::new();
        io::stdin().lock().read_line(&mut line)?;
        if line.trim() != "CONFIRM" {
            println!("Cancelled.");
            return Ok(false);
        }
        return Ok(true);
    }
    if !yes {
        if !io::stdin().is_terminal() {
            eprintln!("error: non-interactive execution requires --yes.");
            return Ok(false);
        }
        eprint!("Proceed? [y/N] ");
        io::stderr().flush()?;
        let mut line = String::new();
        io::stdin().lock().read_line(&mut line)?;
        let ans = line.trim().to_ascii_lowercase();
        if ans != "y" && ans != "yes" {
            println!("Cancelled.");
            return Ok(false);
        }
    }
    Ok(true)
}

fn spawn_stdin_forwarder(ctrl: PtyController, stop: Arc<AtomicBool>) -> Option<JoinHandle<()>> {
    if !io::stdin().is_terminal() {
        return None;
    }
    std::thread::Builder::new()
        .name("rig-stdin-fwd".to_owned())
        .spawn(move || {
            let mut buf = [0u8; 256];
            while !stop.load(Ordering::Acquire) && !ctrl.has_exited() {
                let stdin = io::stdin();
                let mut fds = [PollFd::new(&stdin, PollFlags::IN)];
                match poll(
                    &mut fds,
                    Some(&rustix::event::Timespec {
                        tv_sec: 0,
                        tv_nsec: 100_000_000,
                    }),
                ) {
                    Ok(n) if n > 0 && fds[0].revents().contains(PollFlags::IN) => {
                        match rustix::io::read(&stdin, &mut buf) {
                            Ok(0) => break,
                            Ok(read_n) => {
                                if ctrl.write_input(&buf[..read_n]).is_err() {
                                    break;
                                }
                            }
                            Err(rustix::io::Errno::INTR) => continue,
                            Err(_) => break,
                        }
                    }
                    Ok(_) | Err(rustix::io::Errno::INTR) => continue,
                    Err(_) => break,
                }
            }
        })
        .ok()
}

fn print_statusfd_milestone(state: &ProgressState, last_label: &mut String) {
    let mut parts = Vec::new();
    for phase in &state.phases {
        match &phase.status {
            PhaseStatus::Active(ProgressSignal::Determinate {
                done,
                total,
                speed_bps,
                eta_secs,
                ..
            }) if *total > 0 => {
                let pct = ((*done).min(*total) as f64 / *total as f64 * 100.0).round() as u32;
                let mut extra = String::new();
                if let Some(spd) = speed_bps {
                    extra.push_str(&format!(
                        " {}/s",
                        format_bytes_iec(rig_core::ByteSize(*spd))
                    ));
                }
                if let Some(eta) = eta_secs {
                    extra.push_str(&format!(" ETA {eta}s"));
                }
                parts.push(format!("{}: {pct}%{extra}", phase.kind.label()));
            }
            PhaseStatus::Active(ProgressSignal::Indeterminate { label }) => {
                parts.push(format!("{}: {label}", phase.kind.label()));
            }
            _ => {}
        }
    }
    if parts.is_empty() {
        return;
    }
    let summary = parts.join(" | ");
    if summary != *last_label {
        *last_label = summary.clone();
        let _ = writeln!(io::stderr(), "[status] {summary}");
    }
}

async fn run_pty_streaming(
    handle: PtyHandle,
    interactive: bool,
    mut statusfd_rx: Option<watch::Receiver<ProgressState>>,
) -> color_eyre::Result<i32> {
    let ctrl = handle.controller();
    let mut snap_rx = handle.subscribe_snapshots();
    let stdin_stop = Arc::new(AtomicBool::new(false));
    let stdin_handle = if interactive {
        spawn_stdin_forwarder(ctrl.clone(), Arc::clone(&stdin_stop))
    } else {
        None
    };
    let mut wait_task = tokio::task::spawn_blocking(move || handle.wait());
    let mut emitter = StreamLineEmitter::default();
    let mut last_status_label = String::new();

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
            s_changed = async {
                if let Some(rx) = statusfd_rx.as_mut() {
                    rx.changed().await
                } else {
                    std::future::pending().await
                }
            }, if statusfd_rx.is_some() => {
                if s_changed.is_ok() && let Some(rx) = statusfd_rx.as_ref() {
                    let st = rx.borrow().clone();
                    print_statusfd_milestone(&st, &mut last_status_label);
                } else {
                    statusfd_rx = None;
                }
            }
        }
    };

    stdin_stop.store(true, Ordering::Release);
    if let Some(h) = stdin_handle {
        let _ = h.join();
    }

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
        // suppress unchanged top headers and same-index percentage redraws, but emit newly
        // appended non-progress lines live instead of holding them until `finish()`.
        let common_prefix = self
            .last_snapshot
            .iter()
            .zip(lines.iter())
            .take_while(|(a, b)| a == b)
            .count();
        if common_prefix >= 2 {
            for (idx, line) in lines.iter().enumerate().skip(common_prefix) {
                let prev = self.last_snapshot.get(idx);
                let is_progress_redraw =
                    prev.is_some() && (line.contains('%') || prev.is_some_and(|p| p.contains('%')));
                if !is_progress_redraw
                    && prev != Some(line)
                    && !self
                        .emitted_history
                        .iter()
                        .rev()
                        .take(64)
                        .any(|e| e == line)
                {
                    out.push(line.clone());
                }
            }
            self.record_emitted(&out);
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

    let mut buf = zeroize::Zeroizing::new(String::new());
    io::BufReader::new(&tty).read_line(&mut buf)?;
    while buf.ends_with(['\n', '\r']) {
        buf.pop();
    }
    Ok(SecretString::from(buf.to_string()))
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
    if !opts.dry_run {
        match evaluate_lock(&backend.check_locks()) {
            LockDecision::Clear => {}
            LockDecision::Warn(msg) => eprintln!("warning: {msg}"),
            LockDecision::Block(lock_err) => {
                eprintln!("error: {lock_err}");
                return Ok(1);
            }
        }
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

    print_plan_summary(&plan);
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
            Err(err) => {
                eprintln!(
                    "warning: could not query installed package versions ({err}); checking protected names only (running-kernel version match unavailable)"
                );
                plan.to_remove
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
                    .collect()
            }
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

    if !confirm_cli_plan(&protected, opts.yes)? {
        return Ok(1);
    }

    let escalator = detect_escalator(cfg.general.privilege_escalator)
        .ok_or_else(|| color_eyre::eyre::eyre!("Neither sudo nor doas found in $PATH"))?;
    let pty_stdin_interactive =
        should_use_interactive_pty(escalator, cfg.general.sudo_askpass_mode);
    // Keep package-manager flags non-interactive (-y / --assumeyes) after plan confirmation / --yes;
    // `pty_stdin_interactive` only forwards stdin for sudo/doas password prompts.
    let exec_opts = ExecOpts {
        interactive: false,
        no_color: opts.no_color,
    };

    let cmds = if let Some(apt) = apt_for_fifo {
        let mut sessions = Vec::new();
        let mut out = Vec::new();
        if !plan.to_remove.is_empty() {
            let rm_plan = TxPlan {
                to_remove: plan.to_remove.clone(),
                ..TxPlan::default()
            };
            let sess = spawn_apt_statusfd_session()?;
            let spec = apt.build_status_fd_fifo_command(&rm_plan, &exec_opts, &sess.fifo_path);
            sessions.push(Some(sess));
            out.push(spec);
        }
        if !plan.to_install.is_empty() || !plan.to_upgrade.is_empty() {
            let add_plan = TxPlan {
                to_install: plan.to_install.clone(),
                to_upgrade: plan.to_upgrade.clone(),
                ..TxPlan::default()
            };
            let sess = spawn_apt_statusfd_session()?;
            let spec = apt.build_status_fd_fifo_command(&add_plan, &exec_opts, &sess.fifo_path);
            sessions.push(Some(sess));
            out.push(spec);
        }
        if out.is_empty() {
            let sess = spawn_apt_statusfd_session()?;
            let spec = apt.build_status_fd_fifo_command(&plan, &exec_opts, &sess.fifo_path);
            sessions.push(Some(sess));
            out.push(spec);
        }
        out.into_iter().zip(sessions).collect::<Vec<_>>()
    } else {
        backend
            .build_tx_commands(&plan, &exec_opts)
            .into_iter()
            .map(|c| (c, None))
            .collect()
    };

    let mut exit_code = 0;
    for (cmd, sess) in cmds {
        let mut askpass_guard = None;
        if cmd.needs_root
            && escalator == EscalatorKind::Sudo
            && cfg.general.sudo_askpass_mode == AskpassMode::Socket
            && !has_cached_credentials(EscalatorKind::Sudo)
        {
            let secret = read_password_from_tty("[rig] sudo password: ")?;
            let exe = std::env::current_exe()?;
            askpass_guard = Some(AskpassSocketGuard::start(&exe, secret)?);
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

        let status_rx = sess.as_ref().map(|s| s.rx.clone());
        let handle = PtyHandle::spawn(pty_spec)?;
        exit_code = run_pty_streaming(handle, pty_stdin_interactive, status_rx).await?;
        drop(askpass_guard);
        if let Some(s) = sess {
            s.finish();
        }
        if exit_code != 0 {
            break;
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
        assert!(!out2.iter().any(|l| l.contains("45%")));
        let all: Vec<String> = out1.into_iter().chain(out2).chain(out3).collect();
        let hdr_count = all
            .iter()
            .filter(|l| l.as_str() == "Repositories loaded.")
            .count();
        assert_eq!(hdr_count, 1, "header duplicated in {all:?}");
        assert!(all.iter().any(|l| l == "Complete!"));
    }

    #[test]
    fn stream_emitter_emits_new_lines_below_common_prefix() {
        let mut emitter = StreamLineEmitter::default();
        let frame1 = vec![
            "Header A".to_owned(),
            "Header B".to_owned(),
            "[1/1] pkg 10%".to_owned(),
        ];
        let frame2 = vec![
            "Header A".to_owned(),
            "Header B".to_owned(),
            "[1/1] pkg 80%".to_owned(),
            "error: checksum mismatch".to_owned(),
        ];
        let _ = emitter.observe_live(&frame1);
        let out2 = emitter.observe_live(&frame2);
        assert_eq!(out2, vec!["error: checksum mismatch".to_owned()]);
    }

    #[test]
    fn format_lock_error_surfaces_unknown_as_warn_not_block() {
        let lock = LockStatus::Unknown {
            path: "/var/lib/dpkg/lock-frontend".into(),
            reason: "Permission denied".into(),
        };
        assert!(matches!(evaluate_lock(&lock), LockDecision::Warn(_)));
        let msg = format_lock_error(&lock).expect("unknown lock should warn");
        assert!(msg.contains("Permission denied"));
        assert!(msg.contains("/var/lib/dpkg/lock-frontend"));
        let locked = LockStatus::Locked {
            path: "/var/lib/pacman/db.lck".into(),
            holder_pid: Some(42),
            holder_cmd: Some("pacman".into()),
            possibly_stale: false,
        };
        assert!(matches!(evaluate_lock(&locked), LockDecision::Block(_)));
    }

    #[test]
    fn resolve_pkg_keys_respects_default_backend() {
        let cat = Catalog::default();
        let apt_keys = resolve_pkg_keys(&cat, &["figlet".to_owned()], false, BackendId::Apt);
        assert_eq!(apt_keys[0].backend, BackendId::Apt);
        assert_eq!(apt_keys[0].repo, "apt");
        let dnf_keys = resolve_pkg_keys(&cat, &["fedora/figlet".to_owned()], false, BackendId::Dnf);
        assert_eq!(dnf_keys[0].backend, BackendId::Dnf);
        assert_eq!(dnf_keys[0].repo, "fedora");
    }

    #[test]
    fn wrap_command_forwards_extra_env_via_env_wrapper() {
        let cmd = CommandSpec {
            program: "apt-get".to_owned(),
            args: vec!["install".to_owned(), "-y".to_owned(), "figlet".to_owned()],
            env: vec![
                ("DEBIAN_FRONTEND".to_owned(), "noninteractive".to_owned()),
                ("CUSTOM_FLAG".to_owned(), "1".to_owned()),
            ],
            needs_root: true,
        };
        let mut cfg = Config::default();
        cfg.general.privilege_escalator = rig_core::EscalatorMode::Sudo;
        if let Ok((spec, escalator)) =
            wrap_command_with_privilege(&cmd, &cfg, None, 1000, false, (100, 30))
        {
            if escalator != EscalatorKind::DirectRoot {
                assert!(
                    spec.args.iter().any(|a| a == "CUSTOM_FLAG=1"),
                    "missing CUSTOM_FLAG=1 in {:?}",
                    spec.args
                );
            } else {
                assert!(spec.env.iter().any(|(k, v)| k == "CUSTOM_FLAG" && v == "1"));
            }
        }
    }
}
