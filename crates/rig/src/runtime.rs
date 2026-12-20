use std::collections::BTreeMap;
use std::io::{self, BufWriter, Write};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::{Duration, Instant};

use crossterm::event::{
    self, Event as CrosstermEvent, KeyCode as CtKeyCode, KeyEvent as CtKeyEvent, KeyEventKind,
    KeyModifiers as CtKeyModifiers, MouseButton as CtMouseButton, MouseEvent as CtMouseEvent,
    MouseEventKind as CtMouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate};
use futures_core::Stream;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use rig_backends::{ArchBackend, Backend, ExecOpts, ProgressExtractor, QueryContext};
use rig_core::{
    Catalog, Config, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    PkgKey, ProgressState, QueryAst, Tab, TermSnapshot, TxPlan, parse_query,
};
use rig_exec::{
    AskpassSocketGuard, EscalatorKind, PtyCommandSpec, PtyController, PtyHandle, detect_escalator,
    has_cached_credentials,
};
use rig_tui::{
    AppState, Effect, Msg, NucleoSearchEngine, SearchEngine, SearchOutcome, exec_term_inner_size,
    matches_remove_filter, update, view,
};
use secrecy::SecretString;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroize;

use crate::catalog_service::{
    format_lock_error, observe_snapshot_progress, protected_targets_for_plan,
    sync_and_cache_catalog, try_load_warm_catalog, wrap_command_with_privilege,
};

const FRAME_BUDGET: Duration = Duration::from_micros(16_667);
const EXEC_TICK_INTERVAL: Duration = Duration::from_millis(100);
const DETAIL_DEBOUNCE: Duration = Duration::from_millis(80);
const SEARCH_TIMEOUT_MS: u64 = 12;

pub struct InitialExec {
    pub spec: PtyCommandSpec,
    pub interactive: bool,
    pub label: String,
}

struct ActiveExec {
    ctrl: PtyController,
    term_rx: watch::Receiver<Arc<TermSnapshot>>,
    started_at: Instant,
    extractor: Option<Box<dyn ProgressExtractor>>,
    progress_state: ProgressState,
}

/// Frame-rate limiter helper tested directly for 60 fps cap + trailing flush (`RT-13`).
#[derive(Debug, Default)]
pub struct FrameGate {
    last_draw: Option<Instant>,
}

impl FrameGate {
    #[must_use]
    pub fn should_draw_now(&self, dirty: bool, now: Instant) -> bool {
        if !dirty {
            return false;
        }
        match self.last_draw {
            Some(prev) => now.saturating_duration_since(prev) >= FRAME_BUDGET,
            None => true,
        }
    }

    #[must_use]
    pub fn next_deadline(&self, dirty: bool, now: Instant) -> Option<Duration> {
        if !dirty {
            return None;
        }
        let rem = match self.last_draw {
            Some(prev) => FRAME_BUDGET.saturating_sub(now.saturating_duration_since(prev)),
            None => Duration::ZERO,
        };
        Some(rem)
    }

    pub fn mark_drawn(&mut self, now: Instant) {
        self.last_draw = Some(now);
    }
}

pub struct RuntimeContext {
    pub arch: Arc<ArchBackend>,
    pub aur_label: Option<String>,
    pub cfg: Config,
    pub cache_file: Option<PathBuf>,
    pub distro_id: String,
    pub initial_exec: Option<InitialExec>,
}

struct LoopServices {
    arch: Arc<ArchBackend>,
    aur_label: Option<String>,
    cfg: Config,
    cache_file: Option<PathBuf>,
    distro_id: String,
    msg_tx: mpsc::Sender<Msg>,
    search: NucleoSearchEngine,
    search_notify_rx: mpsc::UnboundedReceiver<()>,
    last_search_gen: u64,
    last_search_tab: Tab,
    last_search_ast: QueryAst,
    last_indexed_catalog: Option<usize>,
    next_sync_gen: u64,
    detail_debounce: Option<(PkgKey, Instant)>,
    inspect_cancel: Option<CancellationToken>,
    sync_cancel: Option<CancellationToken>,
    active_exec: Option<ActiveExec>,
}

impl LoopServices {
    fn sync_search_catalog(&mut self, catalog: &Arc<Catalog>) {
        let ptr = Arc::as_ptr(catalog) as usize;
        if self.last_indexed_catalog != Some(ptr) {
            self.search.set_catalog(catalog);
            self.last_indexed_catalog = Some(ptr);
        }
    }

    fn emit_search_outcome(
        &mut self,
        state: &AppState,
        generation: u64,
        tab: Tab,
        ast: &QueryAst,
        mut outcome: SearchOutcome,
    ) {
        if tab == Tab::Remove {
            outcome.indices.retain(|&idx| {
                state
                    .catalog
                    .packages
                    .get(idx)
                    .is_some_and(|p| matches_remove_filter(state.remove_filter, p))
            });
        }
        let vis = visible_slice_around_selection(&outcome.indices, state.selected_idx.unwrap_or(0));
        let highlights = self.search.compute_highlights(&state.catalog, ast, &vis);
        let _ = self.msg_tx.try_send(Msg::SearchResults {
            generation,
            indices: outcome.indices,
            highlights,
            running: outcome.running,
        });
    }
}

fn visible_slice_around_selection(indices: &[usize], selected_idx: usize) -> Vec<usize> {
    if indices.is_empty() {
        return Vec::new();
    }
    let start = selected_idx.saturating_sub(25);
    let end = (start + 60).min(indices.len());
    indices[start..end].to_vec()
}

/// Pure event-driven runtime loop (`DESIGN.md` §1.3):
/// - Zero active timers when idle (~0% idle CPU, `RT-14`)
/// - Drains all ready events before drawing (`coalescing`)
/// - Capped at 60 fps (`16.67 ms`) with trailing flush (`RT-13`)
/// - Wraps every frame in `DEC ?2026` (`BeginSynchronizedUpdate` / `EndSynchronizedUpdate`)
pub async fn run_event_loop(
    state: &mut AppState,
    msg_tx: mpsc::Sender<Msg>,
    msg_rx: &mut mpsc::Receiver<Msg>,
    ctx: RuntimeContext,
) -> io::Result<()> {
    let stdout = io::stdout();
    let backend = CrosstermBackend::new(BufWriter::new(stdout));
    let mut terminal = Terminal::new(backend)?;
    terminal.hide_cursor()?;

    if let Ok((cols, rows)) = crossterm::terminal::size() {
        let _ = update(state, Msg::Resize(cols, rows));
    }

    let (search_notify_tx, search_notify_rx) = mpsc::unbounded_channel();
    let search = NucleoSearchEngine::new(Arc::new(move || {
        let _ = search_notify_tx.send(());
    }));

    let mut services = LoopServices {
        arch: Arc::clone(&ctx.arch),
        aur_label: ctx.aur_label,
        cfg: ctx.cfg,
        cache_file: ctx.cache_file,
        distro_id: ctx.distro_id,
        msg_tx: msg_tx.clone(),
        search,
        search_notify_rx,
        last_search_gen: 0,
        last_search_tab: state.active_tab,
        last_search_ast: QueryAst::default(),
        last_indexed_catalog: None,
        next_sync_gen: 0,
        detail_debounce: None,
        inspect_cancel: None,
        sync_cancel: None,
        active_exec: None,
    };

    if let Some(mut init) = ctx.initial_exec {
        let (tcols, trows) = exec_term_inner_size(state.viewport);
        init.spec = init.spec.size(tcols, trows);
        spawn_raw_pty(
            state,
            &mut services,
            init.spec,
            init.label,
            init.interactive,
            None,
            None,
        );
    } else {
        spawn_startup_load(&mut services);
    }

    let mut events = event::EventStream::new();
    let mut sigint = signal(SignalKind::interrupt())?;
    let mut sigterm = signal(SignalKind::terminate())?;
    let mut gate = FrameGate::default();

    // Paint initial frame immediately so first-frame latency is minimal (<100 ms target).
    draw_synchronized(&mut terminal, state)?;
    state.dirty = false;
    gate.mark_drawn(Instant::now());

    loop {
        if state.should_quit {
            break;
        }

        let now = Instant::now();
        let frame_sleep = gate.next_deadline(state.dirty, now).map(tokio::time::sleep);
        let exec_running = state.has_running_exec() && services.active_exec.is_some();
        let exec_sleep = if exec_running {
            Some(tokio::time::sleep(EXEC_TICK_INTERVAL))
        } else {
            None
        };
        let detail_sleep = services
            .detail_debounce
            .as_ref()
            .map(|(_, deadline)| tokio::time::sleep(deadline.saturating_duration_since(now)));

        tokio::select! {
            biased;
            _ = sigint.recv() => {
                if let Some(exec) = &services.active_exec && state.has_running_exec() {
                    let _ = exec.ctrl.interrupt();
                }
                let _ = update(state, Msg::Quit);
            }
            _ = sigterm.recv() => {
                let _ = update(state, Msg::Quit);
            }
            maybe_ct = next_crossterm_event(&mut events) => {
                match maybe_ct {
                    Some(Ok(ev)) => {
                        if let Some(msg) = map_crossterm_event(ev) {
                            process_msg(state, msg, &mut services);
                        }
                        while !state.should_quit && event::poll(Duration::ZERO)? {
                            let ev = event::read()?;
                            if let Some(msg) = map_crossterm_event(ev) {
                                process_msg(state, msg, &mut services);
                            }
                        }
                    }
                    Some(Err(err)) => return Err(err),
                    None => break,
                }
            }
            res = async {
                if let Some(exec) = &mut services.active_exec {
                    exec.term_rx.changed().await
                } else {
                    std::future::pending().await
                }
            }, if services.active_exec.is_some() => {
                if res.is_ok()
                    && let Some(exec) = &mut services.active_exec
                {
                    let snap = exec.term_rx.borrow().clone();
                    if let Some(extractor) = &mut exec.extractor {
                        observe_snapshot_progress(&snap, extractor.as_mut(), &mut exec.progress_state);
                        let progress = exec.progress_state.clone();
                        process_msg(state, Msg::ExecProgress(progress), &mut services);
                    }
                    process_msg(state, Msg::TermSnapshotReady(snap), &mut services);
                }
            }
            Some(()) = services.search_notify_rx.recv() => {
                while services.search_notify_rx.try_recv().is_ok() {}
                let gen_id = services.last_search_gen;
                let tab = services.last_search_tab;
                let ast = services.last_search_ast.clone();
                if gen_id == state.search_generation {
                    services.sync_search_catalog(&state.catalog);
                    let outcome = services.search.tick(&state.catalog, tab, &ast, SEARCH_TIMEOUT_MS);
                    services.emit_search_outcome(state, gen_id, tab, &ast, outcome);
                }
            }
            Some(msg) = msg_rx.recv() => {
                if let Msg::CatalogLoaded(cat) | Msg::CatalogLoadedGen { catalog: cat, .. } = &msg {
                    services.sync_search_catalog(cat);
                }
                process_msg(state, msg, &mut services);
                while !state.should_quit {
                    match msg_rx.try_recv() {
                        Ok(extra) => {
                            if let Msg::CatalogLoaded(cat) | Msg::CatalogLoadedGen { catalog: cat, .. } = &extra {
                                services.sync_search_catalog(cat);
                            }
                            process_msg(state, extra, &mut services);
                        }
                        Err(_) => break,
                    }
                }
            }
            _ = async {
                if let Some(sleep) = detail_sleep {
                    sleep.await;
                }
            }, if services.detail_debounce.is_some() => {
                if let Some((key, _)) = services.detail_debounce.take() {
                    spawn_inspect(&mut services, key);
                }
            }
            _ = async {
                if let Some(sleep) = exec_sleep {
                    sleep.await;
                }
            }, if exec_running => {
                if let Some(exec) = &services.active_exec {
                    let elapsed = exec.started_at.elapsed();
                    process_msg(state, Msg::ExecTick { elapsed }, &mut services);
                }
            }
            _ = async {
                if let Some(sleep) = frame_sleep {
                    sleep.await;
                }
            }, if state.dirty => {}
        }

        if state.should_quit {
            break;
        }

        if !state.has_running_exec()
            && services
                .active_exec
                .as_ref()
                .is_some_and(|e| e.ctrl.has_exited())
        {
            services.active_exec = None;
        }

        let now = Instant::now();
        if gate.should_draw_now(state.dirty, now) {
            draw_synchronized(&mut terminal, state)?;
            state.dirty = false;
            gate.mark_drawn(now);
        }
    }

    Ok(())
}

fn spawn_startup_load(services: &mut LoopServices) {
    let cancel = CancellationToken::new();
    services.sync_cancel = Some(cancel.clone());
    services.next_sync_gen = services.next_sync_gen.saturating_add(1);
    let sync_gen = services.next_sync_gen;
    let arch = Arc::clone(&services.arch);
    let aur_label = services.aur_label.clone();
    let cache_file = services.cache_file.clone();
    let distro = services.distro_id.clone();
    let tx = services.msg_tx.clone();

    tokio::spawn(async move {
        let det = arch.detect(&cancel).await;
        if det.available {
            let ver = det.version.unwrap_or_else(|| "available".to_owned());
            let label = match aur_label {
                Some(aur) => format!("pacman ({ver}) · aur ({aur})"),
                None => format!("pacman ({ver})"),
            };
            let _ = tx.send(Msg::BackendsUpdated(label)).await;
        } else {
            let _ = tx
                .send(Msg::BackendsUpdated("pacman unavailable".to_owned()))
                .await;
            return;
        }

        let _ = tx.send(Msg::SyncStarted(sync_gen)).await;
        if let Some(warm) = try_load_warm_catalog(&arch, cache_file.as_deref()) {
            let _ = tx
                .send(Msg::CatalogLoadedGen {
                    generation: sync_gen,
                    catalog: Box::new(Arc::new(warm)),
                })
                .await;
            spawn_remote_updates_refresh(arch, tx, cancel);
            return;
        }

        match sync_and_cache_catalog(&arch, cache_file.as_deref(), &distro, &cancel).await {
            Ok(catalog) => {
                let _ = tx
                    .send(Msg::CatalogLoadedGen {
                        generation: sync_gen,
                        catalog: Box::new(Arc::new(catalog)),
                    })
                    .await;
                spawn_remote_updates_refresh(arch, tx, cancel);
            }
            Err(err) => {
                let _ = tx
                    .send(Msg::StatusNotice(format!("Backend sync failed: {err}")))
                    .await;
            }
        }
    });
}

fn spawn_remote_updates_refresh(
    arch: Arc<ArchBackend>,
    tx: mpsc::Sender<Msg>,
    cancel: CancellationToken,
) {
    tokio::spawn(async move {
        let ctx = QueryContext::new();
        if let Ok(updates) = arch.query_remote_updates(&ctx, &cancel).await
            && !updates.is_empty()
        {
            let map: BTreeMap<String, String> = updates
                .into_iter()
                .map(|(k, v)| (k, v.to_string()))
                .collect();
            let _ = tx.send(Msg::UpdatesRefreshed(map)).await;
        }
    });
}

fn spawn_refresh(services: &mut LoopServices) {
    if let Some(prev) = services.sync_cancel.take() {
        prev.cancel();
    }
    let cancel = CancellationToken::new();
    services.sync_cancel = Some(cancel.clone());
    services.next_sync_gen = services.next_sync_gen.saturating_add(1);
    let sync_gen = services.next_sync_gen;
    let arch = Arc::clone(&services.arch);
    let cache_file = services.cache_file.clone();
    let distro = services.distro_id.clone();
    let tx = services.msg_tx.clone();

    tokio::spawn(async move {
        let _ = tx.send(Msg::SyncStarted(sync_gen)).await;
        match sync_and_cache_catalog(&arch, cache_file.as_deref(), &distro, &cancel).await {
            Ok(catalog) => {
                let _ = tx
                    .send(Msg::CatalogLoadedGen {
                        generation: sync_gen,
                        catalog: Box::new(Arc::new(catalog)),
                    })
                    .await;
                spawn_remote_updates_refresh(arch, tx, cancel);
            }
            Err(err) => {
                let _ = tx
                    .send(Msg::StatusNotice(format!("Refresh failed: {err}")))
                    .await;
            }
        }
    });
}

fn spawn_inspect(services: &mut LoopServices, key: PkgKey) {
    if let Some(prev) = services.inspect_cancel.take() {
        prev.cancel();
    }
    let cancel = CancellationToken::new();
    services.inspect_cancel = Some(cancel.clone());
    let arch = Arc::clone(&services.arch);
    let tx = services.msg_tx.clone();

    tokio::spawn(async move {
        if let Ok(detail) = arch.inspect(&key, &cancel).await {
            let _ = tx
                .send(Msg::DetailLoaded {
                    key,
                    detail: Box::new(detail),
                })
                .await;
        }
    });
}

fn spawn_plan(services: &mut LoopServices, req: rig_core::TxRequest, catalog: Arc<Catalog>) {
    if let Some(lock_msg) = format_lock_error(&services.arch.check_locks()) {
        let _ = services.msg_tx.try_send(Msg::TxPlanFailed(lock_msg));
        return;
    }

    let arch = Arc::clone(&services.arch);
    let tx = services.msg_tx.clone();
    tokio::spawn(async move {
        let cancel = CancellationToken::new();
        let remote_updates = if req.upgrade {
            let ctx = QueryContext::new();
            arch.query_remote_updates(&ctx, &cancel).await.ok()
        } else {
            None
        };
        match arch.plan_tx(&req, &cancel).await {
            Ok(mut plan) => {
                if let Some(updates) = remote_updates
                    && plan.to_upgrade.is_empty()
                {
                    for name in updates.keys() {
                        plan.to_upgrade.push(PkgKey::new(
                            rig_core::BackendId::Arch,
                            "sync",
                            rig_core::PkgScope::System,
                            name.as_str(),
                        ));
                    }
                }
                let protected_targets = protected_targets_for_plan(&arch, &catalog, &plan);
                let _ = tx
                    .send(Msg::TxPlanReady {
                        request: req,
                        plan,
                        protected_targets,
                    })
                    .await;
            }
            Err(err) => {
                let _ = tx.send(Msg::TxPlanFailed(err.to_string())).await;
            }
        }
    });
}

fn launch_plan_execution(
    state: &mut AppState,
    services: &mut LoopServices,
    plan: TxPlan,
    interactive: bool,
    password: Option<SecretString>,
) {
    if let Some(lock_msg) = format_lock_error(&services.arch.check_locks()) {
        let _ = update(state, Msg::StatusNotice(lock_msg));
        return;
    }

    let cmd = services.arch.build_tx_command(
        &plan,
        &ExecOpts {
            interactive,
            no_color: state.theme.monochrome,
        },
    );

    let escalator = match detect_escalator(services.cfg.general.privilege_escalator) {
        Some(e) => e,
        None => {
            let _ = update(
                state,
                Msg::StatusNotice("Neither sudo nor doas found in $PATH".to_owned()),
            );
            return;
        }
    };

    let mut askpass_guard = None;
    let mut effective_interactive = interactive;
    if escalator == EscalatorKind::Doas {
        // `doas(1)` has no askpass / stdin password mode; always forward PTY input (`RT-19`).
        effective_interactive = true;
    } else if escalator == EscalatorKind::Sudo {
        if let Some(secret) = password {
            match std::env::current_exe()
                .ok()
                .and_then(|exe| AskpassSocketGuard::start(&exe, secret).ok())
            {
                Some(guard) => askpass_guard = Some(guard),
                None => {
                    let _ = update(
                        state,
                        Msg::StatusNotice("Failed to initialize sudo askpass socket".to_owned()),
                    );
                    return;
                }
            }
        } else if !interactive && !has_cached_credentials(EscalatorKind::Sudo) {
            let _ = update(
                state,
                Msg::RequestSudoPassword {
                    plan,
                    interactive,
                    error: None,
                },
            );
            return;
        }
    }

    let cmd = if effective_interactive != interactive {
        services.arch.build_tx_command(
            &plan,
            &ExecOpts {
                interactive: effective_interactive,
                no_color: state.theme.monochrome,
            },
        )
    } else {
        cmd
    };

    let (tcols, trows) = exec_term_inner_size(state.viewport);
    let (pty_spec, _) = match wrap_command_with_privilege(
        &cmd,
        &services.cfg,
        askpass_guard.as_ref(),
        services.cfg.general.scrollback_rows,
        state.theme.monochrome,
        (tcols, trows),
    ) {
        Ok(res) => res,
        Err(err) => {
            let _ = update(state, Msg::StatusNotice(err));
            return;
        }
    };

    let label = format!("{} {}", cmd.program, cmd.args.join(" "));
    let extractor = services.arch.make_progress_extractor();
    spawn_raw_pty(
        state,
        services,
        pty_spec,
        label,
        effective_interactive,
        Some(extractor),
        askpass_guard,
    );
}

fn spawn_raw_pty(
    state: &mut AppState,
    services: &mut LoopServices,
    spec: PtyCommandSpec,
    label: String,
    interactive: bool,
    extractor: Option<Box<dyn ProgressExtractor>>,
    askpass_guard: Option<AskpassSocketGuard>,
) {
    match PtyHandle::spawn(spec) {
        Ok(handle) => {
            let ctrl = handle.controller();
            let term_rx = handle.subscribe_snapshots();
            let _ = update(
                state,
                Msg::ExecStarted {
                    command_label: label,
                    interactive,
                },
            );
            let initial_snap = ctrl.latest_snapshot();
            let _ = update(state, Msg::TermSnapshotReady(initial_snap));
            let mut initial_progress = ProgressState::new(None);
            initial_progress.phases[0].status =
                rig_core::PhaseStatus::Active(rig_core::ProgressSignal::Indeterminate {
                    label: compact_str::CompactString::from("Running in PTY (indeterminate)"),
                });
            services.active_exec = Some(ActiveExec {
                ctrl,
                term_rx,
                started_at: Instant::now(),
                extractor,
                progress_state: initial_progress,
            });

            let tx = services.msg_tx.clone();
            tokio::task::spawn_blocking(move || {
                let res = handle.wait();
                drop(askpass_guard);
                match res {
                    Ok(done) => {
                        let _ = tx.blocking_send(Msg::ExecFinished {
                            exit_code: done.exit_status.code(),
                            interrupted: done.interrupted,
                            success: done.exit_status.success() && !done.interrupted,
                            tail_lines: done.tail_lines,
                            applied: Vec::new(),
                        });
                    }
                    Err(err) => {
                        let _ = tx.blocking_send(Msg::ExecFinished {
                            exit_code: None,
                            interrupted: false,
                            success: false,
                            tail_lines: vec![err.to_string()],
                            applied: Vec::new(),
                        });
                    }
                }
            });
        }
        Err(err) => {
            drop(askpass_guard);
            let _ = update(state, Msg::StatusNotice(format!("Exec failed: {err}")));
        }
    }
}

fn process_msg(state: &mut AppState, msg: Msg, services: &mut LoopServices) {
    let effects = update(state, msg);
    for effect in effects {
        match effect {
            Effect::Exit => {
                state.should_quit = true;
            }
            Effect::SaveTheme(_theme_id) => {}
            Effect::QuerySearch {
                generation,
                tab,
                query,
            } => {
                let ast = parse_query(&query);
                services.last_search_gen = generation;
                services.last_search_tab = tab;
                services.last_search_ast = ast.clone();
                services.sync_search_catalog(&state.catalog);
                let outcome = services
                    .search
                    .query(&state.catalog, tab, &ast, SEARCH_TIMEOUT_MS);
                services.emit_search_outcome(state, generation, tab, &ast, outcome);
            }
            Effect::InspectPackage(key) => {
                services.detail_debounce = Some((key, Instant::now() + DETAIL_DEBOUNCE));
            }
            Effect::RefreshCatalog => {
                spawn_refresh(services);
            }
            Effect::PlanTransaction(req) => {
                let catalog = Arc::clone(&state.catalog);
                spawn_plan(services, req, catalog);
            }
            Effect::ExecutePlan { plan, interactive } => {
                launch_plan_execution(state, services, plan, interactive, None);
            }
            Effect::SubmitSudoPassword {
                plan,
                interactive,
                mut password,
            } => {
                let secret = SecretString::from(password.clone());
                password.zeroize();
                launch_plan_execution(state, services, plan, interactive, Some(secret));
            }
            Effect::TermWrite(bytes) => {
                if let Some(exec) = &services.active_exec {
                    let _ = exec.ctrl.write_input(&bytes);
                }
            }
            Effect::TermResize { cols, rows } => {
                if let Some(exec) = &services.active_exec {
                    let _ = exec.ctrl.resize(cols, rows);
                }
            }
            Effect::TermScroll(offset) => {
                if let Some(exec) = &services.active_exec {
                    exec.ctrl.set_scroll_offset(offset);
                }
            }
            Effect::CancelExec => {
                if let Some(exec) = &services.active_exec {
                    let ctrl = exec.ctrl.clone();
                    tokio::task::spawn_blocking(move || {
                        let _ = ctrl.cancel_with_escalation();
                    });
                }
            }
        }
    }
}

fn draw_synchronized<W: Write>(
    terminal: &mut Terminal<CrosstermBackend<BufWriter<W>>>,
    state: &AppState,
) -> io::Result<()> {
    let mut out = io::stdout();
    execute!(out, BeginSynchronizedUpdate)?;
    let draw_res = terminal.draw(|frame| view(state, frame));
    let end_res = execute!(out, EndSynchronizedUpdate);
    draw_res?;
    end_res
}

async fn next_crossterm_event(
    stream: &mut event::EventStream,
) -> Option<io::Result<CrosstermEvent>> {
    std::future::poll_fn(|cx| match Pin::new(&mut *stream).poll_next(cx) {
        Poll::Ready(val) => Poll::Ready(val),
        Poll::Pending => Poll::Pending,
    })
    .await
}

fn map_crossterm_event(ev: CrosstermEvent) -> Option<Msg> {
    match ev {
        CrosstermEvent::Key(key) => map_key_event(key).map(Msg::Key),
        CrosstermEvent::Mouse(mouse) => map_mouse_event(mouse).map(Msg::Mouse),
        CrosstermEvent::Resize(cols, rows) => Some(Msg::Resize(cols, rows)),
        _ => None,
    }
}

fn map_key_event(key: CtKeyEvent) -> Option<KeyEvent> {
    if key.kind != KeyEventKind::Press {
        return None;
    }
    let code = match key.code {
        CtKeyCode::Char(c) => KeyCode::Char(c),
        CtKeyCode::Enter => KeyCode::Enter,
        CtKeyCode::Esc => KeyCode::Esc,
        CtKeyCode::Tab => KeyCode::Tab,
        CtKeyCode::BackTab => KeyCode::BackTab,
        CtKeyCode::Backspace => KeyCode::Backspace,
        CtKeyCode::Delete => KeyCode::Delete,
        CtKeyCode::Up => KeyCode::Up,
        CtKeyCode::Down => KeyCode::Down,
        CtKeyCode::Left => KeyCode::Left,
        CtKeyCode::Right => KeyCode::Right,
        CtKeyCode::Home => KeyCode::Home,
        CtKeyCode::End => KeyCode::End,
        CtKeyCode::PageUp => KeyCode::PageUp,
        CtKeyCode::PageDown => KeyCode::PageDown,
        CtKeyCode::F(n) => KeyCode::F(n),
        _ => return None,
    };
    let modifiers = KeyModifiers {
        shift: key.modifiers.contains(CtKeyModifiers::SHIFT),
        ctrl: key.modifiers.contains(CtKeyModifiers::CONTROL),
        alt: key.modifiers.contains(CtKeyModifiers::ALT),
    };
    Some(KeyEvent::new(code, modifiers))
}

fn map_mouse_event(mouse: CtMouseEvent) -> Option<MouseEvent> {
    let kind = match mouse.kind {
        CtMouseEventKind::Down(CtMouseButton::Left) => MouseEventKind::Down(MouseButton::Left),
        CtMouseEventKind::Down(CtMouseButton::Right) => MouseEventKind::Down(MouseButton::Right),
        CtMouseEventKind::Down(CtMouseButton::Middle) => MouseEventKind::Down(MouseButton::Middle),
        CtMouseEventKind::ScrollUp => MouseEventKind::ScrollUp,
        CtMouseEventKind::ScrollDown => MouseEventKind::ScrollDown,
        _ => return None,
    };
    Some(MouseEvent {
        kind,
        column: mouse.column,
        row: mouse.row,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rt13_frame_gate_caps_1000_chunks_over_100ms_to_60fps_with_trailing_flush() {
        let mut gate = FrameGate::default();
        let start = Instant::now();
        let mut dirty = false;
        let mut draws = 0_usize;

        for step in 0..1_000 {
            let now = start + Duration::from_micros(step * 100);
            dirty = true;
            if gate.should_draw_now(dirty, now) {
                draws += 1;
                dirty = false;
                gate.mark_drawn(now);
            }
        }
        if dirty {
            let flush_at = start + Duration::from_millis(120);
            if gate.should_draw_now(dirty, flush_at) {
                draws += 1;
                gate.mark_drawn(flush_at);
            }
        }

        assert!(
            draws <= 7,
            "expected <= 7 draws in 100ms (60fps), got {draws}"
        );
        assert!(
            draws >= 6,
            "expected trailing flush + ~6 draws, got {draws}"
        );
    }
}
