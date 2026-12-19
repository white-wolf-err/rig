use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::Path;
use std::sync::Arc;

use compact_str::CompactString;
use rig_backends::{
    ArchBackend, Backend, BackendError, BackendRegistry, CacheReadOutcome, CachedCatalog,
    CommandSpec, ExecOpts, ProgressExtractor, QueryContext, load_catalog_validated,
    write_catalog_atomic,
};
use rig_core::{
    BackendId, Catalog, Config, LockStatus, PkgKey, PkgScope, ProgressState, TermSnapshot, TxPlan,
    TxRequest, format_bytes_iec, parse_query,
};
use rig_exec::{
    AskpassSocketGuard, EscalatorKind, PtyCommandSpec, PtyHandle, build_elevated_pty_spec,
    detect_escalator, has_cached_credentials,
};
use rig_tui::{NucleoSearchEngine, SearchEngine};
use rustix::termios::{LocalModes, OptionalActions, tcgetattr, tcsetattr};
use secrecy::SecretString;
use tokio_util::sync::CancellationToken;

/// Discovers and registers compiled backends for the current host.
#[must_use]
pub fn build_registry(arch: &Arc<ArchBackend>) -> BackendRegistry {
    let mut registry = BackendRegistry::new();
    let backend: Arc<dyn Backend> = arch.clone();
    registry.register(backend);
    registry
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
            keys.push(PkgKey::new(BackendId::Arch, repo, PkgScope::System, name));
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
        return Ok((spec, EscalatorKind::DirectRoot));
    }

    let escalator = detect_escalator(cfg.general.privilege_escalator)
        .ok_or_else(|| "Neither sudo nor doas was found in $PATH".to_owned())?;

    let mut spec = build_elevated_pty_spec(
        escalator,
        askpass_guard.map(|g| (g, rig_core::AskpassMode::Socket)),
        &cmd.program,
        &cmd.args,
        false,
    )
    .size(pty_size.0, pty_size.1);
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

    let mut outcome = engine.query(&catalog, rig_core::Tab::Install, &ast, 50);
    while outcome.running {
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        outcome = engine.tick(&catalog, rig_core::Tab::Install, &ast, 20);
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

/// Prints `pacman -Si`/`-Qi` detail cleanly in headless `rig info <pkg>` mode.
pub async fn run_cli_info(
    arch: &ArchBackend,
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
    let detail = arch.inspect(&key, &cancel).await?;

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

/// Plans, checks locks/protected targets, and optionally executes a transaction headlessly via `PtyHandle`.
pub async fn run_cli_tx(
    arch: &ArchBackend,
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

    let mut plan = arch.plan_tx(&req, &cancel).await?;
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

    let escalator = detect_escalator(cfg.general.privilege_escalator)
        .ok_or_else(|| color_eyre::eyre::eyre!("Neither sudo nor doas found in $PATH"))?;
    let mut askpass_guard = None;
    let interactive_pty = match escalator {
        EscalatorKind::Sudo if !has_cached_credentials(EscalatorKind::Sudo) => {
            let secret = read_password_from_tty("[rig] sudo password: ")?;
            let exe = std::env::current_exe()?;
            askpass_guard = Some(AskpassSocketGuard::start(&exe, secret)?);
            false
        }
        EscalatorKind::Doas => true,
        _ => false,
    };

    let cmd = arch.build_tx_command(
        &plan,
        &ExecOpts {
            interactive: interactive_pty,
            no_color: opts.no_color,
        },
    );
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
    let ctrl = handle.controller();
    let mut snap_rx = handle.subscribe_snapshots();
    let mut wait_task = tokio::task::spawn_blocking(move || handle.wait());

    let mut emitted_history: Vec<String> = Vec::new();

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
                        emit_unseen_lines(&mut emitted_history, stable);
                    }
                }
            }
        }
    };
    drop(askpass_guard);

    let final_lines = extract_non_empty_lines(&completion.final_snapshot);
    emit_unseen_lines(&mut emitted_history, &final_lines);
    Ok(completion.exit_status.code().unwrap_or(1))
}

fn emit_unseen_lines(emitted_history: &mut Vec<String>, lines: &[String]) {
    let max_overlap = emitted_history.len().min(lines.len());
    let mut overlap = 0;
    for k in (1..=max_overlap).rev() {
        if emitted_history[emitted_history.len() - k..] == lines[..k] {
            overlap = k;
            break;
        }
    }
    for line in &lines[overlap..] {
        println!("{line}");
        emitted_history.push(line.clone());
    }
    if emitted_history.len() > 256 {
        let excess = emitted_history.len() - 256;
        emitted_history.drain(..excess);
    }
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
