use std::collections::{BTreeMap, VecDeque};
use std::io::{self, BufWriter, Write};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::{Duration, Instant};

use compact_str::CompactString;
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
use rig_backends::{
    AptBackend, Backend, CommandSpec, ExecOpts, ProgressExtractor, QueryContext,
    derive_applied_changes,
};
use rig_core::{
    AppliedChange, AskpassMode, BackendId, ByteSize, Catalog, Config, KeyCode, KeyEvent,
    KeyModifiers, MouseButton, MouseEvent, MouseEventKind, PkgKey, PkgScope, ProgressState,
    QueryAst, Tab, TermSnapshot, TxPlan, TxRequest, parse_query,
};
use rig_exec::{
    AskpassSocketGuard, EscalatorKind, PtyCommandSpec, PtyController, PtyHandle, detect_escalator,
    has_cached_credentials,
};
use rig_tui::{
    AppState, ChipFilter, Effect, Msg, NucleoSearchEngine, SearchEngine, SearchOutcome,
    exec_term_inner_size, update, view,
};
use secrecy::SecretString;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

use crate::catalog_service::{
    HostBackends, LockDecision, StatusFdSession, evaluate_lock, observe_snapshot_progress,
    protected_targets_for_plan, spawn_apt_statusfd_session, sync_and_cache_catalog,
    try_load_warm_catalog, wrap_command_with_privilege,
};
use crate::config_io::save_theme_preference;

const FRAME_BUDGET: Duration = Duration::from_micros(16_667);
const EXEC_TICK_INTERVAL: Duration = Duration::from_millis(100);
const SPINNER_TICK_INTERVAL: Duration = Duration::from_millis(100);
const DETAIL_DEBOUNCE: Duration = Duration::from_millis(80);
const SEARCH_TIMEOUT_MS: u64 = 12;

pub struct InitialExec {
    pub spec: PtyCommandSpec,
    pub interactive: bool,
    pub label: String,
}

struct PendingStep {
    cmd: CommandSpec,
    plan_slice: TxPlan,
    pm_interactive: bool,
    pty_interactive: bool,
    is_apt_fifo: bool,
}

struct ActiveExec {
    ctrl: PtyController,
    term_rx: watch::Receiver<Arc<TermSnapshot>>,
    statusfd_rx: Option<watch::Receiver<ProgressState>>,
    statusfd_session: Option<StatusFdSession>,
    started_at: Instant,
    extractor: Option<Box<dyn ProgressExtractor>>,
    progress_state: ProgressState,
    step_plan: Option<TxPlan>,
    remaining_steps: VecDeque<PendingStep>,
    accumulated_applied: Vec<AppliedChange>,
    accumulated_tail: Vec<String>,
    total_download_size: Option<ByteSize>,
    total_net_size_delta: Option<i64>,
    had_failure: bool,
    had_interrupt: bool,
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
    pub backends: HostBackends,
    pub cfg: Config,
    pub config_file: Option<PathBuf>,
    pub cache_file: Option<PathBuf>,
    pub distro_id: String,
    pub initial_exec: Option<InitialExec>,
}

struct LoopServices {
    backends: HostBackends,
    primary: Option<Arc<dyn Backend>>,
    cfg: Config,
    config_file: Option<PathBuf>,
    cache_file: Option<PathBuf>,
    distro_id: String,
    msg_tx: mpsc::Sender<Msg>,
    search: NucleoSearchEngine,
    search_notify_rx: mpsc::UnboundedReceiver<()>,
    last_search_gen: u64,
    last_search_tab: Tab,
    last_search_chip: ChipFilter,
    last_search_ast: QueryAst,
    last_indexed_catalog_id: Option<u64>,
    last_highlight_center: Option<usize>,
    next_sync_gen: u64,
    next_plan_gen: u64,
    next_inspect_gen: u64,
    detail_debounce: Option<(PkgKey, Instant)>,
    inspect_cancel: Option<CancellationToken>,
    plan_cancel: Option<CancellationToken>,
    sync_cancel: Option<CancellationToken>,
    active_exec: Option<ActiveExec>,
}

impl LoopServices {
    fn sync_search_catalog(&mut self, catalog_id: u64, catalog: &Arc<Catalog>) {
        if self.last_indexed_catalog_id != Some(catalog_id) {
            self.search.set_catalog(catalog);
            self.last_indexed_catalog_id = Some(catalog_id);
            self.last_highlight_center = None;
        }
    }

    fn emit_search_outcome(
        &mut self,
        state: &AppState,
        generation: u64,
        ast: &QueryAst,
        outcome: SearchOutcome,
    ) {
        let sel = state.selected_idx.unwrap_or(0);
        let vis = visible_slice_around_selection(&outcome.indices, sel);
        let highlights = self.search.compute_highlights(&state.catalog, ast, &vis);
        self.last_highlight_center = Some(sel);
        let _ = self.msg_tx.try_send(Msg::SearchResults {
            generation,
            indices: outcome.indices,
            highlights,
            running: outcome.running,
        });
    }

    fn maybe_refresh_viewport_highlights(&mut self, state: &mut AppState) {
        if state.parsed_query.free_text.is_empty() || state.filtered.is_empty() {
            return;
        }
        let sel = state.selected_idx.unwrap_or(0);
        let needs_refresh = match self.last_highlight_center {
            None => true,
            Some(prev) => sel.abs_diff(prev) >= 20,
        };
        if !needs_refresh {
            return;
        }
        let vis = visible_slice_around_selection(&state.filtered, sel);
        let extra = self
            .search
            .compute_highlights(&state.catalog, &state.parsed_query, &vis);
        if !extra.is_empty() {
            state.match_highlights.extend(extra);
            state.dirty = true;
        }
        self.last_highlight_center = Some(sel);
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
    let search = NucleoSearchEngine::with_config(
        Arc::new(move || {
            let _ = search_notify_tx.send(());
        }),
        state.search_config.clone(),
    );

    let primary = ctx.backends.primary_backend();
    let mut services = LoopServices {
        backends: ctx.backends,
        primary,
        cfg: ctx.cfg,
        config_file: ctx.config_file,
        cache_file: ctx.cache_file,
        distro_id: ctx.distro_id,
        msg_tx: msg_tx.clone(),
        search,
        search_notify_rx,
        last_search_gen: 0,
        last_search_tab: state.active_tab,
        last_search_chip: state.active_chip.clone(),
        last_search_ast: QueryAst::default(),
        last_indexed_catalog_id: None,
        last_highlight_center: None,
        next_sync_gen: 0,
        next_plan_gen: 0,
        next_inspect_gen: 0,
        detail_debounce: None,
        inspect_cancel: None,
        plan_cancel: None,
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
            None,
            None,
            VecDeque::new(),
            None,
            None,
            None,
        );
    } else {
        spawn_startup_load(&mut services);
    }

    let mut events = event::EventStream::new();
    let mut sigint = signal(SignalKind::interrupt())?;
    let mut sigterm = signal(SignalKind::terminate())?;
    let mut sighup = signal(SignalKind::hangup())?;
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
        let async_busy = !state.reduced_motion
            && !exec_running
            && (state.catalog_loading || state.search_running || state.detail_loading.is_some());
        let spinner_sleep = if async_busy {
            Some(tokio::time::sleep(SPINNER_TICK_INTERVAL))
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
                cancel_active_exec_bounded(&services).await;
                let _ = update(state, Msg::Quit);
            }
            _ = sigterm.recv() => {
                cancel_active_exec_bounded(&services).await;
                let _ = update(state, Msg::Quit);
            }
            _ = sighup.recv() => {
                cancel_active_exec_bounded(&services).await;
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
                        services.maybe_refresh_viewport_highlights(state);
                    }
                    Some(Err(err)) => return Err(err),
                    None => break,
                }
            }
            ev = async {
                if let Some(exec) = &mut services.active_exec {
                    tokio::select! {
                        r = exec.term_rx.changed() => (true, r.is_ok()),
                        s = async {
                            if let Some(rx) = &mut exec.statusfd_rx {
                                rx.changed().await
                            } else {
                                std::future::pending().await
                            }
                        } => (false, s.is_ok()),
                    }
                } else {
                    std::future::pending().await
                }
            }, if services.active_exec.is_some() => {
                match ev {
                    (true, true) => {
                        if let Some(exec) = &mut services.active_exec {
                            let snap = exec.term_rx.borrow().clone();
                            if let Some(extractor) = &mut exec.extractor {
                                observe_snapshot_progress(&snap, extractor.as_mut(), &mut exec.progress_state);
                                let progress = exec.progress_state.clone();
                                process_msg(state, Msg::ExecProgress(progress), &mut services);
                            }
                            process_msg(state, Msg::TermSnapshotReady(snap), &mut services);
                        }
                    }
                    (false, true) => {
                        if let Some(exec) = &mut services.active_exec
                            && let Some(rx) = &exec.statusfd_rx
                        {
                            let progress = rx.borrow().clone();
                            exec.progress_state = progress.clone();
                            process_msg(state, Msg::ExecProgress(progress), &mut services);
                        }
                    }
                    (false, false) => {
                        if let Some(exec) = &mut services.active_exec {
                            exec.statusfd_rx = None;
                        }
                    }
                    (true, false) => {}
                }
            }
            Some(()) = services.search_notify_rx.recv() => {
                while services.search_notify_rx.try_recv().is_ok() {}
                let gen_id = services.last_search_gen;
                let tab = services.last_search_tab;
                let chip = services.last_search_chip.clone();
                let ast = services.last_search_ast.clone();
                if gen_id == state.search_generation {
                    services.sync_search_catalog(state.catalog_id, &state.catalog);
                    let outcome = services
                        .search
                        .tick(&state.catalog, tab, &chip, &ast, SEARCH_TIMEOUT_MS);
                    services.emit_search_outcome(state, gen_id, &ast, outcome);
                }
            }
            Some(msg) = msg_rx.recv() => {
                handle_incoming_msg(state, msg, &mut services);
                while !state.should_quit {
                    match msg_rx.try_recv() {
                        Ok(extra) => handle_incoming_msg(state, extra, &mut services),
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
                if let Some(sleep) = spinner_sleep {
                    sleep.await;
                }
            }, if async_busy => {
                process_msg(state, Msg::SpinnerTick, &mut services);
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

async fn cancel_active_exec_bounded(services: &LoopServices) {
    if let Some(exec) = &services.active_exec
        && !exec.ctrl.has_exited()
    {
        let ctrl = exec.ctrl.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let _ =
                ctrl.cancel_with_timeouts(Duration::from_millis(200), Duration::from_millis(300));
        })
        .await;
    }
}

fn handle_incoming_msg(state: &mut AppState, msg: Msg, services: &mut LoopServices) {
    match msg {
        Msg::ExecFinished {
            exit_code,
            interrupted,
            success,
            tail_lines,
            applied,
        } => {
            if let Some(mut exec) = services.active_exec.take() {
                if let Some(sess) = exec.statusfd_session.take() {
                    sess.finish();
                }
                let code = exit_code.unwrap_or(1);
                if let Some(step_plan) = &exec.step_plan {
                    let step_applied = derive_applied_changes(step_plan, code);
                    exec.accumulated_applied.extend(step_applied);
                } else {
                    exec.accumulated_applied.extend(applied);
                }
                exec.accumulated_tail.extend(tail_lines);
                exec.had_failure |= !success;
                exec.had_interrupt |= interrupted;

                if success
                    && !interrupted
                    && let Some(next) = exec.remaining_steps.pop_front()
                {
                    launch_pending_step(state, services, next, exec);
                    return;
                }

                let final_tail = if exec.accumulated_tail.len() > 40 {
                    exec.accumulated_tail[exec.accumulated_tail.len() - 40..].to_vec()
                } else {
                    exec.accumulated_tail
                };
                let _ = exec.total_download_size;
                let _ = exec.total_net_size_delta;
                process_msg(
                    state,
                    Msg::ExecFinished {
                        exit_code,
                        interrupted: exec.had_interrupt,
                        success: !exec.had_failure && !exec.had_interrupt,
                        tail_lines: final_tail,
                        applied: exec.accumulated_applied,
                    },
                    services,
                );
            } else {
                process_msg(
                    state,
                    Msg::ExecFinished {
                        exit_code,
                        interrupted,
                        success,
                        tail_lines,
                        applied,
                    },
                    services,
                );
            }
        }
        other => {
            let is_catalog = matches!(&other, Msg::CatalogLoaded(_) | Msg::CatalogLoadedGen { .. });
            process_msg(state, other, services);
            if is_catalog {
                services.sync_search_catalog(state.catalog_id, &state.catalog);
            }
        }
    }
}

fn spawn_startup_load(services: &mut LoopServices) {
    let Some(primary) = services.primary.clone() else {
        let _ = services
            .msg_tx
            .try_send(Msg::BackendsUpdated("no backend detected".to_owned()));
        return;
    };
    let cancel = CancellationToken::new();
    services.sync_cancel = Some(cancel.clone());
    services.next_sync_gen = services.next_sync_gen.saturating_add(1);
    let sync_gen = services.next_sync_gen;
    let stamps = services.backends.primary_source_stamps();
    let arch = services.backends.arch.clone();
    let aur_label = services
        .backends
        .aur
        .as_ref()
        .map(|a| a.helper_kind().as_str().to_owned());
    let cache_file = services.cache_file.clone();
    let distro = services.distro_id.clone();
    let tx = services.msg_tx.clone();

    tokio::spawn(async move {
        let det = primary.detect(&cancel).await;
        if det.available {
            let ver = det.version.unwrap_or_else(|| "available".to_owned());
            let name = match primary.id() {
                BackendId::Arch => "pacman",
                BackendId::Apt => "apt",
                BackendId::Dnf => "dnf",
                _ => "backend",
            };
            let label = match aur_label {
                Some(aur) => format!("{name} ({ver}) · aur ({aur})"),
                None => format!("{name} ({ver})"),
            };
            let _ = tx.send(Msg::BackendsUpdated(label)).await;
        } else {
            let _ = tx
                .send(Msg::BackendsUpdated(format!(
                    "{} unavailable",
                    primary.id()
                )))
                .await;
            return;
        }

        let _ = tx.send(Msg::SyncStarted(sync_gen)).await;
        if let Some(warm) = try_load_warm_catalog(&stamps, cache_file.as_deref()) {
            let _ = tx
                .send(Msg::CatalogLoadedGen {
                    generation: sync_gen,
                    catalog: Box::new(Arc::new(warm)),
                })
                .await;
            if let Some(arch) = arch {
                spawn_remote_updates_refresh(arch, tx, cancel);
            }
            return;
        }

        match sync_and_cache_catalog(
            primary.as_ref(),
            stamps,
            cache_file.as_deref(),
            &distro,
            &cancel,
        )
        .await
        {
            Ok(catalog) => {
                let _ = tx
                    .send(Msg::CatalogLoadedGen {
                        generation: sync_gen,
                        catalog: Box::new(Arc::new(catalog)),
                    })
                    .await;
                if let Some(arch) = arch {
                    spawn_remote_updates_refresh(arch, tx, cancel);
                }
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
    arch: Arc<rig_backends::ArchBackend>,
    tx: mpsc::Sender<Msg>,
    cancel: CancellationToken,
) {
    tokio::spawn(async move {
        let ctx = QueryContext::new();
        if let Ok(updates) = arch.query_remote_updates(&ctx, &cancel).await {
            let map: BTreeMap<PkgKey, String> = updates
                .into_iter()
                .map(|(name, ver)| {
                    (
                        PkgKey::new(BackendId::Arch, "sync", PkgScope::System, name.as_str()),
                        ver.to_string(),
                    )
                })
                .collect();
            let _ = tx.send(Msg::UpdatesRefreshed(map)).await;
        }
    });
}

fn spawn_refresh(services: &mut LoopServices) {
    let Some(primary) = services.primary.clone() else {
        return;
    };
    if let Some(prev) = services.sync_cancel.take() {
        prev.cancel();
    }
    let cancel = CancellationToken::new();
    services.sync_cancel = Some(cancel.clone());
    services.next_sync_gen = services.next_sync_gen.saturating_add(1);
    let sync_gen = services.next_sync_gen;
    let stamps = services.backends.primary_source_stamps();
    let arch = services.backends.arch.clone();
    let cache_file = services.cache_file.clone();
    let distro = services.distro_id.clone();
    let tx = services.msg_tx.clone();

    tokio::spawn(async move {
        let _ = tx.send(Msg::SyncStarted(sync_gen)).await;
        match sync_and_cache_catalog(
            primary.as_ref(),
            stamps,
            cache_file.as_deref(),
            &distro,
            &cancel,
        )
        .await
        {
            Ok(catalog) => {
                let _ = tx
                    .send(Msg::CatalogLoadedGen {
                        generation: sync_gen,
                        catalog: Box::new(Arc::new(catalog)),
                    })
                    .await;
                if let Some(arch) = arch {
                    spawn_remote_updates_refresh(arch, tx, cancel);
                }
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
    services.next_inspect_gen = services.next_inspect_gen.saturating_add(1);
    let _req_gen = services.next_inspect_gen;
    let tx = services.msg_tx.clone();

    let target: Option<Arc<dyn Backend>> = if key.backend == BackendId::Aur {
        services
            .backends
            .aur
            .clone()
            .map(|a| a as Arc<dyn Backend>)
            .or_else(|| services.primary.clone())
    } else {
        services.primary.clone()
    };
    let Some(backend) = target else {
        return;
    };

    tokio::spawn(async move {
        if let Ok(detail) = backend.inspect(&key, &cancel).await
            && !cancel.is_cancelled()
        {
            let _ = tx
                .send(Msg::DetailLoaded {
                    key,
                    detail: Box::new(detail),
                })
                .await;
        }
    });
}

fn spawn_plan(services: &mut LoopServices, req: TxRequest, catalog: Arc<Catalog>) {
    let Some(primary) = services.primary.clone() else {
        let _ = services
            .msg_tx
            .try_send(Msg::TxPlanFailed("No backend available".to_owned()));
        return;
    };
    match evaluate_lock(&primary.check_locks()) {
        LockDecision::Clear => {}
        LockDecision::Warn(msg) => {
            let _ = services.msg_tx.try_send(Msg::StatusNotice(msg));
        }
        LockDecision::Block(lock_msg) => {
            let _ = services.msg_tx.try_send(Msg::TxPlanFailed(lock_msg));
            return;
        }
    }

    if let Some(prev) = services.plan_cancel.take() {
        prev.cancel();
    }
    let cancel = CancellationToken::new();
    services.plan_cancel = Some(cancel.clone());
    services.next_plan_gen = services.next_plan_gen.saturating_add(1);
    let _plan_gen = services.next_plan_gen;

    let arch = services.backends.arch.clone();
    let has_aur = req.install.iter().any(|k| k.backend == BackendId::Aur);
    let tx = services.msg_tx.clone();

    tokio::spawn(async move {
        let remote_updates = if req.upgrade {
            if let Some(arch) = &arch {
                let ctx = QueryContext::new();
                arch.query_remote_updates(&ctx, &cancel).await.ok()
            } else {
                None
            }
        } else {
            None
        };

        let result = if has_aur && primary.id() == BackendId::Arch {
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
                match primary.plan_tx(&native_req, &cancel).await {
                    Ok(p) => p,
                    Err(err) => {
                        if !cancel.is_cancelled() {
                            let _ = tx.send(Msg::TxPlanFailed(err.to_string())).await;
                        }
                        return;
                    }
                }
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
            Ok(p)
        } else {
            primary.plan_tx(&req, &cancel).await
        };

        if cancel.is_cancelled() {
            return;
        }

        match result {
            Ok(mut plan) => {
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
                let protected_targets =
                    protected_targets_for_plan(primary.as_ref(), &catalog, &plan);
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

fn build_steps_for_plan(
    backends: &HostBackends,
    primary: &dyn Backend,
    plan: &TxPlan,
    pm_interactive: bool,
    pty_interactive: bool,
    no_color: bool,
) -> Result<Vec<PendingStep>, String> {
    let has_aur = plan
        .to_install
        .iter()
        .chain(plan.to_upgrade.iter())
        .any(|k| k.backend == BackendId::Aur);
    let opts = ExecOpts {
        interactive: pm_interactive,
        no_color,
    };

    if has_aur && let (Some(arch), Some(aur)) = (&backends.arch, &backends.aur) {
        let cmds = aur.build_mixed_commands(arch.as_ref(), plan, &opts);
        let mut steps = Vec::with_capacity(cmds.len());
        for cmd in cmds {
            let slice = if !cmd.needs_root {
                TxPlan {
                    to_install: plan
                        .to_install
                        .iter()
                        .filter(|k| k.backend == BackendId::Aur)
                        .cloned()
                        .collect(),
                    ..TxPlan::default()
                }
            } else {
                TxPlan {
                    to_install: plan
                        .to_install
                        .iter()
                        .filter(|k| k.backend != BackendId::Aur)
                        .cloned()
                        .collect(),
                    to_upgrade: plan.to_upgrade.clone(),
                    to_remove: plan.to_remove.clone(),
                    ..TxPlan::default()
                }
            };
            steps.push(PendingStep {
                pm_interactive: !cmd.needs_root || pm_interactive,
                pty_interactive: !cmd.needs_root || pty_interactive,
                is_apt_fifo: false,
                cmd,
                plan_slice: slice,
            });
        }
        return Ok(steps);
    }

    if has_aur && backends.aur.is_none() {
        return Err("No AUR helper (paru/yay) found in $PATH".to_owned());
    }

    let is_apt = primary.id() == BackendId::Apt && backends.apt.is_some();
    let mut steps = Vec::new();
    if !plan.to_remove.is_empty() && (!plan.to_install.is_empty() || !plan.to_upgrade.is_empty()) {
        let rm_plan = TxPlan {
            to_remove: plan.to_remove.clone(),
            ..TxPlan::default()
        };
        let add_plan = TxPlan {
            to_install: plan.to_install.clone(),
            to_upgrade: plan.to_upgrade.clone(),
            ..TxPlan::default()
        };
        for c in primary.build_tx_commands(&rm_plan, &opts) {
            steps.push(PendingStep {
                cmd: c,
                plan_slice: rm_plan.clone(),
                pm_interactive,
                pty_interactive,
                is_apt_fifo: is_apt,
            });
        }
        for c in primary.build_tx_commands(&add_plan, &opts) {
            steps.push(PendingStep {
                cmd: c,
                plan_slice: add_plan.clone(),
                pm_interactive,
                pty_interactive,
                is_apt_fifo: is_apt,
            });
        }
    } else {
        for c in primary.build_tx_commands(plan, &opts) {
            steps.push(PendingStep {
                cmd: c,
                plan_slice: plan.clone(),
                pm_interactive,
                pty_interactive,
                is_apt_fifo: is_apt,
            });
        }
    }
    Ok(steps)
}

fn launch_plan_execution(
    state: &mut AppState,
    services: &mut LoopServices,
    plan: TxPlan,
    interactive: bool,
    password: Option<SecretString>,
) {
    let Some(primary) = services.primary.clone() else {
        let _ = update(state, Msg::StatusNotice("No backend available".to_owned()));
        return;
    };
    match evaluate_lock(&primary.check_locks()) {
        LockDecision::Clear => {}
        LockDecision::Warn(msg) => {
            let _ = update(state, Msg::StatusNotice(msg));
        }
        LockDecision::Block(lock_msg) => {
            let _ = update(state, Msg::StatusNotice(lock_msg));
            return;
        }
    }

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
        } else if !interactive {
            if services.cfg.general.sudo_askpass_mode == AskpassMode::Pty {
                effective_interactive = true;
            } else if !has_cached_credentials(EscalatorKind::Sudo) {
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
    }

    let steps = match build_steps_for_plan(
        &services.backends,
        primary.as_ref(),
        &plan,
        interactive,
        effective_interactive,
        state.theme.monochrome,
    ) {
        Ok(s) if !s.is_empty() => s,
        Ok(_) => {
            let _ = update(state, Msg::StatusNotice("Nothing to execute.".to_owned()));
            return;
        }
        Err(err) => {
            let _ = update(state, Msg::StatusNotice(err));
            return;
        }
    };

    let mut queue = VecDeque::from(steps);
    let first = queue.pop_front().expect("non-empty steps");
    let (statusfd_session, eff_cmd) = prepare_apt_fifo_if_needed(
        &first,
        services.backends.apt.as_deref(),
        state.theme.monochrome,
    );
    let statusfd_rx = statusfd_session.as_ref().map(|s| s.rx.clone());

    let (tcols, trows) = exec_term_inner_size(state.viewport);
    let (pty_spec, _) = match wrap_command_with_privilege(
        &eff_cmd,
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

    let label = format!("{} {}", first.cmd.program, first.cmd.args.join(" "));
    let extractor = if statusfd_session.is_some() {
        None
    } else {
        Some(primary.make_progress_extractor())
    };
    spawn_raw_pty(
        state,
        services,
        pty_spec,
        label,
        first.pty_interactive,
        extractor,
        statusfd_session,
        statusfd_rx,
        Some(first.plan_slice),
        queue,
        askpass_guard,
        plan.download_size,
        plan.installed_size_delta,
    );
}

fn prepare_apt_fifo_if_needed(
    step: &PendingStep,
    apt: Option<&AptBackend>,
    no_color: bool,
) -> (Option<StatusFdSession>, CommandSpec) {
    if step.is_apt_fifo
        && let Some(apt) = apt
        && let Ok(sess) = spawn_apt_statusfd_session()
    {
        let spec = apt.build_status_fd_fifo_command(
            &step.plan_slice,
            &ExecOpts {
                interactive: step.pm_interactive,
                no_color,
            },
            &sess.fifo_path,
        );
        return (Some(sess), spec);
    }
    (None, step.cmd.clone())
}

fn launch_pending_step(
    state: &mut AppState,
    services: &mut LoopServices,
    step: PendingStep,
    prev: ActiveExec,
) {
    let (statusfd_session, eff_cmd) = prepare_apt_fifo_if_needed(
        &step,
        services.backends.apt.as_deref(),
        state.theme.monochrome,
    );
    let statusfd_rx = statusfd_session.as_ref().map(|s| s.rx.clone());
    let (tcols, trows) = exec_term_inner_size(state.viewport);
    let (pty_spec, _) = match wrap_command_with_privilege(
        &eff_cmd,
        &services.cfg,
        None,
        services.cfg.general.scrollback_rows,
        state.theme.monochrome,
        (tcols, trows),
    ) {
        Ok(res) => res,
        Err(err) => {
            process_msg(
                state,
                Msg::ExecFinished {
                    exit_code: None,
                    interrupted: false,
                    success: false,
                    tail_lines: vec![err],
                    applied: prev.accumulated_applied,
                },
                services,
            );
            return;
        }
    };

    let extractor = if statusfd_session.is_some() {
        None
    } else if !step.cmd.needs_root {
        services
            .backends
            .aur
            .as_ref()
            .map(|a| a.make_progress_extractor())
    } else {
        services
            .primary
            .as_ref()
            .map(|b| b.make_progress_extractor())
    };

    match PtyHandle::spawn(pty_spec) {
        Ok(handle) => {
            let ctrl = handle.controller();
            let term_rx = handle.subscribe_snapshots();
            services.active_exec = Some(ActiveExec {
                ctrl,
                term_rx,
                statusfd_rx,
                statusfd_session,
                started_at: prev.started_at,
                extractor,
                progress_state: prev.progress_state,
                step_plan: Some(step.plan_slice),
                remaining_steps: prev.remaining_steps,
                accumulated_applied: prev.accumulated_applied,
                accumulated_tail: prev.accumulated_tail,
                total_download_size: prev.total_download_size,
                total_net_size_delta: prev.total_net_size_delta,
                had_failure: prev.had_failure,
                had_interrupt: prev.had_interrupt,
            });
            let tx = services.msg_tx.clone();
            tokio::task::spawn_blocking(move || match handle.wait() {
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
            });
        }
        Err(err) => {
            process_msg(
                state,
                Msg::ExecFinished {
                    exit_code: None,
                    interrupted: false,
                    success: false,
                    tail_lines: vec![format!("Exec failed: {err}")],
                    applied: prev.accumulated_applied,
                },
                services,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_raw_pty(
    state: &mut AppState,
    services: &mut LoopServices,
    spec: PtyCommandSpec,
    label: String,
    interactive: bool,
    extractor: Option<Box<dyn ProgressExtractor>>,
    statusfd_session: Option<StatusFdSession>,
    statusfd_rx: Option<watch::Receiver<ProgressState>>,
    step_plan: Option<TxPlan>,
    remaining_steps: VecDeque<PendingStep>,
    askpass_guard: Option<AskpassSocketGuard>,
    total_download_size: Option<ByteSize>,
    total_net_size_delta: Option<i64>,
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
                    label: CompactString::from("Running in PTY (indeterminate)"),
                });
            services.active_exec = Some(ActiveExec {
                ctrl,
                term_rx,
                statusfd_rx,
                statusfd_session,
                started_at: Instant::now(),
                extractor,
                progress_state: initial_progress,
                step_plan,
                remaining_steps,
                accumulated_applied: Vec::new(),
                accumulated_tail: Vec::new(),
                total_download_size,
                total_net_size_delta,
                had_failure: false,
                had_interrupt: false,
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
            Effect::SaveTheme(theme_id) => {
                if let Some(path) = services.config_file.as_deref()
                    && let Err(err) = save_theme_preference(path, theme_id.as_str())
                {
                    let _ = update(
                        state,
                        Msg::StatusNotice(format!("Save theme failed: {err}")),
                    );
                }
            }
            Effect::QuerySearch {
                generation,
                tab,
                chip,
                query,
            } => {
                let ast = parse_query(&query);
                services.last_search_gen = generation;
                services.last_search_tab = tab;
                services.last_search_chip = chip.clone();
                services.last_search_ast = ast.clone();
                services.sync_search_catalog(state.catalog_id, &state.catalog);
                let outcome =
                    services
                        .search
                        .query(&state.catalog, tab, &chip, &ast, SEARCH_TIMEOUT_MS);
                services.emit_search_outcome(state, generation, &ast, outcome);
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
                password,
            } => {
                let secret = SecretString::from(password.to_string());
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
    fn pty_auth_does_not_drop_noninteractive_pm_flags() {
        let apt = Arc::new(AptBackend::new(rig_backends::AptBackendConfig {
            apt_get_bin: PathBuf::from("/usr/bin/apt-get"),
            apt_cache_bin: PathBuf::from("/usr/bin/apt-cache"),
            apt_mark_bin: None,
            dpkg_query_bin: PathBuf::from("/usr/bin/dpkg-query"),
            status_file: PathBuf::from("/var/lib/dpkg/status"),
            lists_dir: PathBuf::from("/var/lib/apt/lists"),
            extra_protected: Vec::new(),
        }));
        let backends = HostBackends {
            arch: None,
            aur: None,
            apt: Some(Arc::clone(&apt)),
            dnf: None,
            aur_scoped: false,
        };
        let plan = TxPlan {
            to_remove: vec![PkgKey::new(
                BackendId::Apt,
                "apt",
                PkgScope::System,
                "figlet",
            )],
            ..TxPlan::default()
        };
        let steps = build_steps_for_plan(&backends, apt.as_ref(), &plan, false, true, false)
            .expect("steps");
        assert_eq!(steps.len(), 1);
        assert!(!steps[0].pm_interactive);
        assert!(steps[0].pty_interactive);
        assert!(
            steps[0].cmd.args.iter().any(|a| a == "-y"),
            "missing -y in {:?}",
            steps[0].cmd.args
        );
    }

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
