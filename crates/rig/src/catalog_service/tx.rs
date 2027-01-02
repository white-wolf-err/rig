use super::*;
use crate::cli_style::{
    BOLD_YELLOW, CYAN, DIM, RESET, Tone, eprintln_conflict, eprintln_error, eprintln_hint_with,
    eprintln_warning, fmt_cancelled, fmt_ok_line, fmt_prompt, fmt_status, fmt_warning_line, paint,
    stderr_styled_with_no_color, stdout_styled_with_no_color,
};

/// Options for headless CLI transaction execution.
#[derive(Debug, Clone, Copy)]
pub struct CliTxOpts {
    pub dry_run: bool,
    pub yes: bool,
    pub no_color: bool,
    pub aur_scoped: bool,
}

/// Outcome of a headless CLI transaction so callers only record history when execution actually ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CliTxOutcome {
    pub exit_code: i32,
    pub executed: bool,
}

impl CliTxOutcome {
    #[must_use]
    pub const fn skipped(exit_code: i32) -> Self {
        Self {
            exit_code,
            executed: false,
        }
    }

    #[must_use]
    pub const fn ran(exit_code: i32) -> Self {
        Self {
            exit_code,
            executed: true,
        }
    }
}

pub(crate) fn format_plan_marker_label(plan: &TxPlan) -> String {
    let action = match (
        !plan.to_install.is_empty(),
        !plan.to_upgrade.is_empty(),
        !plan.to_remove.is_empty(),
    ) {
        (true, true, true) => "install+upgrade+remove",
        (true, true, false) => "install+upgrade",
        (true, false, true) => "install+remove",
        (false, true, true) => "upgrade+remove",
        (true, false, false) => "install",
        (false, true, false) => "upgrade",
        (false, false, true) => "remove",
        (false, false, false) => "transaction",
    };
    let mut names = BTreeSet::new();
    for key in plan
        .to_install
        .iter()
        .chain(plan.to_upgrade.iter())
        .chain(plan.to_remove.iter())
    {
        names.insert(key.name.as_str());
    }
    if names.is_empty() {
        action.to_owned()
    } else {
        format!(
            "{action} {}",
            names.into_iter().collect::<Vec<_>>().join(" ")
        )
    }
}

fn should_use_interactive_pty(escalator: EscalatorKind, askpass_mode: AskpassMode) -> bool {
    matches!(escalator, EscalatorKind::Doas)
        || (escalator == EscalatorKind::Sudo && askpass_mode == AskpassMode::Pty)
}

/// Plans, checks locks/protected targets, and executes native/mixed-AUR transactions via `PtyHandle`.
#[allow(clippy::too_many_arguments)]
pub async fn run_cli_tx(
    arch: &ArchBackend,
    aur: Option<&AurBackend>,
    cache_file: Option<&Path>,
    state_dir: Option<&Path>,
    distro_id: &str,
    cfg: &Config,
    req_builder: impl FnOnce(&Catalog) -> TxRequest,
    opts: CliTxOpts,
) -> color_eyre::Result<CliTxOutcome> {
    let aur_scoped = opts.aur_scoped;
    let cancel = CancellationToken::new();
    if !opts.dry_run {
        match evaluate_lock(&arch.check_locks()) {
            LockDecision::Clear => {}
            LockDecision::Warn(msg) => eprintln_warning(&msg),
            LockDecision::Block(lock_err) => {
                eprintln_error(&lock_err.to_string());
                return Ok(CliTxOutcome::skipped(1));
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
            println!(
                "{}",
                fmt_ok_line(
                    "System is up to date.",
                    stdout_styled_with_no_color(opts.no_color)
                )
            );
            return Ok(CliTxOutcome::skipped(0));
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
        // AUR source tarballs and build outputs have unknown size prior to fetching/building,
        // so clear partial native totals rather than reporting e.g. `Download 0 B`.
        p.download_size = None;
        p.installed_size_delta = None;
        p.warnings.push(
            "AUR packages are built as your user via paru/yay; final installation via pacman -U is system-wide."
                .to_owned(),
        );
        p
    } else if aur_scoped && req.upgrade {
        let mut p = arch.plan_tx(&req, &cancel).await?;
        p.warnings.push(
            "Official and AUR upgrades will run via your configured AUR helper as your user."
                .to_owned(),
        );
        p
    } else {
        arch.plan_tx(&req, &cancel).await?
    };

    if let Some(updates) = remote_updates
        && plan.to_upgrade.is_empty()
    {
        plan.to_upgrade = resolve_canonical_update_keys(&catalog, updates.keys());
    }
    if plan.to_install.is_empty()
        && plan.to_upgrade.is_empty()
        && plan.to_remove.is_empty()
        && plan.conflicts.is_empty()
        && !(aur_scoped && req.upgrade)
    {
        print_no_changes_message(Some(&catalog), &req, opts.no_color);
        return Ok(CliTxOutcome::skipped(0));
    }

    print_plan_summary(&plan, opts.dry_run, opts.no_color);
    if !plan.conflicts.is_empty() {
        for c in &plan.conflicts {
            eprintln_conflict(c);
        }
        print_recovery_hint(BackendId::Arch, &plan.conflicts, opts.no_color);
        return Ok(CliTxOutcome::skipped(1));
    }

    if opts.dry_run {
        return Ok(CliTxOutcome::skipped(0));
    }

    let protected = protected_targets_for_plan(arch, &catalog, &plan);
    if !confirm_cli_plan(&protected, opts.yes, opts.no_color)? {
        tracing::info!(plan = %format_plan_marker_label(&plan), "CLI transaction cancelled at confirmation prompt");
        return Ok(CliTxOutcome::skipped(1));
    }

    let pm_interactive_for_aur = !opts.yes && io::stdin().is_terminal();
    let cmds: Vec<CommandSpec> = if aur_scoped && req.upgrade {
        let helper = aur.ok_or_else(|| color_eyre::eyre::eyre!("No AUR helper found in $PATH"))?;
        vec![helper.build_full_upgrade_command(&ExecOpts {
            interactive: pm_interactive_for_aur,
            no_color: opts.no_color,
        })]
    } else if has_aur {
        let helper = aur.ok_or_else(|| color_eyre::eyre::eyre!("No AUR helper found in $PATH"))?;
        helper.build_mixed_commands(
            arch,
            &plan,
            &ExecOpts {
                interactive: pm_interactive_for_aur,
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

    crate::ops::write_active_run_marker(state_dir, &format_plan_marker_label(&plan));
    let mut exit_code = 0;
    let use_single_pty = has_aur
        && cmds.len() > 1
        && cmds.iter().any(|c| c.needs_root)
        && cmds.iter().any(|c| !c.needs_root);

    if use_single_pty {
        let escalator = detect_escalator(cfg.general.privilege_escalator)
            .ok_or_else(|| color_eyre::eyre::eyre!("Neither sudo nor doas found in $PATH"))?;
        let needs_tty_auth = should_use_interactive_pty(escalator, cfg.general.sudo_askpass_mode);
        let interactive_pty = needs_tty_auth || pm_interactive_for_aur;
        if needs_tty_auth && !has_cached_credentials(escalator) && !io::stdin().is_terminal() {
            crate::ops::clear_active_run_marker(state_dir);
            return Err(color_eyre::eyre::eyre!(
                "Interactive authentication via {escalator:?} requires a TTY when credentials are not cached."
            ));
        }
        let askpass_guard = if escalator == EscalatorKind::Sudo
            && cfg.general.sudo_askpass_mode == AskpassMode::Socket
            && !has_cached_credentials(EscalatorKind::Sudo)
        {
            let secret = read_password_from_tty("[rig] sudo password: ")?;
            let exe = std::env::current_exe()?;
            Some(AskpassSocketGuard::start(&exe, secret)?)
        } else {
            None
        };
        let term_size = crossterm::terminal::size().unwrap_or((100, 30));
        let script =
            build_mixed_pty_script(&cmds, cfg, askpass_guard.as_ref(), opts.no_color, term_size)
                .map_err(|e| {
                    crate::ops::clear_active_run_marker(state_dir);
                    color_eyre::eyre::eyre!(e)
                })?;
        let (seq_dir, script_path) = write_mixed_pty_script(&script).inspect_err(|_| {
            crate::ops::clear_active_run_marker(state_dir);
        })?;
        let mut pty_spec = PtyCommandSpec::new("/bin/sh")
            .args([script_path.to_string_lossy().into_owned()])
            .size(term_size.0, term_size.1);
        pty_spec.scrub_askpass_env = true;
        pty_spec.no_color = opts.no_color;
        pty_spec.scrollback_rows = cfg.general.scrollback_rows;

        let (rc, tail_lines) =
            spawn_and_stream_pty_with_tail(pty_spec, interactive_pty, None).await?;
        exit_code = rc;
        drop(seq_dir);
        drop(askpass_guard);
        if exit_code != 0 {
            let backend = if has_aur {
                BackendId::Aur
            } else {
                BackendId::Arch
            };
            print_recovery_hint(backend, &tail_lines, opts.no_color);
        }
    } else {
        for cmd in cmds {
            let mut askpass_guard = None;
            let mut interactive_pty = !cmd.needs_root;
            if cmd.needs_root {
                let escalator =
                    detect_escalator(cfg.general.privilege_escalator).ok_or_else(|| {
                        color_eyre::eyre::eyre!("Neither sudo nor doas found in $PATH")
                    })?;
                let needs_tty_auth =
                    should_use_interactive_pty(escalator, cfg.general.sudo_askpass_mode);
                interactive_pty = needs_tty_auth || (has_aur && pm_interactive_for_aur);
                if needs_tty_auth
                    && !has_cached_credentials(escalator)
                    && !io::stdin().is_terminal()
                {
                    crate::ops::clear_active_run_marker(state_dir);
                    return Err(color_eyre::eyre::eyre!(
                        "Interactive authentication via {escalator:?} requires a TTY when credentials are not cached."
                    ));
                }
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
            .map_err(|e| {
                crate::ops::clear_active_run_marker(state_dir);
                color_eyre::eyre::eyre!(e)
            })?;

            let (rc, tail_lines) =
                spawn_and_stream_pty_with_tail(pty_spec, interactive_pty, None).await?;
            exit_code = rc;
            drop(askpass_guard);
            if exit_code != 0 {
                let backend =
                    rig_core::detect_backend_from_command(&cmd.program).unwrap_or(if has_aur {
                        BackendId::Aur
                    } else {
                        BackendId::Arch
                    });
                print_recovery_hint(backend, &tail_lines, opts.no_color);
                break;
            }
        }
    }
    crate::ops::clear_active_run_marker(state_dir);

    Ok(CliTxOutcome::ran(exit_code))
}

pub(crate) fn print_no_changes_message(catalog: Option<&Catalog>, req: &TxRequest, no_color: bool) {
    let styled = stdout_styled_with_no_color(no_color);
    if !req.install.is_empty()
        && let Some(cat) = catalog
    {
        let mut printed_any = false;
        for key in &req.install {
            if let Some(pkg) = cat
                .packages
                .iter()
                .find(|p| p.installed && p.key.name == key.name)
            {
                let ver = pkg
                    .installed_version
                    .as_deref()
                    .unwrap_or(pkg.version.as_str());
                println!(
                    "{}",
                    fmt_ok_line(
                        &format!(
                            "{} {} is already installed and up to date.",
                            paint(&pkg.key.name, crate::cli_style::BOLD_WHITE, styled),
                            paint(ver, CYAN, styled)
                        ),
                        styled
                    )
                );
                printed_any = true;
            }
        }
        if printed_any {
            return;
        }
    }
    if req.upgrade {
        println!("{}", fmt_ok_line("System is up to date.", styled));
    } else {
        println!("{}", paint("Nothing to apply.", DIM, styled));
    }
}

pub(super) fn format_plan_summary_text(plan: &TxPlan, dry_run: bool, styled: bool) -> String {
    let mut out = String::new();
    let (bold, dim, reset, green, yellow, red, cyan) = if styled {
        (
            crate::cli_style::BOLD_CYAN,
            DIM,
            RESET,
            crate::cli_style::BOLD_GREEN,
            BOLD_YELLOW,
            crate::cli_style::BOLD_RED,
            CYAN,
        )
    } else {
        ("", "", "", "", "", "", "")
    };

    if dry_run {
        out.push_str(&format!(
            "{bold}Transaction Plan{reset} {yellow}(dry-run){reset}\n"
        ));
    } else {
        out.push_str(&format!("{bold}Transaction Plan{reset}\n"));
    }

    let push_group = |buf: &mut String, color: &str, glyph: &str, label: &str, keys: &[PkgKey]| {
        if keys.is_empty() {
            return;
        }
        buf.push_str(&format!(
            "  {color}{glyph} {label} ({}){reset}\n",
            keys.len()
        ));
        for k in keys {
            let scope_suffix = if k.backend == BackendId::Flatpak {
                let label = match k.scope {
                    PkgScope::User => "user",
                    PkgScope::System => "system",
                };
                if styled {
                    format!(" {dim}({label}){reset}")
                } else {
                    format!(" ({label})")
                }
            } else {
                String::new()
            };
            if k.repo.is_empty() {
                buf.push_str(&format!("    {bold}{}{reset}{scope_suffix}\n", k.name));
            } else {
                buf.push_str(&format!(
                    "    {dim}{}/{reset}{bold}{}{reset}{scope_suffix}\n",
                    k.repo, k.name
                ));
            }
        }
    };

    let up_glyph = if styled { "↑" } else { "^" };
    push_group(&mut out, green, "+", "Install", &plan.to_install);
    push_group(&mut out, yellow, up_glyph, "Upgrade", &plan.to_upgrade);
    push_group(&mut out, red, "-", "Remove", &plan.to_remove);

    let dl = plan
        .download_size
        .map_or_else(|| "unknown".to_owned(), format_bytes_iec);
    out.push_str(&format!("  {dim}Download{reset}  {cyan}{dl}{reset}\n"));
    if let Some(delta) = plan.installed_size_delta {
        let sign = if delta >= 0 { "+" } else { "-" };
        let delta_color = if !styled {
            ""
        } else if delta > 0 {
            yellow
        } else if delta < 0 {
            green
        } else {
            dim
        };
        out.push_str(&format!(
            "  {dim}Net size{reset}  {delta_color}{sign}{}{reset}\n",
            format_bytes_iec(rig_core::ByteSize(delta.unsigned_abs()))
        ));
    }
    out
}

pub(crate) fn print_plan_summary(plan: &TxPlan, dry_run: bool, no_color: bool) {
    let styled = stdout_styled_with_no_color(no_color);
    print!("{}", format_plan_summary_text(plan, dry_run, styled));
    let err_styled = stderr_styled_with_no_color(no_color);
    for w in &plan.warnings {
        eprintln!("{}", fmt_warning_line(w, err_styled));
    }
}

pub(crate) fn is_confirm_yes(input: &str) -> bool {
    let ans = input.trim().to_ascii_lowercase();
    ans.is_empty() || ans == "y" || ans == "yes"
}

pub(crate) fn confirm_cli_plan(
    protected: &[PkgKey],
    yes: bool,
    no_color: bool,
) -> color_eyre::Result<bool> {
    let err_styled = stderr_styled_with_no_color(no_color);
    let out_styled = stdout_styled_with_no_color(no_color);
    if !protected.is_empty() {
        if !io::stdin().is_terminal() {
            eprintln!(
                "{}",
                crate::cli_style::fmt_error_line(
                    &format!(
                        "protected packages ({}) require interactive CONFIRM verification.",
                        format_keys(protected)
                    ),
                    err_styled
                )
            );
            return Ok(false);
        }
        eprint!(
            "{} {} Type exact {} to proceed: ",
            fmt_status("Protected targets:", Tone::Warn, err_styled),
            paint(&format_keys(protected), BOLD_YELLOW, err_styled),
            paint("CONFIRM", BOLD_YELLOW, err_styled)
        );
        io::stderr().flush()?;
        let mut line = String::new();
        io::stdin().lock().read_line(&mut line)?;
        if line.trim() != "CONFIRM" {
            println!("{}", fmt_cancelled(out_styled));
            return Ok(false);
        }
        return Ok(true);
    }
    if !yes {
        if !io::stdin().is_terminal() {
            eprintln!(
                "{}",
                crate::cli_style::fmt_error_line(
                    "non-interactive execution requires --yes.",
                    err_styled
                )
            );
            return Ok(false);
        }
        eprint!("\n{}", fmt_prompt("Proceed?", "[Y/n]", err_styled));
        io::stderr().flush()?;
        let mut line = String::new();
        io::stdin().lock().read_line(&mut line)?;
        if !is_confirm_yes(&line) {
            println!("{}", fmt_cancelled(out_styled));
            return Ok(false);
        }
    }
    Ok(true)
}

fn is_foreground_tty(stdin: &io::Stdin) -> bool {
    if !stdin.is_terminal() {
        return false;
    }
    // Avoid SIGTTOU/SIGTTIN when invoked in a background process group (e.g. GNU `timeout` without `--foreground`).
    match rustix::termios::tcgetpgrp(stdin) {
        Ok(fg_pgid) => fg_pgid == rustix::process::getpgrp(),
        Err(_) => false,
    }
}

struct TtyPassThroughGuard {
    stdin: io::Stdin,
    orig: rustix::termios::Termios,
}

impl TtyPassThroughGuard {
    fn enter() -> Option<Self> {
        let stdin = io::stdin();
        if !is_foreground_tty(&stdin) {
            return None;
        }
        let orig = tcgetattr(&stdin).ok()?;
        let mut raw = orig.clone();
        // Disable ECHO and canonical buffering so child PTY handles line editing and password masking;
        // keep ISIG enabled so Ctrl-C continues to deliver SIGINT to the CLI loop.
        raw.local_modes
            .remove(LocalModes::ECHO | LocalModes::ICANON);
        tcsetattr(&stdin, OptionalActions::Now, &raw).ok()?;
        Some(Self { stdin, orig })
    }
}

impl Drop for TtyPassThroughGuard {
    fn drop(&mut self) {
        if is_foreground_tty(&self.stdin) {
            let _ = tcsetattr(&self.stdin, OptionalActions::Now, &self.orig);
        }
    }
}

fn spawn_stdin_forwarder(ctrl: PtyController, stop: Arc<AtomicBool>) -> Option<JoinHandle<()>> {
    if !is_foreground_tty(&io::stdin()) {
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

fn looks_like_interactive_prompt(line: &str) -> bool {
    let t = line.trim_end();
    if t.is_empty() {
        return false;
    }
    let lower = t.to_ascii_lowercase();
    lower.contains("password")
        || lower.ends_with("[y/n]")
        || lower.ends_with("(y/n)")
        || lower.ends_with("passphrase:")
        || (lower.starts_with("::") && t.ends_with(':'))
        || t.ends_with("? ")
        || t.ends_with('?')
        || t.ends_with(':')
        || t.ends_with("==>")
}

#[derive(Default)]
pub(super) struct ActivePromptFlusher {
    /// Text of the last-line prompt currently sitting on stdout without a trailing newline.
    active_line: Option<String>,
}

impl ActivePromptFlusher {
    /// Processes the current screen's non-empty lines, flushing stable lines with `\n`
    /// and immediately flushing an active prompt on the last line without waiting for exit.
    pub(super) fn update(
        &mut self,
        emitter: &mut StreamLineEmitter,
        cur_lines: &[String],
        interactive: bool,
    ) -> Vec<u8> {
        let mut buf = Vec::new();
        if cur_lines.is_empty() {
            return buf;
        }

        let stable = &cur_lines[..cur_lines.len() - 1];
        let last = &cur_lines[cur_lines.len() - 1];

        if !stable.is_empty() {
            let emitted = emitter.observe_live(stable);
            if !emitted.is_empty() {
                let mut skip_first = false;
                if let Some(prev_prompt) = self.active_line.take() {
                    buf.push(b'\n');
                    if emitted.first().map(String::as_str) == Some(prev_prompt.as_str()) {
                        skip_first = true;
                    }
                }
                for line in emitted.into_iter().skip(usize::from(skip_first)) {
                    buf.extend_from_slice(line.as_bytes());
                    buf.push(b'\n');
                }
            }
        }

        let should_flush_last = interactive || looks_like_interactive_prompt(last);
        if should_flush_last && !last.is_empty() {
            match self.active_line.as_deref() {
                Some(prev) if prev == last => {}
                Some(_) => {
                    // Rewrite updated active prompt cleanly in place.
                    buf.extend_from_slice(b"\r");
                    buf.extend_from_slice(last.as_bytes());
                    if last.ends_with(':') || last.ends_with('?') || last.ends_with(']') {
                        buf.push(b' ');
                    }
                    buf.extend_from_slice(b"\x1b[K");
                    self.active_line = Some(last.clone());
                }
                None => {
                    buf.extend_from_slice(last.as_bytes());
                    if last.ends_with(':') || last.ends_with('?') || last.ends_with(']') {
                        buf.push(b' ');
                    }
                    self.active_line = Some(last.clone());
                }
            }
        }
        buf
    }

    pub(super) fn finish(
        &mut self,
        emitter: &mut StreamLineEmitter,
        final_lines: &[String],
    ) -> Vec<u8> {
        let mut buf = Vec::new();
        let emitted = emitter.finish(final_lines);
        let mut skip_first = false;
        if let Some(prev_prompt) = self.active_line.take() {
            buf.push(b'\n');
            if emitted.first().map(String::as_str) == Some(prev_prompt.as_str()) {
                skip_first = true;
            }
        }
        for line in emitted.into_iter().skip(usize::from(skip_first)) {
            buf.extend_from_slice(line.as_bytes());
            buf.push(b'\n');
        }
        buf
    }
}

/// Runs a command inside the unified PTY + VT engine.
/// When stdout is an interactive TTY, raw PTY bytes are teed straight to stdout so progress bars,
/// colors, blank lines, and live password prompts render identically to running the tool directly.
/// When stdout is piped/redirected, plain text is emitted cleanly without ANSI escape sequences.
fn posix_single_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Builds a POSIX `/bin/sh` sequence script that executes native root steps and then
/// unprivileged AUR steps inside **one** controlling PTY so `sudo`'s per-TTY ticket is reused
/// while strictly scrubbing askpass/password variables before `paru`/`yay`/`makepkg` runs.
pub(crate) fn build_mixed_pty_script(
    cmds: &[CommandSpec],
    cfg: &Config,
    askpass_guard: Option<&AskpassSocketGuard>,
    no_color: bool,
    term_size: (u16, u16),
) -> Result<String, String> {
    let escalator = detect_escalator(cfg.general.privilege_escalator);
    let enable_sudo_loop = cfg.general.sudo_loop && escalator == Some(EscalatorKind::Sudo);
    let mut script = String::from("#!/bin/sh\n");
    let mut sudo_loop_started = false;
    for (idx, cmd) in cmds.iter().enumerate() {
        let is_last = idx + 1 == cmds.len();
        let line = if cmd.needs_root {
            let (spec, _) = wrap_command_with_privilege(
                cmd,
                cfg,
                askpass_guard,
                cfg.general.scrollback_rows,
                no_color,
                term_size,
            )?;
            let mut parts = Vec::new();
            for (k, v) in &spec.env {
                parts.push(format!("{k}={}", posix_single_quote(v)));
            }
            parts.push(posix_single_quote(&spec.program));
            for arg in &spec.args {
                parts.push(posix_single_quote(arg));
            }
            parts.join(" ")
        } else {
            if cmd.program.is_empty() || cmd.program.contains('=') {
                return Err(format!(
                    "Refusing invalid command program name: {:?}",
                    cmd.program
                ));
            }
            // `pty_spec.scrub_askpass_env = true` already removes all askpass and password vars
            // (including `RIG_SUDO_PASS`) from `/bin/sh` itself; repeat `-u` before the AUR helper
            // as defense in depth.
            let mut parts = vec![
                "env".to_owned(),
                "-u".to_owned(),
                "SUDO_ASKPASS".to_owned(),
                "-u".to_owned(),
                "SSH_ASKPASS".to_owned(),
                "-u".to_owned(),
                "GIT_ASKPASS".to_owned(),
                "-u".to_owned(),
                "SSH_ASKPASS_REQUIRE".to_owned(),
                "-u".to_owned(),
                "SUDO_PROMPT".to_owned(),
                "-u".to_owned(),
                "ASKPASS".to_owned(),
                "'LC_ALL=C'".to_owned(),
                "'LANG=C'".to_owned(),
            ];
            for (k, v) in &cmd.env {
                if k == "RIG_SUDO_PASS"
                    || matches!(
                        k.as_str(),
                        "SUDO_ASKPASS"
                            | "SSH_ASKPASS"
                            | "GIT_ASKPASS"
                            | "SSH_ASKPASS_REQUIRE"
                            | "SUDO_PROMPT"
                            | "ASKPASS"
                            | "LC_ALL"
                            | "LANG"
                            | "COLUMNS"
                            | "LINES"
                    )
                {
                    continue;
                }
                if k.is_empty() || k.starts_with('-') || k.contains('=') {
                    return Err(format!("Refusing invalid environment variable name: {k:?}"));
                }
                parts.push(posix_single_quote(&format!("{k}={v}")));
            }
            parts.push(posix_single_quote(&cmd.program));
            for arg in &cmd.args {
                parts.push(posix_single_quote(arg));
            }
            parts.join(" ")
        };
        if is_last {
            if sudo_loop_started {
                script.push_str(&line);
                script.push_str("\n_rig_rc=$?\nexit $_rig_rc\n");
            } else {
                script.push_str("exec ");
                script.push_str(&line);
                script.push('\n');
            }
        } else {
            script.push_str(&line);
            script.push_str(" || exit $?\n");
            if enable_sudo_loop && cmd.needs_root && !sudo_loop_started {
                sudo_loop_started = true;
                // Keep the cached sudo ticket alive non-interactively during subsequent long
                // unprivileged AUR builds without storing passwords or leaking askpass vars.
                script.push_str(
                    "( while kill -0 $$ 2>/dev/null; do sleep 60; sudo -n -v 2>/dev/null || exit 0; done ) &\n\
                     _rig_sudo_loop=$!\n\
                     trap 'kill $_rig_sudo_loop 2>/dev/null; wait $_rig_sudo_loop 2>/dev/null' EXIT INT TERM HUP\n",
                );
            }
        }
    }
    Ok(script)
}

fn write_mixed_pty_script(script: &str) -> color_eyre::Result<(TempDir, PathBuf)> {
    let dir = Builder::new().prefix("rig-seq-").tempdir()?;
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))?;
    let path = dir.path().join("run.sh");
    let mut f = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&path)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))?;
    f.write_all(script.as_bytes())?;
    f.sync_all()?;
    drop(f);
    Ok((dir, path))
}

#[cfg(test)]
pub(crate) fn pacman_retrieval_hint(tail_lines: &[String]) -> Option<&'static str> {
    rig_core::recovery_hint(BackendId::Arch, tail_lines)
}

pub(crate) fn print_recovery_hint(backend: BackendId, tail_lines: &[String], no_color: bool) {
    if let Some(hint) = rig_core::recovery_hint(backend, tail_lines) {
        eprintln_hint_with(hint, no_color);
    }
}

pub(crate) async fn spawn_and_stream_pty_with_tail(
    spec: PtyCommandSpec,
    interactive: bool,
    statusfd_rx: Option<watch::Receiver<ProgressState>>,
) -> color_eyre::Result<(i32, Vec<String>)> {
    spawn_and_stream_pty_with_tail_mode(spec, interactive, statusfd_rx, false).await
}

pub(crate) async fn spawn_and_stream_pty_with_tail_mode(
    spec: PtyCommandSpec,
    interactive: bool,
    mut statusfd_rx: Option<watch::Receiver<ProgressState>>,
    is_remove: bool,
) -> color_eyre::Result<(i32, Vec<String>)> {
    if !io::stdout().is_terminal() {
        let handle = PtyHandle::spawn(spec)?;
        return run_pty_streaming_with_tail_mode(handle, interactive, statusfd_rx, is_remove).await;
    }

    let (raw_tx, mut raw_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let handle = PtyHandle::spawn_with_raw_tap(spec, Some(raw_tx))?;
    let ctrl = handle.controller();
    let stdin_stop = Arc::new(AtomicBool::new(false));
    let _tty_guard = if interactive {
        TtyPassThroughGuard::enter()
    } else {
        None
    };
    let stdin_handle = if interactive {
        spawn_stdin_forwarder(ctrl.clone(), Arc::clone(&stdin_stop))
    } else {
        None
    };
    let mut wait_task = tokio::task::spawn_blocking(move || handle.wait());
    let mut seen_warnings: BTreeSet<String> = BTreeSet::new();
    let mut at_line_start = true;
    let mut interrupted = false;

    let completion = loop {
        tokio::select! {
            res = &mut wait_task => {
                break res??;
            }
            _ = tokio::signal::ctrl_c() => {
                interrupted = true;
                let _ = ctrl.interrupt();
            }
            maybe_chunk = raw_rx.recv() => {
                if let Some(chunk) = maybe_chunk {
                    if let Some(&last) = chunk.last() {
                        at_line_start = last == b'\n';
                    }
                    let mut out = io::stdout().lock();
                    let _ = out.write_all(&chunk);
                    let _ = out.flush();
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
                    print_statusfd_warnings_only(&st, &mut seen_warnings, &mut at_line_start);
                } else {
                    statusfd_rx = None;
                }
            }
        }
    };

    // Drain any trailing bytes queued before the reader thread hit EOF/EIO.
    {
        let mut out = io::stdout().lock();
        while let Ok(chunk) = raw_rx.try_recv() {
            if let Some(&last) = chunk.last() {
                at_line_start = last == b'\n';
            }
            let _ = out.write_all(&chunk);
        }
        if interrupted {
            let _ = out.write_all(b"\x1b[r\x1b[?25h\x1b]9;4;0;0\x1b\\");
        }
        let _ = out.flush();
    }

    stdin_stop.store(true, Ordering::Release);
    if let Some(h) = stdin_handle {
        let _ = h.join();
    }
    drop(_tty_guard);

    if let Some(rx) = statusfd_rx.as_ref() {
        let st = rx.borrow().clone();
        print_statusfd_warnings_only(&st, &mut seen_warnings, &mut at_line_start);
    }
    if let Some(err) = completion.transcript_error {
        tracing::warn!(error = %err, "PTY transcript write failed");
        let _ = writeln!(io::stderr(), "warning: transcript write failed: {err}");
    }
    Ok((
        completion.exit_status.code().unwrap_or(1),
        completion.tail_lines,
    ))
}

pub(crate) async fn spawn_and_stream_pty(
    spec: PtyCommandSpec,
    interactive: bool,
    statusfd_rx: Option<watch::Receiver<ProgressState>>,
) -> color_eyre::Result<i32> {
    spawn_and_stream_pty_with_tail(spec, interactive, statusfd_rx)
        .await
        .map(|(rc, _)| rc)
}

pub(crate) async fn run_pty_streaming_with_tail_mode(
    handle: PtyHandle,
    interactive: bool,
    mut statusfd_rx: Option<watch::Receiver<ProgressState>>,
    is_remove: bool,
) -> color_eyre::Result<(i32, Vec<String>)> {
    let ctrl = handle.controller();
    let mut snap_rx = handle.subscribe_snapshots();
    let stdin_stop = Arc::new(AtomicBool::new(false));
    let _tty_guard = if interactive {
        TtyPassThroughGuard::enter()
    } else {
        None
    };
    let stdin_handle = if interactive {
        spawn_stdin_forwarder(ctrl.clone(), Arc::clone(&stdin_stop))
    } else {
        None
    };
    let mut wait_task = tokio::task::spawn_blocking(move || handle.wait());
    let mut emitter = StreamLineEmitter::default();
    let mut flusher = ActivePromptFlusher::default();
    let mut last_status_label = String::new();
    let mut seen_warnings: BTreeSet<String> = BTreeSet::new();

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
                    let bytes = flusher.update(&mut emitter, &cur_lines, interactive);
                    if !bytes.is_empty() {
                        let mut out = io::stdout().lock();
                        let _ = out.write_all(&bytes);
                        let _ = out.flush();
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
                    print_statusfd_milestone(&st, &mut last_status_label, &mut seen_warnings, is_remove);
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
    drop(_tty_guard);

    if let Some(rx) = statusfd_rx.as_ref() {
        let st = rx.borrow().clone();
        print_statusfd_milestone(&st, &mut last_status_label, &mut seen_warnings, is_remove);
    }
    if let Some(err) = completion.transcript_error {
        tracing::warn!(error = %err, "PTY transcript write failed");
        let _ = writeln!(io::stderr(), "warning: transcript write failed: {err}");
    }

    let final_lines = extract_non_empty_lines(&completion.final_snapshot);
    let tail_bytes = flusher.finish(&mut emitter, &final_lines);
    if !tail_bytes.is_empty() {
        let mut out = io::stdout().lock();
        let _ = out.write_all(&tail_bytes);
        let _ = out.flush();
    }
    Ok((
        completion.exit_status.code().unwrap_or(1),
        completion.tail_lines,
    ))
}

fn is_progress_redraw_pair(prev: &str, curr: &str) -> bool {
    if !prev.contains('%') || !curr.contains('%') {
        return false;
    }
    let has_progress_chrome = |s: &str| {
        (s.contains('[') && s.contains(']'))
            || s.contains("B/s")
            || s.contains("ETA")
            || s.contains("KiB")
            || s.contains("MiB")
            || s.contains("GiB")
    };
    if has_progress_chrome(prev) && has_progress_chrome(curr) {
        return true;
    }
    fn prefix_before_pct(s: &str) -> Option<&str> {
        let pct_idx = s.find('%')?;
        let head = &s[..pct_idx];
        let trimmed = head.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
        (trimmed.len() < head.len()).then_some(trimmed.trim_end())
    }
    matches!(
        (prefix_before_pct(prev), prefix_before_pct(curr)),
        (Some(a), Some(b)) if !a.is_empty() && a == b
    )
}

fn is_incomplete_progress_bar(line: &str) -> bool {
    let trimmed = line.trim_end();
    if !trimmed.contains('[') || !trimmed.contains(']') {
        return false;
    }
    if let Some(pct_pos) = trimmed.rfind('%') {
        let before = &trimmed[..pct_pos];
        let digits: String = before
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_digit())
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        if let Ok(pct) = digits.parse::<u32>() {
            return pct < 100;
        }
    }
    false
}

#[derive(Default)]
pub(super) struct StreamLineEmitter {
    emitted_history: Vec<String>,
    last_snapshot: Vec<String>,
}

impl StreamLineEmitter {
    pub(super) fn observe_live(&mut self, lines: &[String]) -> Vec<String> {
        let mut out = Vec::new();
        if self.emitted_history.is_empty() {
            let emit: Vec<String> = lines
                .iter()
                .filter(|l| !is_incomplete_progress_bar(l))
                .cloned()
                .collect();
            out.extend(emit.iter().cloned());
            self.record_emitted(&emit);
            self.last_snapshot = lines.to_vec();
            return out;
        }

        let overlap = suffix_prefix_overlap(&self.emitted_history, lines);
        if overlap > 0 {
            let new_slice: Vec<String> = lines[overlap..]
                .iter()
                .filter(|l| !is_incomplete_progress_bar(l))
                .cloned()
                .collect();
            out.extend(new_slice.iter().cloned());
            self.record_emitted(&new_slice);
            self.last_snapshot = lines.to_vec();
            return out;
        }

        let snap_overlap = suffix_prefix_overlap(&self.last_snapshot, lines);
        if snap_overlap > 0 {
            let new_slice: Vec<String> = lines[snap_overlap..]
                .iter()
                .filter(|l| !is_incomplete_progress_bar(l))
                .cloned()
                .collect();
            out.extend(new_slice.iter().cloned());
            self.record_emitted(&new_slice);
            self.last_snapshot = lines.to_vec();
            return out;
        }

        // Multi-line in-place redraw (e.g. `dnf5` or `pacman` updating a progress row):
        // suppress unchanged headers, incomplete bars, and same-index progress redraws.
        let common_prefix = self
            .last_snapshot
            .iter()
            .zip(lines.iter())
            .take_while(|(a, b)| a == b)
            .count();
        if common_prefix >= 2 {
            for (idx, line) in lines.iter().enumerate().skip(common_prefix) {
                let prev = self.last_snapshot.get(idx);
                let is_progress_redraw = prev.is_some_and(|p| is_progress_redraw_pair(p, line));
                if !is_progress_redraw && !is_incomplete_progress_bar(line) && prev != Some(line) {
                    out.push(line.clone());
                }
            }
            self.record_emitted(&out);
            self.last_snapshot = lines.to_vec();
            return out;
        }

        let emit: Vec<String> = lines
            .iter()
            .filter(|l| !is_incomplete_progress_bar(l))
            .cloned()
            .collect();
        out.extend(emit.iter().cloned());
        self.record_emitted(&emit);
        self.last_snapshot = lines.to_vec();
        out
    }

    pub(super) fn finish(&mut self, final_lines: &[String]) -> Vec<String> {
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

pub(super) fn extract_non_empty_lines(snap: &TermSnapshot) -> Vec<String> {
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

pub(crate) fn read_password_from_tty(prompt: &str) -> color_eyre::Result<SecretString> {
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
    state_dir: Option<&Path>,
    cfg: &Config,
    req: TxRequest,
    opts: CliTxOpts,
) -> color_eyre::Result<CliTxOutcome> {
    let cancel = CancellationToken::new();
    if !opts.dry_run {
        match evaluate_lock(&backend.check_locks()) {
            LockDecision::Clear => {}
            LockDecision::Warn(msg) => eprintln_warning(&msg),
            LockDecision::Block(lock_err) => {
                eprintln_error(&lock_err.to_string());
                return Ok(CliTxOutcome::skipped(1));
            }
        }
    }

    let plan = match backend.plan_tx(&req, &cancel).await {
        Ok(plan) => plan,
        Err(rig_backends::BackendError::Cancelled) => {
            return Err(rig_backends::BackendError::Cancelled.into());
        }
        Err(err) => {
            let msg = err.to_string();
            let clean = msg.strip_prefix("backend command failed: ").unwrap_or(&msg);
            eprintln_error(clean);
            print_recovery_hint(backend.id(), &[clean.to_owned()], opts.no_color);
            return Ok(CliTxOutcome::skipped(1));
        }
    };
    if plan.to_install.is_empty()
        && plan.to_upgrade.is_empty()
        && plan.to_remove.is_empty()
        && plan.conflicts.is_empty()
    {
        print_no_changes_message(None, &req, opts.no_color);
        return Ok(CliTxOutcome::skipped(0));
    }

    print_plan_summary(&plan, opts.dry_run, opts.no_color);
    if !plan.conflicts.is_empty() {
        for c in &plan.conflicts {
            eprintln_conflict(c);
        }
        print_recovery_hint(backend.id(), &plan.conflicts, opts.no_color);
        return Ok(CliTxOutcome::skipped(1));
    }
    if opts.dry_run {
        return Ok(CliTxOutcome::skipped(0));
    }

    let protected = if !plan.to_remove.is_empty() {
        let installed_pkgs = match backend.sync_snapshot(&QueryContext::new(), &cancel).await {
            Ok(snap) => snap.packages,
            Err(err) => {
                eprintln_warning(&format!(
                    "could not query installed package versions ({err}); checking protected names only (running-kernel version match unavailable)"
                ));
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

    if !confirm_cli_plan(&protected, opts.yes, opts.no_color)? {
        tracing::info!(plan = %format_plan_marker_label(&plan), "CLI transaction cancelled at confirmation prompt");
        return Ok(CliTxOutcome::skipped(1));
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

    let stdout_is_tty = io::stdout().is_terminal();
    let use_apt_fancy = apt_for_fifo.is_some() && stdout_is_tty && !opts.no_color;
    // On an interactive TTY, skip `APT::Status-Fd=3` because APT disables `Dpkg::Progress-Fancy`
    // whenever an explicit status fd is configured. Piped runs and the TUI keep the FIFO stream.
    let cmds = if let Some(apt) = apt_for_fifo
        && !stdout_is_tty
    {
        let mut sessions = Vec::new();
        let mut out = Vec::new();
        if !plan.to_remove.is_empty() {
            let rm_plan = TxPlan {
                to_remove: plan.to_remove.clone(),
                ..TxPlan::default()
            };
            let sess = spawn_apt_statusfd_session()?;
            let spec = apt.build_status_fd_fifo_command(&rm_plan, &exec_opts, &sess.fifo_path);
            sessions.push((Some(sess), true));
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
            sessions.push((Some(sess), false));
            out.push(spec);
        }
        if out.is_empty() {
            let sess = spawn_apt_statusfd_session()?;
            let spec = apt.build_status_fd_fifo_command(&plan, &exec_opts, &sess.fifo_path);
            sessions.push((Some(sess), false));
            out.push(spec);
        }
        out.into_iter().zip(sessions).collect::<Vec<_>>()
    } else {
        backend
            .build_tx_commands(&plan, &exec_opts)
            .into_iter()
            .map(|c| (c, (None, false)))
            .collect()
    };

    crate::ops::write_active_run_marker(state_dir, &format_plan_marker_label(&plan));
    let mut exit_code = 0;
    for (mut cmd, (sess, is_remove)) in cmds {
        if use_apt_fancy {
            enable_apt_fancy_progress(&mut cmd);
        }
        let mut askpass_guard = None;
        if cmd.needs_root
            && pty_stdin_interactive
            && !has_cached_credentials(escalator)
            && !io::stdin().is_terminal()
        {
            crate::ops::clear_active_run_marker(state_dir);
            return Err(color_eyre::eyre::eyre!(
                "Interactive authentication via {escalator:?} requires a TTY when credentials are not cached."
            ));
        }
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
        .map_err(|e| {
            crate::ops::clear_active_run_marker(state_dir);
            color_eyre::eyre::eyre!(e)
        })?;

        let status_rx = sess.as_ref().map(|s| s.rx.clone());
        let (rc, tail_lines) = spawn_and_stream_pty_with_tail_mode(
            pty_spec,
            pty_stdin_interactive,
            status_rx,
            is_remove,
        )
        .await?;
        exit_code = rc;
        drop(askpass_guard);
        if let Some(s) = sess {
            s.finish();
        }
        if exit_code != 0 {
            print_recovery_hint(backend.id(), &tail_lines, opts.no_color);
            break;
        }
    }
    crate::ops::clear_active_run_marker(state_dir);
    Ok(CliTxOutcome::ran(exit_code))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tx_outcome_marker_label_quoting_and_prompt_helpers_cover_edge_cases() {
        assert_eq!(
            CliTxOutcome::skipped(1),
            CliTxOutcome {
                exit_code: 1,
                executed: false
            }
        );
        assert_eq!(
            CliTxOutcome::ran(0),
            CliTxOutcome {
                exit_code: 0,
                executed: true
            }
        );

        let k = |n: &str| PkgKey::new(BackendId::Arch, "extra", PkgScope::System, n);
        assert_eq!(format_plan_marker_label(&TxPlan::default()), "transaction");
        assert_eq!(
            format_plan_marker_label(&TxPlan {
                to_install: vec![k("rg")],
                to_upgrade: vec![k("fd"), k("rg")],
                to_remove: vec![k("ag")],
                ..TxPlan::default()
            }),
            "install+upgrade+remove ag fd rg"
        );
        assert_eq!(
            format_plan_marker_label(&TxPlan {
                to_install: vec![k("rg")],
                ..TxPlan::default()
            }),
            "install rg"
        );

        assert!(should_use_interactive_pty(
            EscalatorKind::Doas,
            AskpassMode::Socket
        ));
        assert!(should_use_interactive_pty(
            EscalatorKind::Sudo,
            AskpassMode::Pty
        ));
        assert!(!should_use_interactive_pty(
            EscalatorKind::Sudo,
            AskpassMode::Socket
        ));

        assert_eq!(posix_single_quote("simple"), "'simple'");
        assert_eq!(posix_single_quote("a'b"), "'a'\\''b'");
        assert_eq!(posix_single_quote("$(id) `x`"), "'$(id) `x`'");

        assert_eq!(
            suffix_prefix_overlap(
                &["a".to_owned(), "b".to_owned(), "c".to_owned()],
                &["b".to_owned(), "c".to_owned(), "d".to_owned()]
            ),
            2
        );
        assert_eq!(suffix_prefix_overlap(&[], &["a".to_owned()]), 0);

        assert!(is_progress_redraw_pair(
            "[1/1] figlet 10%",
            "[1/1] figlet 55%"
        ));
        assert!(!is_progress_redraw_pair("Installing a", "Removing b"));
        assert!(is_incomplete_progress_bar(
            "(0/1) checking keys [C o o] 12%"
        ));
        assert!(!is_incomplete_progress_bar(
            "(1/1) checking keys [-----] 100%"
        ));

        assert!(looks_like_interactive_prompt("[sudo] password for user:"));
        assert!(looks_like_interactive_prompt("Proceed? [Y/n]"));
        assert!(!looks_like_interactive_prompt("Installing figlet..."));

        assert_eq!(format_keys(&[k("rg"), k("fd")]), "extra/rg, extra/fd");

        print_no_changes_message(
            None,
            &TxRequest {
                upgrade: true,
                ..TxRequest::default()
            },
            true,
        );
        print_no_changes_message(None, &TxRequest::default(), true);
        print_recovery_hint(BackendId::Arch, &["unrelated error".to_owned()], true);
    }

    #[tokio::test]
    async fn run_pty_streaming_executes_real_shell_and_captures_exit_and_tail() {
        let ok_spec = PtyCommandSpec::new("/bin/sh")
            .args(["-c", "echo rig-pty-ok; exit 0"])
            .size(80, 24);
        let ok_handle = PtyHandle::spawn(ok_spec).expect("spawn ok pty");
        let (rc, tail) = run_pty_streaming_with_tail_mode(ok_handle, false, None, false)
            .await
            .expect("pty ok");
        assert_eq!(rc, 0);
        assert!(tail.iter().any(|l| l.contains("rig-pty-ok")));

        let fail_spec = PtyCommandSpec::new("/bin/sh")
            .args(["-c", "echo rig-pty-fail >&2; exit 7"])
            .size(80, 24);
        let fail_handle = PtyHandle::spawn(fail_spec).expect("spawn fail pty");
        let (rc, tail) = run_pty_streaming_with_tail_mode(fail_handle, false, None, false)
            .await
            .expect("pty fail");
        assert_eq!(rc, 7);
        assert!(tail.iter().any(|l| l.contains("rig-pty-fail")));
    }

    #[tokio::test]
    async fn run_cli_non_arch_tx_handles_dry_run_noop_and_missing_pkg_with_mock_apk() {
        let tmp = TempDir::new().unwrap();
        let apk_bin = tmp.path().join("apk");
        std::fs::write(
            &apk_bin,
            r#"#!/bin/sh
if [ "$1" = "add" ] && [ "$2" = "--simulate" ]; then
  for a in "$@"; do
    if [ "$a" = "missing-pkg" ]; then
      echo "ERROR: unable to select packages: missing-pkg" >&2
      exit 1
    fi
  done
  echo "(1/1) Installing figlet (2.2.5-r0)"
  exit 0
fi
exit 0
"#,
        )
        .unwrap();
        std::fs::set_permissions(&apk_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let apk = rig_backends::ApkBackend::new(rig_backends::ApkBackendConfig {
            apk_bin,
            lock_path: tmp.path().join("apk.lock"),
            extra_protected: Vec::new(),
        });
        let opts = CliTxOpts {
            dry_run: true,
            yes: true,
            no_color: true,
            aur_scoped: false,
        };
        let cfg = Config::default();

        let ok = run_cli_non_arch_tx(
            &apk,
            None,
            None,
            &cfg,
            TxRequest {
                install: vec![PkgKey::new(
                    BackendId::Apk,
                    "apk",
                    PkgScope::System,
                    "figlet",
                )],
                remove: Vec::new(),
                upgrade: false,
            },
            opts,
        )
        .await
        .expect("dry run");
        assert_eq!(ok, CliTxOutcome::skipped(0));

        let err = run_cli_non_arch_tx(
            &apk,
            None,
            None,
            &cfg,
            TxRequest {
                install: vec![PkgKey::new(
                    BackendId::Apk,
                    "apk",
                    PkgScope::System,
                    "missing-pkg",
                )],
                remove: Vec::new(),
                upgrade: false,
            },
            opts,
        )
        .await
        .expect("missing pkg");
        assert_eq!(err, CliTxOutcome::skipped(1));
    }
}
