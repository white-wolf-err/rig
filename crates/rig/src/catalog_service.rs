use std::collections::{BTreeSet, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufWriter, IsTerminal, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::cli_style::{
    BOLD_CYAN, CYAN, DIM, RESET, fmt_count, fmt_kv, fmt_pkg_id, fmt_search_row, fmt_warning_line,
    paint, stderr_styled, stdout_styled,
};
use compact_str::CompactString;
use rig_backends::{
    AUR_CATALOG_CACHE_FILE, ApkBackend, AptBackend, AptStatusFdExtractor, ArchBackend, AurBackend,
    Backend, BackendError, BackendRegistry, CacheReadOutcome, CachedCatalog, CommandSpec,
    DnfBackend, ExecOpts, FLATPAK_CATALOG_CACHE_FILE, FlatpakBackend, ProgressExtractor,
    QueryContext, SnapBackend, SourceStamp, ZypperBackend, load_aur_catalog_cached_with_ttl,
    load_catalog_validated, read_os_release, with_validated_archive,
    with_validated_archive_allow_stale, write_catalog_atomic,
};
use rig_core::{
    AskpassMode, AurHelperMode, BackendId, Catalog, Config, LockStatus, Package, PhaseStatus,
    PkgKey, PkgScope, ProgressSignal, ProgressState, SearchConfig, Tab, TermSnapshot, TxPlan,
    TxRequest, format_bytes_iec, parse_query,
};
use rig_exec::{
    AskpassSocketGuard, EscalatorKind, PtyCommandSpec, PtyController, PtyHandle, detect_escalator,
    has_cached_credentials, try_build_elevated_pty_spec,
};
use rig_tui::{ChipFilter, NucleoSearchEngine, SearchEngine};
use rustix::event::{PollFd, PollFlags, poll};
use rustix::fs::{FileType, Mode, mknodat};
use rustix::termios::{LocalModes, OptionalActions, tcgetattr, tcsetattr};
use secrecy::SecretString;
use tempfile::{Builder, TempDir};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

mod complete;
mod statusfd;
#[cfg(test)]
mod tests;
mod tx;

pub use complete::run_cli_complete;
#[cfg(test)]
use complete::{parse_complete_args, write_cli_complete};
pub use statusfd::{StatusFdSession, spawn_apt_statusfd_session};
#[cfg(test)]
use statusfd::{create_status_fd_fifo, process_statusfd_chunk};
use statusfd::{enable_apt_fancy_progress, print_statusfd_milestone, print_statusfd_warnings_only};
#[cfg(test)]
use tx::build_mixed_pty_script;
use tx::extract_non_empty_lines;
#[cfg(test)]
use tx::pacman_retrieval_hint;
#[cfg(test)]
use tx::{ActivePromptFlusher, StreamLineEmitter, format_plan_summary_text, is_confirm_yes};
pub use tx::{CliTxOpts, CliTxOutcome, run_cli_non_arch_tx, run_cli_tx};
pub(crate) use tx::{
    confirm_cli_plan, format_plan_marker_label, print_plan_summary, print_recovery_hint,
    read_password_from_tty, spawn_and_stream_pty, spawn_and_stream_pty_with_tail,
};

/// Checks whether this host is Arch or an Arch derivative (e.g. CachyOS, EndeavourOS, Manjaro).
#[must_use]
pub fn is_arch_host(os_release_path: &Path) -> bool {
    let os = read_os_release(os_release_path);
    os.matches_family("arch") || Path::new("/usr/bin/pacman").is_file()
}

/// Discovered host backends filtered by optional `--backend` / `--source` scoping (`RT-20`).
#[derive(Clone)]
pub struct HostBackends {
    pub arch: Option<Arc<ArchBackend>>,
    pub aur: Option<Arc<AurBackend>>,
    pub apt: Option<Arc<AptBackend>>,
    pub dnf: Option<Arc<DnfBackend>>,
    pub zypper: Option<Arc<ZypperBackend>>,
    pub apk: Option<Arc<ApkBackend>>,
    pub flatpak: Option<Arc<FlatpakBackend>>,
    pub snap: Option<Arc<SnapBackend>>,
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
                    zypper: None,
                    apk: None,
                    flatpak: None,
                    snap: None,
                    aur_scoped: false,
                },
                "aur" => Self {
                    arch: Some(Arc::new(ArchBackend::default())),
                    aur: AurBackend::probe_system(aur_mode).map(Arc::new),
                    apt: None,
                    dnf: None,
                    zypper: None,
                    apk: None,
                    flatpak: None,
                    snap: None,
                    aur_scoped: true,
                },
                "apt" => Self {
                    arch: None,
                    aur: None,
                    apt: AptBackend::probe_system().map(Arc::new),
                    dnf: None,
                    zypper: None,
                    apk: None,
                    flatpak: None,
                    snap: None,
                    aur_scoped: false,
                },
                "dnf" | "dnf5" | "dnf4" => Self {
                    arch: None,
                    aur: None,
                    apt: None,
                    dnf: DnfBackend::probe_system().map(Arc::new),
                    zypper: None,
                    apk: None,
                    flatpak: None,
                    snap: None,
                    aur_scoped: false,
                },
                "zypper" => Self {
                    arch: None,
                    aur: None,
                    apt: None,
                    dnf: None,
                    zypper: ZypperBackend::probe_system().map(Arc::new),
                    apk: None,
                    flatpak: None,
                    snap: None,
                    aur_scoped: false,
                },
                "apk" => Self {
                    arch: None,
                    aur: None,
                    apt: None,
                    dnf: None,
                    zypper: None,
                    apk: ApkBackend::probe_system().map(Arc::new),
                    flatpak: None,
                    snap: None,
                    aur_scoped: false,
                },
                "flatpak" => Self {
                    arch: None,
                    aur: None,
                    apt: None,
                    dnf: None,
                    zypper: None,
                    apk: None,
                    flatpak: FlatpakBackend::probe_system().map(Arc::new),
                    snap: None,
                    aur_scoped: false,
                },
                "snap" | "snapd" => Self {
                    arch: None,
                    aur: None,
                    apt: None,
                    dnf: None,
                    zypper: None,
                    apk: None,
                    flatpak: None,
                    snap: SnapBackend::probe_system().map(Arc::new),
                    aur_scoped: false,
                },
                _ => Self {
                    arch: None,
                    aur: None,
                    apt: None,
                    dnf: None,
                    zypper: None,
                    apk: None,
                    flatpak: None,
                    snap: None,
                    aur_scoped: false,
                },
            };
        }

        let os = read_os_release(os_release_path);
        let is_arch = is_arch_host(os_release_path);
        let is_debian = !is_arch && os.matches_family("debian");
        let is_fedora =
            !is_arch && !is_debian && (os.matches_family("fedora") || os.matches_family("rhel"));
        let is_suse = !is_arch
            && !is_debian
            && !is_fedora
            && (os.matches_family("opensuse") || os.matches_family("suse"));
        let is_alpine =
            !is_arch && !is_debian && !is_fedora && !is_suse && os.matches_family("alpine");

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
        let zypper = if is_suse || (!is_arch && apt.is_none() && dnf.is_none()) {
            ZypperBackend::probe_system().map(Arc::new)
        } else {
            None
        };
        let apk = if is_alpine || (!is_arch && apt.is_none() && dnf.is_none() && zypper.is_none()) {
            ApkBackend::probe_system().map(Arc::new)
        } else {
            None
        };
        let flatpak = FlatpakBackend::probe_system().map(Arc::new);
        let snap = SnapBackend::probe_system().map(Arc::new);

        Self {
            arch,
            aur,
            apt,
            dnf,
            zypper,
            apk,
            flatpak,
            snap,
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
        if let Some(z) = &self.zypper {
            reg.register(z.clone() as Arc<dyn Backend>);
        }
        if let Some(a) = &self.apk {
            reg.register(a.clone() as Arc<dyn Backend>);
        }
        if let Some(f) = &self.flatpak {
            reg.register(f.clone() as Arc<dyn Backend>);
        }
        if let Some(s) = &self.snap {
            reg.register(s.clone() as Arc<dyn Backend>);
        }
        reg
    }

    /// Returns the primary system backend (`arch` -> `apt` -> `dnf` -> `zypper` -> `apk` -> `flatpak` -> `snap`).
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
        if let Some(z) = &self.zypper {
            return Some(z.clone() as Arc<dyn Backend>);
        }
        if let Some(a) = &self.apk {
            return Some(a.clone() as Arc<dyn Backend>);
        }
        if let Some(f) = &self.flatpak {
            return Some(f.clone() as Arc<dyn Backend>);
        }
        if let Some(s) = &self.snap {
            return Some(s.clone() as Arc<dyn Backend>);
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
        if let Some(z) = &self.zypper {
            return z.source_stamps();
        }
        if let Some(a) = &self.apk {
            return a.source_stamps();
        }
        if let Some(f) = &self.flatpak {
            return f.source_stamps();
        }
        Vec::new()
    }

    #[must_use]
    pub fn primary_backend_id(&self) -> Option<BackendId> {
        self.primary_backend().map(|b| b.id())
    }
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

/// Caches installed non-primary source packages (Flatpak, Snap) so cache-only `rig __complete remove`
/// includes them with zero subprocess or network calls.
pub const INSTALLED_EXTRAS_CACHE_FILE: &str = "installed-extras.rkyv";

pub fn write_installed_extras_cache(cache_file: Option<&Path>, packages: Vec<Package>) {
    let Some(dir) = cache_file.and_then(|p| p.parent()) else {
        return;
    };
    let mut catalog = Catalog {
        distro_id: CompactString::const_new("extras"),
        packages,
        repo_counts: Vec::new(),
    };
    catalog.recompute_repo_counts();
    let cached = CachedCatalog {
        stamps: Vec::new(),
        catalog,
    };
    let path = dir.join(INSTALLED_EXTRAS_CACHE_FILE);
    if let Err(err) = write_catalog_atomic(&path, &cached) {
        tracing::warn!(error = %err, path = %path.display(), "failed writing installed-extras cache");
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

/// Resolves remote Arch update package names against canonical catalog `PkgKey`s so
/// `UpdatesRefreshed` and `TxPlan.to_upgrade` match `core`/`extra`/etc. instead of bogus `"sync"`.
#[must_use]
pub fn resolve_canonical_update_keys<S: AsRef<str>>(
    catalog: &Catalog,
    names: impl IntoIterator<Item = S>,
) -> Vec<PkgKey> {
    let mut keys = Vec::new();
    let mut seen: BTreeSet<PkgKey> = BTreeSet::new();
    for raw in names {
        let name = raw.as_ref();
        let mut matched = false;
        for pkg in &catalog.packages {
            if pkg.key.backend == BackendId::Arch && pkg.installed && pkg.key.name == name {
                if seen.insert(pkg.key.clone()) {
                    keys.push(pkg.key.clone());
                }
                matched = true;
            }
        }
        if !matched {
            if let Some(pkg) = catalog
                .packages
                .iter()
                .find(|p| p.key.backend == BackendId::Arch && p.key.name == name)
            {
                if seen.insert(pkg.key.clone()) {
                    keys.push(pkg.key.clone());
                }
            } else {
                let fallback = PkgKey::new(BackendId::Arch, "sync", PkgScope::System, name);
                if seen.insert(fallback.clone()) {
                    keys.push(fallback);
                }
            }
        }
    }
    keys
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
    let mut extra_env: Vec<String> = Vec::new();
    for (k, v) in &cmd.env {
        if matches!(
            k.as_str(),
            "DEBIAN_FRONTEND"
                | "LC_ALL"
                | "LANG"
                | "COLUMNS"
                | "LINES"
                | "RIG_SUDO_PASS"
                | "SUDO_ASKPASS"
                | "SSH_ASKPASS"
                | "GIT_ASKPASS"
                | "SSH_ASKPASS_REQUIRE"
                | "SUDO_PROMPT"
                | "ASKPASS"
        ) {
            continue;
        }
        if k.is_empty() || k.starts_with('-') || k.contains('=') {
            return Err(format!("Refusing invalid environment variable name: {k:?}"));
        }
        extra_env.push(format!("{k}={v}"));
    }

    let (eff_prog, eff_args) = if escalator != EscalatorKind::DirectRoot && !extra_env.is_empty() {
        if cmd.program.is_empty() || cmd.program.contains('=') {
            return Err(format!(
                "Refusing invalid command program name: {:?}",
                cmd.program
            ));
        }
        let mut args = extra_env;
        args.push(cmd.program.clone());
        args.extend(cmd.args.iter().cloned());
        ("env".to_owned(), args)
    } else {
        (cmd.program.clone(), cmd.args.clone())
    };

    let mut spec = try_build_elevated_pty_spec(
        escalator,
        askpass_guard.map(|g| (g, AskpassMode::Socket)),
        &eff_prog,
        &eff_args,
        debian_noninteractive,
    )
    .map_err(|e| e.to_string())?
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

    let styled_err = stderr_styled();
    for diag in &ast.diagnostics {
        let _ = writeln!(
            io::stderr(),
            "{}",
            fmt_warning_line(
                &format!("filter '{}' ignored — {}", diag.token, diag.message),
                styled_err
            )
        );
    }

    let styled = stdout_styled();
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
        let pkg_id = format!("{}/{}", pkg.key.repo, pkg.key.name);
        if let Err(err) = writeln!(
            out,
            "{}",
            fmt_search_row("", &pkg_id, &pkg.version, &tags, &pkg.desc, styled)
        ) && err.kind() == io::ErrorKind::BrokenPipe
        {
            return Ok(());
        }
    }
    let _ = writeln!(
        out,
        "{}",
        fmt_count(outcome.indices.len(), "matches", styled)
    );
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CachedAurHit {
    pub name: String,
    pub version: String,
    pub desc: String,
    pub installed: bool,
}

/// Zero-copy lookup in `aur-catalog.rkyv` (zero network/subprocess; ~60-90 ms).
pub(crate) fn lookup_aur_cached(cache_file: Option<&Path>, pkg_name: &str) -> Option<CachedAurHit> {
    let cache_path = cache_file?.parent()?.join(AUR_CATALOG_CACHE_FILE);
    if !cache_path.is_file() {
        return None;
    }
    with_validated_archive_allow_stale(&cache_path, |archived| {
        for pkg in archived.catalog.packages.iter() {
            if pkg.key.name.as_str() == pkg_name {
                return Some(CachedAurHit {
                    name: pkg.key.name.as_str().to_owned(),
                    version: pkg.version.as_str().to_owned(),
                    desc: pkg.desc.as_str().to_owned(),
                    installed: pkg.installed,
                });
            }
        }
        None
    })
    .flatten()
}

/// Loads the cached AUR catalog (TTL from `cache_ttl_hours`, ETag/304 conditional
/// refresh, offline stale fallback) so non-TUI search avoids live `paru -Ssa` freezes.
pub(crate) async fn load_aur_catalog_cli(
    cache_file: Option<&Path>,
    cancel: &CancellationToken,
) -> Result<(Vec<Package>, bool, Option<String>), String> {
    load_aur_catalog_cli_with_opts(
        cache_file,
        false,
        rig_backends::AUR_CACHE_FRESH_SECS,
        cancel,
    )
    .await
}

pub(crate) async fn load_aur_catalog_cli_with_opts(
    cache_file: Option<&Path>,
    force_refresh: bool,
    max_age_secs: i64,
    cancel: &CancellationToken,
) -> Result<(Vec<Package>, bool, Option<String>), String> {
    let cache_dir = cache_file
        .and_then(Path::parent)
        .ok_or_else(|| "no cache directory available".to_owned())?;
    let res =
        load_aur_catalog_cached_with_ttl(cache_dir, force_refresh, max_age_secs, cancel, |_| {})
            .await?;
    Ok((res.packages, res.from_stale_cache, res.offline_reason))
}

/// AUR search backed by the `aur-catalog.rkyv` cache (or live helper when `fetch_policy == Live`
/// or no cache can be loaded).
pub async fn run_cli_aur_search(
    aur: &AurBackend,
    cache_file: Option<&Path>,
    search_cfg: SearchConfig,
    fetch_policy: rig_core::FetchPolicy,
    cache_ttl_hours: u32,
    query: &str,
) -> color_eyre::Result<()> {
    let cancel = CancellationToken::new();
    let results = if fetch_policy == rig_core::FetchPolicy::Live {
        aur.search_aur(query, &cancel).await?
    } else {
        let ttl_secs = i64::from(cache_ttl_hours.clamp(1, 720)) * 3_600;
        match load_aur_catalog_cli_with_opts(cache_file, false, ttl_secs, &cancel).await {
            Ok((pkgs, from_stale, offline_reason)) => {
                if from_stale && let Some(reason) = offline_reason {
                    let _ = writeln!(
                        io::stderr(),
                        "{}",
                        crate::cli_style::fmt_note_line(
                            &format!("using cached AUR index ({reason})"),
                            stderr_styled()
                        )
                    );
                }
                let cat = Catalog {
                    distro_id: CompactString::from("aur"),
                    packages: pkgs,
                    repo_counts: Vec::new(),
                };
                let ast = parse_query(query);
                let mut engine = NucleoSearchEngine::with_config(Arc::new(|| {}), search_cfg);
                engine.set_catalog(&cat);
                let mut outcome = engine.query(&cat, Tab::Install, &ChipFilter::All, &ast, 50);
                while outcome.running {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                    outcome = engine.tick(&cat, Tab::Install, &ChipFilter::All, &ast, 20);
                }
                outcome
                    .indices
                    .into_iter()
                    .map(|i| cat.packages[i].clone())
                    .collect()
            }
            Err(_) => aur.search_aur(query, &cancel).await?,
        }
    };
    let styled = stdout_styled();
    let mut out = io::stdout().lock();
    for pkg in &results {
        let pkg_id = format!("aur/{}", pkg.key.name);
        if let Err(err) = writeln!(
            out,
            "{}",
            fmt_search_row("", &pkg_id, &pkg.version, &[], &pkg.desc, styled)
        ) && err.kind() == io::ErrorKind::BrokenPipe
        {
            return Ok(());
        }
    }
    let _ = writeln!(out, "{}", fmt_count(results.len(), "AUR matches", styled));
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
        let pkg_id = format!("{}/{}", pkg.key.repo, pkg.key.name);
        if let Err(err) = writeln!(
            out,
            "{}",
            crate::cli_style::fmt_list_row(&pkg_id, &pkg.version, None, stdout_styled())
        ) && err.kind() == io::ErrorKind::BrokenPipe
        {
            return Ok(());
        }
        count += 1;
    }
    let _ = writeln!(out, "{}", fmt_count(count, "packages", stdout_styled()));
    Ok(())
}

pub(crate) fn print_pkg_detail(key: &PkgKey, detail: rig_core::PkgDetail) {
    let styled = stdout_styled();
    let label = if key.repo.is_empty() {
        format!("{}:{}", key.backend, key.name)
    } else {
        format!("{}/{}", key.repo, key.name)
    };
    println!(
        "{}",
        fmt_kv("", "Package", 12, &fmt_pkg_id(&label, styled), styled)
    );
    if let Some(a) = detail.architecture {
        println!(
            "{}",
            fmt_kv("", "Architecture", 12, &paint(&a, CYAN, styled), styled)
        );
    }
    if let Some(m) = detail.maintainer {
        println!("{}", fmt_kv("", "Packager", 12, &m, styled));
    }
    if let Some(l) = detail.license {
        println!("{}", fmt_kv("", "License", 12, &l, styled));
    }
    if let Some(u) = detail.url {
        println!(
            "{}",
            fmt_kv("", "URL", 12, &paint(&u, CYAN, styled), styled)
        );
    }
    if let Some(d) = detail.build_date {
        println!(
            "{}",
            fmt_kv("", "Build Date", 12, &paint(&d, DIM, styled), styled)
        );
    }
    if let Some(d) = detail.install_date {
        println!(
            "{}",
            fmt_kv("", "Install Date", 12, &paint(&d, DIM, styled), styled)
        );
    }
    if let Some(r) = detail.install_reason {
        println!("{}", fmt_kv("", "Reason", 12, &r, styled));
    }
    if let Some(v) = detail.validated_by {
        println!("{}", fmt_kv("", "Validated By", 12, &v, styled));
    }
    let dl = detail
        .download_size
        .map_or_else(|| "unknown".to_owned(), format_bytes_iec);
    let inst = detail
        .installed_size
        .map_or_else(|| "unknown".to_owned(), format_bytes_iec);
    println!(
        "{}",
        fmt_kv("", "Download", 12, &paint(&dl, CYAN, styled), styled)
    );
    println!(
        "{}",
        fmt_kv("", "Installed", 12, &paint(&inst, CYAN, styled), styled)
    );
    let print_list = |label: &str, items: &[CompactString]| {
        if !items.is_empty() {
            let vals: Vec<&str> = items.iter().map(|s| s.as_str()).collect();
            println!("{}", fmt_kv("", label, 12, &vals.join("  "), styled));
        }
    };
    print_list("Groups", &detail.groups);
    print_list("Provides", &detail.provides);
    print_list("Depends", &detail.depends);
    if !detail.optional_deps.is_empty() {
        println!("{}", fmt_kv("", "Optional", 12, "", styled));
        for opt in &detail.optional_deps {
            if let Some((pkg, desc)) = opt.split_once(':') {
                println!(
                    "  {}{}",
                    paint(pkg, BOLD_CYAN, styled),
                    if styled {
                        format!("{DIM}:{RESET}{desc}")
                    } else {
                        format!(":{desc}")
                    }
                );
            } else {
                println!("  {opt}");
            }
        }
    }
    print_list("Required By", &detail.required_by);
    print_list("Conflicts", &detail.conflicts);
    print_list("Replaces", &detail.replaces);
}

/// Shared prefix/ID auto-routing across `rig info`, `rig remove`, and `rig files`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TargetRoute<'a> {
    Aur(&'a str),
    Flatpak(&'a str),
    Snap(&'a str),
    ReverseDnsFlatpak(&'a str),
    EmptyPrefix(&'static str),
    Default(&'a str),
}

/// Returns a clear, actionable message for a bare source prefix (`aur/`, `flatpak/`, `snap/`).
#[must_use]
pub(crate) fn empty_prefix_error(prefix: &str, subcmd: &str) -> String {
    match prefix {
        "aur" => format!("missing package name after 'aur/' (example: rig {subcmd} aur/paru)"),
        "flatpak" => format!(
            "missing Flatpak app ID after 'flatpak/' (example: rig {subcmd} flatpak/com.github.tchx84.Flatseal)"
        ),
        "snap" => {
            format!("missing Snap package name after 'snap/' (example: rig {subcmd} snap/vlc)")
        }
        other => format!("missing package name after '{other}/'"),
    }
}

/// Returns `true` when backend stderr/error text indicates the package does not exist
/// across `pacman`, `apt-cache`, `dnf`, `zypper`, and `apk`.
#[must_use]
pub(crate) fn is_pkg_not_found_msg(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("not found")
        || lower.contains("no packages found")
        || lower.contains("no match for argument")
        || lower.contains("no matching items")
}

/// Validates routed/mixed `rig remove` targets before touching native catalogs or running
/// any transaction. Returns `Ok(needs_native_catalog)`.
pub(crate) fn validate_remove_all_targets(
    packages: &[String],
    has_flatpak: bool,
    has_snap: bool,
) -> Result<bool, String> {
    let mut missing_flatpak = Vec::new();
    let mut missing_snap = Vec::new();
    let mut needs_native_catalog = false;
    for raw in packages {
        match classify_target_route(raw, has_flatpak) {
            TargetRoute::EmptyPrefix(prefix) => {
                return Err(empty_prefix_error(prefix, "remove"));
            }
            TargetRoute::Snap(name) => {
                if !has_snap {
                    missing_snap.push(name);
                }
            }
            TargetRoute::Flatpak(app_id) => {
                if !has_flatpak {
                    missing_flatpak.push(app_id);
                }
            }
            TargetRoute::Aur(_) | TargetRoute::ReverseDnsFlatpak(_) | TargetRoute::Default(_) => {
                needs_native_catalog = true;
            }
        }
    }
    if !missing_flatpak.is_empty() {
        return Err(format!(
            "Flatpak is not installed on this system; cannot remove: {}. Run 'rig setup' to install Flatpak, or omit the 'flatpak/' prefix for native packages.",
            missing_flatpak.join(", ")
        ));
    }
    if !missing_snap.is_empty() {
        return Err(format!(
            "Snap is not installed on this system; cannot remove: {}. Install snapd first, or omit the 'snap/' prefix for native packages.",
            missing_snap.join(", ")
        ));
    }
    Ok(needs_native_catalog)
}

/// Formats an honest "not found" error listing only the package sources actually queried.
#[must_use]
pub(crate) fn format_not_found_error(
    package: &str,
    searched: &[&str],
    suggest_flatpak_setup: bool,
) -> String {
    let sources = match searched {
        [] => "any available package source".to_owned(),
        [only] => (*only).to_owned(),
        [first, second] => format!("{first} or {second}"),
        [head @ .., last] => format!("{}, or {last}", head.join(", ")),
    };
    if suggest_flatpak_setup {
        format!(
            "Package '{package}' was not found in {sources}. It looks like a Flatpak app ID, but Flatpak is not installed — run 'rig setup' to install it."
        )
    } else {
        format!("Package '{package}' was not found in {sources}.")
    }
}

/// Returns `true` when `raw` matches a Flatpak reverse-DNS App ID (`a.b.c`), rejecting
/// versioned names (`gcc-14.2.1`, `foo.1.2`), sonames (`libstdc++.so.6`), paths, and whitespace.
#[must_use]
pub(crate) fn looks_like_flatpak_app_id(raw: &str) -> bool {
    if raw.is_empty()
        || raw.contains('/')
        || raw.contains(".so.")
        || raw.chars().any(char::is_whitespace)
    {
        return false;
    }
    let parts: Vec<&str> = raw.split('.').collect();
    if parts.len() < 3 {
        return false;
    }
    if !parts.iter().all(|p| {
        !p.is_empty()
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    }) {
        return false;
    }
    let first_ok = parts[0]
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphabetic);
    let last_ok = parts[parts.len() - 1]
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphabetic);
    first_ok && last_ok
}

/// Routes explicit `aur/`, `flatpak/`, `snap/` prefixes and bare reverse-DNS Flatpak IDs
/// consistently across CLI subcommands.
#[must_use]
pub(crate) fn classify_target_route(raw: &str, has_flatpak: bool) -> TargetRoute<'_> {
    if let Some(rest) = raw.strip_prefix("aur/") {
        return if rest.is_empty() {
            TargetRoute::EmptyPrefix("aur")
        } else {
            TargetRoute::Aur(rest)
        };
    }
    if let Some(rest) = raw.strip_prefix("flatpak/") {
        return if rest.is_empty() {
            TargetRoute::EmptyPrefix("flatpak")
        } else {
            TargetRoute::Flatpak(rest)
        };
    }
    if let Some(rest) = raw.strip_prefix("snap/") {
        return if rest.is_empty() {
            TargetRoute::EmptyPrefix("snap")
        } else {
            TargetRoute::Snap(rest)
        };
    }
    if has_flatpak && looks_like_flatpak_app_id(raw) {
        return TargetRoute::ReverseDnsFlatpak(raw);
    }
    TargetRoute::Default(raw)
}

/// Prints detailed package metadata cleanly in headless `rig info <pkg>` mode across any backend.
pub async fn run_cli_info(
    backend: &dyn Backend,
    aur: Option<&AurBackend>,
    has_flatpak: bool,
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
        let helper = aur.ok_or_else(|| {
            color_eyre::eyre::eyre!(
                "No AUR helper (paru/yay) found in PATH. Run 'rig setup' to install or configure one."
            )
        })?;
        match helper.inspect(&key, &cancel).await {
            Ok(d) => d,
            Err(BackendError::Cancelled) => return Err(BackendError::Cancelled.into()),
            Err(err) => {
                let msg = err.to_string();
                if is_pkg_not_found_msg(&msg) {
                    return Err(color_eyre::eyre::eyre!(
                        "Package '{package}' was not found in the AUR."
                    ));
                }
                return Err(color_eyre::eyre::eyre!(
                    "Could not inspect AUR package '{package}': {msg}"
                ));
            }
        }
    } else {
        match backend.inspect(&key, &cancel).await {
            Ok(d) => d,
            Err(BackendError::Cancelled) => return Err(BackendError::Cancelled.into()),
            Err(err) => {
                let msg = err.to_string();
                if is_pkg_not_found_msg(&msg) {
                    if !has_flatpak && looks_like_flatpak_app_id(package) {
                        return Err(color_eyre::eyre::eyre!(format_not_found_error(
                            package,
                            &["official repos"],
                            true,
                        )));
                    }
                    return Err(color_eyre::eyre::eyre!(
                        "Package '{package}' was not found in official repos. Run 'rig info --all {package}' to search all enabled sources."
                    ));
                }
                return Err(color_eyre::eyre::eyre!(
                    "Could not inspect package '{package}': {msg}"
                ));
            }
        }
    };

    print_pkg_detail(&key, detail);
    Ok(())
}
