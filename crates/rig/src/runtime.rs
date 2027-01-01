use std::collections::{BTreeMap, VecDeque};
use std::io::{self, BufWriter, Write};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::Poll;
use std::time::{Duration, Instant};

use compact_str::CompactString;
use crossterm::clipboard::CopyToClipboard;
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
    AptBackend, AurBackend, AurHelperAvailability, Backend, CommandSpec, ExecOpts,
    ProgressExtractor, QueryContext, derive_applied_changes, load_aur_catalog_cached_with_ttl,
    load_flatpak_catalog_cached_with_ttl,
};
use rig_core::config::{ExecMode, FetchPolicy};
use rig_core::{
    AppliedChange, AskpassMode, AurHelperMode, BackendId, Catalog, Config, HostRepoCaps, KeyCode,
    KeyEvent, KeyModifiers, MissingSourceKind, MouseButton, MouseEvent, MouseEventKind, Package,
    PkgKey, PkgScope, PlannedRepoCommand, ProgressState, QueryAst, RepoRefreshTarget, Tab,
    TermSnapshot, TxPlan, TxRequest, parse_query,
};
use rig_exec::{
    AskpassSocketGuard, EscalatorKind, PtyCommandSpec, PtyController, PtyHandle, detect_escalator,
    find_in_path, has_cached_credentials,
};
use rig_tui::{
    AppState, AurCatalogState, ChipFilter, Effect, FlatpakCatalogState, ModalState, Msg,
    NucleoSearchEngine, SearchEngine, SearchOutcome, SettingChange, SnapCatalogState, SourceStatus,
    detect_icon_mode, exec_term_inner_size, update, view,
};
use secrecy::SecretString;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

use crate::catalog_service::{
    HostBackends, LockDecision, StatusFdSession, evaluate_lock, observe_snapshot_progress,
    protected_targets_for_plan, resolve_canonical_update_keys, spawn_apt_statusfd_session,
    sync_and_cache_catalog, try_load_warm_catalog, wrap_command_with_privilege,
    write_installed_extras_cache,
};
use crate::config_io::{
    load_config, save_aur_helper_preference, save_general_setting, save_ignore_missing_source,
    save_search_setting, save_theme_preference, save_updates_setting,
};
use crate::multi_source::{is_pkg_in_pacman_repo, validate_aur_helper_git_prereqs};

const FRAME_BUDGET: Duration = Duration::from_micros(16_667);
const EXEC_TICK_INTERVAL: Duration = Duration::from_millis(100);
const SPINNER_TICK_INTERVAL: Duration = Duration::from_millis(100);
const DETAIL_DEBOUNCE: Duration = Duration::from_millis(80);
const REMOTE_SEARCH_DEBOUNCE: Duration = Duration::from_millis(250);
const SEARCH_TIMEOUT_MS: u64 = 12;

mod catalog_loads;
mod exec;
#[cfg(test)]
mod tests;

#[cfg(test)]
use catalog_loads::merge_installed_aur_replacing_local;
use catalog_loads::{
    handle_aur_load_event, handle_flatpak_load_event, handle_snap_load_event, merge_aur_catalog,
    merge_flatpak_catalog, merge_snap_catalog, spawn_aur_catalog_load, spawn_flatpak_catalog_load,
    spawn_inspect, spawn_pkgbuild_fetch, spawn_refresh, spawn_remote_search,
    spawn_snap_catalog_load, spawn_startup_load,
};
#[cfg(test)]
use exec::build_steps_for_plan;
use exec::{launch_pending_step, launch_plan_execution, spawn_plan, spawn_raw_pty};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TuiSourceMode {
    /// Interactive TUI default: official catalog first, plus lazy AUR on Arch.
    #[default]
    Default,
    /// Strictly official repository packages only (`--official` or non-Arch hosts).
    Official,
    Aur,
    All,
}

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
    tx_meta: Option<(String, Vec<String>)>,
    remaining_steps: VecDeque<PendingStep>,
    accumulated_applied: Vec<AppliedChange>,
    accumulated_tail: Vec<String>,
    askpass_guard: Option<AskpassSocketGuard>,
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
    pub data_dir: Option<PathBuf>,
    pub state_dir: Option<PathBuf>,
    pub distro_id: String,
    pub initial_exec: Option<InitialExec>,
    pub tui_mode: TuiSourceMode,
}

enum AurLoadEvent {
    Loaded {
        generation: u64,
        packages: Arc<Vec<Package>>,
        from_stale_cache: bool,
        offline_reason: Option<String>,
    },
    Failed {
        generation: u64,
        reason: String,
    },
}

enum FlatpakLoadEvent {
    Loaded {
        generation: u64,
        packages: Arc<Vec<Package>>,
        from_stale_cache: bool,
        offline_reason: Option<String>,
    },
    Failed {
        generation: u64,
        reason: String,
    },
}

enum SnapLoadEvent {
    Loaded {
        generation: u64,
        packages: Arc<Vec<Package>>,
    },
    Failed {
        generation: u64,
        reason: String,
    },
}

struct LoopServices {
    backends: HostBackends,
    primary: Option<Arc<dyn Backend>>,
    tui_mode: TuiSourceMode,
    base_catalog: Option<Arc<Catalog>>,
    aur_full_packages: Option<Arc<Vec<Package>>>,
    aur_catalog_cancel: Option<CancellationToken>,
    aur_catalog_loading: bool,
    latest_aur_gen: Arc<AtomicU64>,
    aur_done_tx: mpsc::UnboundedSender<AurLoadEvent>,
    aur_done_rx: mpsc::UnboundedReceiver<AurLoadEvent>,
    flatpak_full_packages: Option<Arc<Vec<Package>>>,
    flatpak_catalog_cancel: Option<CancellationToken>,
    flatpak_catalog_loading: bool,
    latest_flatpak_gen: Arc<AtomicU64>,
    flatpak_done_tx: mpsc::UnboundedSender<FlatpakLoadEvent>,
    flatpak_done_rx: mpsc::UnboundedReceiver<FlatpakLoadEvent>,
    snap_full_packages: Option<Arc<Vec<Package>>>,
    snap_catalog_cancel: Option<CancellationToken>,
    snap_catalog_loading: bool,
    latest_snap_gen: Arc<AtomicU64>,
    snap_done_tx: mpsc::UnboundedSender<SnapLoadEvent>,
    snap_done_rx: mpsc::UnboundedReceiver<SnapLoadEvent>,
    cfg: Config,
    config_file: Option<PathBuf>,
    cache_file: Option<PathBuf>,
    data_dir: Option<PathBuf>,
    state_dir: Option<PathBuf>,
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
    latest_sync_gen: Arc<AtomicU64>,
    latest_plan_gen: Arc<AtomicU64>,
    latest_inspect_gen: Arc<AtomicU64>,
    latest_pkgbuild_gen: Arc<AtomicU64>,
    pkgbuild_cancel: Option<CancellationToken>,
    latest_remote_search_gen: Arc<AtomicU64>,
    remote_search_debounce: Option<(String, Instant)>,
    remote_search_cancel: Option<CancellationToken>,
    last_remote_query: Option<String>,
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

    fn clear_remote_search_overlay(&mut self, state: &mut AppState) {
        self.remote_search_debounce = None;
        if let Some(prev) = self.remote_search_cancel.take() {
            prev.cancel();
        }
        self.latest_remote_search_gen.fetch_add(1, Ordering::AcqRel);
        if self.last_remote_query.take().is_some()
            && let Some(base) = self.base_catalog.clone()
        {
            let follow_up = update(state, Msg::CatalogLoaded(Box::new(base)));
            self.sync_search_catalog(state.catalog_id, &state.catalog);
            for eff in follow_up {
                if let Effect::InspectPackage(key) = eff {
                    self.detail_debounce = Some((key, Instant::now() + DETAIL_DEBOUNCE));
                }
            }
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
    let mut last_osc94: Option<Osc94State> = None;

    if let Ok((cols, rows)) = crossterm::terminal::size() {
        let _ = update(state, Msg::Resize(cols, rows));
    }

    let (search_notify_tx, search_notify_rx) = mpsc::unbounded_channel();
    let (aur_done_tx, aur_done_rx) = mpsc::unbounded_channel();
    let (flatpak_done_tx, flatpak_done_rx) = mpsc::unbounded_channel();
    let (snap_done_tx, snap_done_rx) = mpsc::unbounded_channel();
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
        tui_mode: ctx.tui_mode,
        base_catalog: None,
        aur_full_packages: None,
        aur_catalog_cancel: None,
        aur_catalog_loading: false,
        latest_aur_gen: Arc::new(AtomicU64::new(0)),
        aur_done_tx,
        aur_done_rx,
        flatpak_full_packages: None,
        flatpak_catalog_cancel: None,
        flatpak_catalog_loading: false,
        latest_flatpak_gen: Arc::new(AtomicU64::new(0)),
        flatpak_done_tx,
        flatpak_done_rx,
        snap_full_packages: None,
        snap_catalog_cancel: None,
        snap_catalog_loading: false,
        latest_snap_gen: Arc::new(AtomicU64::new(0)),
        snap_done_tx,
        snap_done_rx,
        cfg: ctx.cfg,
        config_file: ctx.config_file,
        cache_file: ctx.cache_file,
        data_dir: ctx.data_dir,
        state_dir: ctx.state_dir,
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
        latest_sync_gen: Arc::new(AtomicU64::new(0)),
        latest_plan_gen: Arc::new(AtomicU64::new(0)),
        latest_inspect_gen: Arc::new(AtomicU64::new(0)),
        latest_pkgbuild_gen: Arc::new(AtomicU64::new(0)),
        pkgbuild_cancel: None,
        latest_remote_search_gen: Arc::new(AtomicU64::new(0)),
        remote_search_debounce: None,
        remote_search_cancel: None,
        last_remote_query: None,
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
            None,
            VecDeque::new(),
            None,
        );
    } else {
        spawn_startup_load(&mut services);
        if services.cfg.general.aur_eager_preload
            && services.backends.aur.is_some()
            && services.tui_mode != TuiSourceMode::Official
        {
            let aur_live = services.cfg.general.aur_fetch_policy == FetchPolicy::Live;
            spawn_aur_catalog_load(&mut services, aur_live);
        }
        if services.cfg.updates.background_warmup {
            let warm_backends = services.backends.clone();
            let warm_cache = services.cache_file.clone();
            let warm_distro = services.distro_id.clone();
            let warm_cfg = services.cfg.clone();
            tokio::spawn(async move {
                let cancel = CancellationToken::new();
                let _ = crate::updates::warm_user_caches(
                    &warm_backends,
                    warm_cache.as_deref(),
                    &warm_distro,
                    &warm_cfg,
                    &cancel,
                )
                .await;
            });
        }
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
            && (state.catalog_loading
                || state.search_running
                || state.detail_loading.is_some()
                || matches!(state.aur_catalog_state, AurCatalogState::Loading { .. })
                || matches!(
                    state.flatpak_catalog_state,
                    FlatpakCatalogState::Loading { .. }
                )
                || matches!(state.snap_catalog_state, SnapCatalogState::Loading { .. })
                || matches!(&state.modal, Some(ModalState::Pkgbuild(p)) if p.loading));
        let spinner_sleep = if async_busy {
            Some(tokio::time::sleep(SPINNER_TICK_INTERVAL))
        } else {
            None
        };
        let detail_sleep = services
            .detail_debounce
            .as_ref()
            .map(|(_, deadline)| tokio::time::sleep(deadline.saturating_duration_since(now)));
        let remote_search_sleep = services
            .remote_search_debounce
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
            Some(ev) = services.aur_done_rx.recv() => {
                handle_aur_load_event(state, ev, &mut services);
            }
            Some(ev) = services.flatpak_done_rx.recv() => {
                handle_flatpak_load_event(state, ev, &mut services);
            }
            Some(ev) = services.snap_done_rx.recv() => {
                handle_snap_load_event(state, ev, &mut services);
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
                if let Some(sleep) = remote_search_sleep {
                    sleep.await;
                }
            }, if services.remote_search_debounce.is_some() => {
                if let Some((q, _)) = services.remote_search_debounce.take() {
                    spawn_remote_search(&mut services, q);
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
            emit_osc94_progress(&mut terminal, state, &mut last_osc94);
        }
    }

    if let Some(cancel) = services.aur_catalog_cancel.take() {
        cancel.cancel();
    }
    if let Some(cancel) = services.flatpak_catalog_cancel.take() {
        cancel.cancel();
    }
    if let Some(cancel) = services.pkgbuild_cancel.take() {
        cancel.cancel();
    }
    if last_osc94.is_some() {
        let _ = terminal.backend_mut().write_all(b"\x1b]9;4;0\x1b\\");
        let _ = terminal.backend_mut().flush();
    }

    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Osc94State {
    Determinate(u8),
    Indeterminate,
    Failed,
}

/// Builds an honest snapshot of optional source availability for header/menu display.
#[must_use]
pub fn build_repo_caps(backends: &HostBackends) -> HostRepoCaps {
    let primary = backends.primary_backend().map(|b| b.id());
    let is_dnf5 = backends
        .dnf
        .as_ref()
        .is_some_and(|d| d.flavor() == rig_backends::DnfFlavor::Dnf5);
    HostRepoCaps {
        primary,
        is_dnf5,
        has_flatpak: backends.flatpak.is_some(),
    }
}

pub fn build_source_status(backends: &HostBackends, cfg: &Config, is_arch: bool) -> SourceStatus {
    let avail = if is_arch {
        AurHelperAvailability::probe()
    } else {
        AurHelperAvailability::default()
    };
    SourceStatus {
        populated: true,
        is_arch,
        has_paru: avail.has_paru,
        has_yay: avail.has_yay,
        aur_mode: cfg.general.aur_helper,
        active_aur_helper: backends
            .aur
            .as_ref()
            .map(|a| CompactString::new(a.helper_kind().as_str())),
        has_flatpak: backends.flatpak.is_some(),
        has_snap: backends.snap.is_some(),
        ignore_missing_aur_helper: cfg.general.ignore_missing_aur_helper,
        ignore_missing_flatpak: cfg.general.ignore_missing_flatpak,
    }
}

fn compute_osc94_state(state: &AppState) -> Option<Osc94State> {
    if state.theme.monochrome || !state.terminal_progress {
        return None;
    }
    let ModalState::Exec(exec) = state.modal.as_ref()? else {
        return None;
    };
    if exec.running {
        for phase in &exec.progress.phases {
            if let rig_core::PhaseStatus::Active(rig_core::ProgressSignal::Determinate {
                done,
                total,
                ..
            }) = &phase.status
                && *total > 0
            {
                let pct = ((*done).min(*total) as f64 / *total as f64 * 100.0).round() as u8;
                return Some(Osc94State::Determinate(pct.min(100)));
            }
        }
        return Some(Osc94State::Indeterminate);
    }
    if exec.completion.as_ref().is_some_and(|c| !c.success) {
        return Some(Osc94State::Failed);
    }
    None
}

fn emit_osc94_progress<W: Write>(
    terminal: &mut Terminal<CrosstermBackend<W>>,
    state: &AppState,
    last: &mut Option<Osc94State>,
) {
    let next = compute_osc94_state(state);
    if next == *last {
        return;
    }
    let seq = match next {
        None => "\x1b]9;4;0\x1b\\".to_owned(),
        Some(Osc94State::Determinate(pct)) => format!("\x1b]9;4;1;{pct}\x1b\\"),
        Some(Osc94State::Indeterminate) => "\x1b]9;4;3\x1b\\".to_owned(),
        Some(Osc94State::Failed) => "\x1b]9;4;2\x1b\\".to_owned(),
    };
    if terminal.backend_mut().write_all(seq.as_bytes()).is_ok() {
        let _ = terminal.backend_mut().flush();
    }
    *last = next;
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
                if let Some(rx) = exec.statusfd_rx.take() {
                    let final_prog = rx.borrow().clone();
                    exec.progress_state = final_prog.clone();
                    process_msg(state, Msg::ExecProgress(final_prog), services);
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

                drop(exec.askpass_guard.take());
                let final_success = !exec.had_failure && !exec.had_interrupt;
                let mut refresh_flatpak_after = false;
                let mut tx_action: Option<String> = None;
                if let Some((action, packages)) = exec.tx_meta {
                    refresh_flatpak_after = final_success && action == "add-repo-flatpak";
                    tx_action = Some(action.clone());
                    crate::ops::clear_active_run_marker(services.state_dir.as_deref());
                    crate::ops::record_tx_history(
                        services.state_dir.as_deref(),
                        &crate::ops::HistoryEntry {
                            timestamp_secs: crate::ops::now_unix_secs(),
                            action: action.clone(),
                            packages: packages.clone(),
                            exit_code,
                            success: final_success,
                        },
                    );
                    tracing::info!(
                        action = %action,
                        packages = ?packages,
                        exit_code = ?exit_code,
                        interrupted = exec.had_interrupt,
                        success = final_success,
                        "finished TUI transaction"
                    );
                }
                if !final_success && !rig_core::is_lock_error(&exec.accumulated_tail) {
                    let failed_backend = exec
                        .step_plan
                        .as_ref()
                        .and_then(|p| {
                            p.to_install
                                .iter()
                                .chain(p.to_upgrade.iter())
                                .chain(p.to_remove.iter())
                                .chain(p.explicit_targets.iter())
                                .next()
                                .map(|k| k.backend)
                        })
                        .or_else(|| {
                            tx_action.as_deref().and_then(|action| {
                                if action.contains("flatpak") {
                                    Some(BackendId::Flatpak)
                                } else if action.contains("snap") {
                                    Some(BackendId::Snap)
                                } else if action.contains("aur") {
                                    Some(BackendId::Aur)
                                } else {
                                    None
                                }
                            })
                        })
                        .or_else(|| services.primary.as_ref().map(|p| p.id()));
                    if let Some(backend) = failed_backend
                        && let Some(hint) = rig_core::recovery_hint(backend, &exec.accumulated_tail)
                        && !exec.accumulated_tail.iter().any(|l| l == hint)
                    {
                        exec.accumulated_tail.push(hint.to_owned());
                    }
                }
                let final_tail = if exec.accumulated_tail.len() > 40 {
                    exec.accumulated_tail[exec.accumulated_tail.len() - 40..].to_vec()
                } else {
                    exec.accumulated_tail
                };
                process_msg(
                    state,
                    Msg::ExecFinished {
                        exit_code,
                        interrupted: exec.had_interrupt,
                        success: final_success,
                        tail_lines: final_tail,
                        applied: exec.accumulated_applied,
                    },
                    services,
                );
                if refresh_flatpak_after {
                    spawn_flatpak_catalog_load(services, true);
                }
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
            let is_base_catalog = matches!(&other, Msg::CatalogLoadedGen { .. });
            let is_catalog = matches!(&other, Msg::CatalogLoaded(_) | Msg::CatalogLoadedGen { .. });
            if let Msg::CatalogLoadedGen {
                generation,
                catalog,
            } = other
            {
                let mut effective = if let Some(aur_pkgs) = &services.aur_full_packages {
                    Arc::new(merge_aur_catalog(&catalog, aur_pkgs))
                } else {
                    *catalog
                };
                if let Some(fp_pkgs) = &services.flatpak_full_packages {
                    effective = Arc::new(merge_flatpak_catalog(&effective, fp_pkgs));
                }
                if let Some(snap_pkgs) = &services.snap_full_packages {
                    effective = Arc::new(merge_snap_catalog(&effective, snap_pkgs));
                }
                process_msg(
                    state,
                    Msg::CatalogLoadedGen {
                        generation,
                        catalog: Box::new(effective),
                    },
                    services,
                );
                if is_base_catalog {
                    services.base_catalog = Some(Arc::clone(&state.catalog));
                }
                if is_catalog {
                    services.sync_search_catalog(state.catalog_id, &state.catalog);
                }
                return;
            }
            process_msg(state, other, services);
            if is_base_catalog {
                services.base_catalog = Some(Arc::clone(&state.catalog));
            }
            if is_catalog {
                services.sync_search_catalog(state.catalog_id, &state.catalog);
            }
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
                tracing::info!(theme = %theme_id.as_str(), "saved theme preference");
                if let Some(path) = services.config_file.as_deref()
                    && let Err(err) = save_theme_preference(path, theme_id.as_str())
                {
                    let _ = update(
                        state,
                        Msg::StatusNotice(format!("Save theme failed: {err}")),
                    );
                }
            }
            Effect::SetAurHelper(mode) => {
                tracing::info!(aur_helper = %mode.as_str(), "updated AUR helper preference");
                if let Some(path) = services.config_file.as_deref()
                    && let Err(err) = save_aur_helper_preference(path, mode)
                {
                    let _ = update(
                        state,
                        Msg::StatusNotice(format!("Save AUR helper failed: {err}")),
                    );
                }
                services.cfg.general.aur_helper = mode;
                let is_arch = services.backends.arch.is_some();
                services.backends.aur = if is_arch {
                    AurBackend::probe_system(mode).map(Arc::new)
                } else {
                    None
                };
                let status = build_source_status(&services.backends, &services.cfg, is_arch);
                let _ = update(state, Msg::SourceStatusUpdated(status));
                let caps = build_repo_caps(&services.backends);
                let _ = update(state, Msg::RepoCapsUpdated(caps));
                if is_arch && mode != AurHelperMode::None && services.backends.aur.is_none() {
                    let msg = format!(
                        "{} is not installed. Pick another helper (A) or install it.",
                        mode.as_str()
                    );
                    let _ = update(state, Msg::StatusNotice(msg));
                }
            }
            Effect::SaveSetting(change) => {
                apply_and_save_setting(state, services, change);
            }
            Effect::AddCustomRepo(planned) => {
                spawn_add_custom_repo(state, services, planned);
            }
            Effect::IgnoreMissingSource(kind) => {
                tracing::info!(source = ?kind, "ignored missing source prompt");
                match kind {
                    MissingSourceKind::AurHelper => {
                        services.cfg.general.ignore_missing_aur_helper = true;
                    }
                    MissingSourceKind::Flatpak => {
                        services.cfg.general.ignore_missing_flatpak = true;
                    }
                }
                if let Some(path) = services.config_file.as_deref()
                    && let Err(err) = save_ignore_missing_source(path, kind, true)
                {
                    let _ = update(
                        state,
                        Msg::StatusNotice(format!("Failed saving ignore setting: {err}")),
                    );
                }
            }
            Effect::InstallMissingSource { kind, aur_mode } => {
                tracing::info!(source = ?kind, aur_mode = ?aur_mode, "starting missing source install");
                match kind {
                    MissingSourceKind::Flatpak => {
                        if let Some(primary) = &services.primary {
                            let repo = match primary.id() {
                                BackendId::Apt => "apt",
                                BackendId::Dnf => "dnf",
                                _ => "",
                            };
                            let req = TxRequest {
                                install: vec![PkgKey::new(
                                    primary.id(),
                                    repo,
                                    PkgScope::System,
                                    "flatpak",
                                )],
                                remove: Vec::new(),
                                upgrade: false,
                            };
                            let catalog = Arc::clone(&state.catalog);
                            spawn_plan(services, req, catalog);
                        } else {
                            let _ = update(
                                state,
                                Msg::StatusNotice(
                                    "No native package manager available to install Flatpak."
                                        .to_owned(),
                                ),
                            );
                        }
                    }
                    MissingSourceKind::AurHelper => {
                        let helper_name = match aur_mode {
                            AurHelperMode::Yay => "yay",
                            _ => "paru",
                        };
                        if is_pkg_in_pacman_repo(helper_name) {
                            let req = TxRequest {
                                install: vec![PkgKey::new(
                                    BackendId::Arch,
                                    "",
                                    PkgScope::System,
                                    helper_name,
                                )],
                                remove: Vec::new(),
                                upgrade: false,
                            };
                            let catalog = Arc::clone(&state.catalog);
                            spawn_plan(services, req, catalog);
                        } else if let Err(msg) = validate_aur_helper_git_prereqs() {
                            let _ = update(state, Msg::StatusNotice(msg));
                        } else if let Some(sh) = find_in_path("sh") {
                            let (tcols, trows) = exec_term_inner_size(state.viewport);
                            let script = format!(
                                "set -e; d=$(mktemp -d); trap 'rm -rf \"$d\"' EXIT; \
                                 git clone https://aur.archlinux.org/{helper_name}.git \"$d/{helper_name}\"; \
                                 cd \"$d/{helper_name}\"; makepkg -si"
                            );
                            let spec = PtyCommandSpec::new(sh.to_string_lossy().into_owned())
                                .args(vec!["-c".to_owned(), script])
                                .size(tcols, trows);
                            let mut scrubbed = spec;
                            scrubbed.scrub_askpass_env = true;
                            spawn_raw_pty(
                                state,
                                services,
                                scrubbed,
                                format!("Install {helper_name} from AUR"),
                                true,
                                None,
                                None,
                                None,
                                None,
                                Some((
                                    "install-aur-helper".to_owned(),
                                    vec![helper_name.to_owned()],
                                )),
                                VecDeque::new(),
                                None,
                            );
                        }
                    }
                }
            }
            Effect::ReloadConfig => {
                let outcome = load_config(services.config_file.as_deref());
                services.cfg = outcome.config;
                let mut warnings = state.apply_config(&services.cfg);
                if let Some(w) = outcome.warning {
                    warnings.insert(0, w);
                }
                services
                    .search
                    .set_search_config(services.cfg.search.clone());
                let resolved_icons = resolve_icons_from_env(services.cfg.general.icons);
                let _ = update(state, Msg::IconsResolved(resolved_icons));
                tracing::info!(warnings = warnings.len(), "reloaded config");
                let is_arch = services.backends.arch.is_some();
                services.backends.aur = if is_arch {
                    AurBackend::probe_system(services.cfg.general.aur_helper).map(Arc::new)
                } else {
                    None
                };
                let status = build_source_status(&services.backends, &services.cfg, is_arch);
                let _ = update(state, Msg::SourceStatusUpdated(status));
                let caps = build_repo_caps(&services.backends);
                let _ = update(state, Msg::RepoCapsUpdated(caps));
                let notice = if warnings.is_empty() {
                    "Config reloaded.".to_owned()
                } else {
                    format!("Config reloaded ({})", warnings.join(" | "))
                };
                let _ = update(state, Msg::StatusNotice(notice));
            }
            Effect::LoadSystemStatus => {
                let backends = services.backends.clone();
                let catalog = Arc::clone(&state.catalog);
                let app_paths = crate::paths::AppPaths {
                    config_file: services.config_file.clone(),
                    cache_file: services.cache_file.clone(),
                    data_dir: services.data_dir.clone(),
                    state_dir: services.state_dir.clone(),
                    themes_dir: None,
                    lock_file: None,
                };
                let distro = services.distro_id.clone();
                let is_arch = services.backends.arch.is_some();
                let tx = services.msg_tx.clone();
                tokio::spawn(async move {
                    let snap = crate::status::collect_tui_status_snapshot(
                        &backends, &catalog, &app_paths, &distro, is_arch,
                    )
                    .await;
                    let _ = tx.send(Msg::StatusLoaded(Box::new(snap))).await;
                });
            }
            Effect::LoadCleanReport => {
                let backends = services.backends.clone();
                let app_paths = crate::paths::AppPaths {
                    config_file: services.config_file.clone(),
                    cache_file: services.cache_file.clone(),
                    data_dir: services.data_dir.clone(),
                    state_dir: services.state_dir.clone(),
                    themes_dir: None,
                    lock_file: None,
                };
                let distro = services.distro_id.clone();
                let tx = services.msg_tx.clone();
                tokio::spawn(async move {
                    let cancel = CancellationToken::new();
                    let inspection =
                        crate::clean::inspect_cleanup(&backends, &app_paths, &distro, 3, &cancel)
                            .await;
                    let _ = tx
                        .send(Msg::CleanReportLoaded(Box::new(
                            inspection.to_tui_snapshot(),
                        )))
                        .await;
                });
            }
            Effect::RunCleanup(categories) => {
                spawn_tui_cleanup(state, services, categories);
            }
            Effect::CopyToClipboard { label, text } => {
                let mut out = io::stdout();
                if let Err(err) = execute!(out, CopyToClipboard::to_clipboard_from(text)) {
                    let _ = update(
                        state,
                        Msg::StatusNotice(format!("Clipboard copy failed for {label}: {err}")),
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
                let aur_fully_loaded =
                    matches!(state.aur_catalog_state, AurCatalogState::Ready { .. });
                let flatpak_fully_loaded = matches!(
                    state.flatpak_catalog_state,
                    FlatpakCatalogState::Ready { .. }
                );
                if services.tui_mode != TuiSourceMode::Official
                    && !(aur_fully_loaded && chip == ChipFilter::Aur)
                    && !(flatpak_fully_loaded && chip == ChipFilter::Flatpak)
                {
                    let free = ast.free_text.join(" ");
                    let trimmed = free.trim();
                    if trimmed.len() >= 2 && services.last_remote_query.as_deref() != Some(trimmed)
                    {
                        services.remote_search_debounce =
                            Some((trimmed.to_owned(), Instant::now() + REMOTE_SEARCH_DEBOUNCE));
                    } else if trimmed.is_empty() {
                        services.clear_remote_search_overlay(state);
                    }
                }
            }
            Effect::InspectPackage(key) => {
                services.detail_debounce = Some((key, Instant::now() + DETAIL_DEBOUNCE));
            }
            Effect::LoadAurCatalog { force_refresh } => {
                spawn_aur_catalog_load(services, force_refresh);
            }
            Effect::LoadFlatpakCatalog { force_refresh } => {
                spawn_flatpak_catalog_load(services, force_refresh);
            }
            Effect::LoadSnapCatalog { force_refresh } => {
                spawn_snap_catalog_load(services, force_refresh);
            }
            Effect::FetchPkgbuild { name, .. } => {
                spawn_pkgbuild_fetch(services, name);
            }
            Effect::SavePkgbuildBaseline { name, content } => {
                if let Err(err) = crate::ops::save_pkgbuild_baseline(
                    services.state_dir.as_deref(),
                    &name,
                    &content,
                ) {
                    let _ = update(
                        state,
                        Msg::StatusNotice(format!("Failed saving PKGBUILD baseline: {err}")),
                    );
                }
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
                if let Some(exec) = &services.active_exec
                    && let Err(err) = exec.ctrl.write_input(&bytes)
                {
                    tracing::warn!(error = %err, "PTY write_input failed");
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
    if services.tui_mode != TuiSourceMode::Official
        && state
            .parsed_query
            .free_text
            .iter()
            .all(|s| s.trim().is_empty())
        && (services.remote_search_debounce.is_some() || services.last_remote_query.is_some())
    {
        services.clear_remote_search_overlay(state);
    }
}

fn spawn_tui_cleanup(
    state: &mut AppState,
    services: &mut LoopServices,
    categories: Vec<rig_tui::CleanCategoryId>,
) {
    let backends = services.backends.clone();
    let app_paths = crate::paths::AppPaths {
        config_file: services.config_file.clone(),
        cache_file: services.cache_file.clone(),
        data_dir: services.data_dir.clone(),
        state_dir: services.state_dir.clone(),
        themes_dir: None,
        lock_file: None,
    };
    let distro = services.distro_id.clone();
    let cfg = services.cfg.clone();
    let no_color = state.theme.monochrome;
    let viewport = state.viewport;
    let tx = services.msg_tx.clone();
    let cancel = CancellationToken::new();

    // Inspect synchronously on a spawned task before choosing user-only vs PTY commands.
    let has_pty_cat = categories.iter().any(|c| {
        !matches!(
            c,
            rig_tui::CleanCategoryId::AurCache | rig_tui::CleanCategoryId::RigCache
        )
    });
    if !has_pty_cat {
        let state_dir = app_paths.state_dir.clone();
        tokio::spawn(async move {
            let inspection =
                crate::clean::inspect_cleanup(&backends, &app_paths, &distro, 3, &cancel).await;
            let (removed, freed, errs) =
                crate::clean::run_user_only_cleanup(&inspection, &categories);
            if removed > 0 || !errs.is_empty() {
                crate::ops::record_tx_history(
                    state_dir.as_deref(),
                    &crate::ops::HistoryEntry {
                        timestamp_secs: crate::ops::now_unix_secs(),
                        action: "clean".to_owned(),
                        packages: vec![format!("user-cache ({removed} items)")],
                        exit_code: Some(i32::from(!errs.is_empty())),
                        success: errs.is_empty(),
                    },
                );
            }
            let msg = if errs.is_empty() {
                format!(
                    "Cleaned {removed} item(s) ({}).",
                    rig_core::format_bytes_iec(rig_core::ByteSize(freed))
                )
            } else {
                format!(
                    "Cleaned {removed} item(s) with {} error(s): {}",
                    errs.len(),
                    errs[0]
                )
            };
            let _ = tx.send(Msg::StatusNotice(msg)).await;
        });
        return;
    }

    // For PTY-backed categories, inspect synchronously on the current runtime handle so we can
    // launch directly into rig's unified Exec modal.
    let inspection = tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(crate::clean::inspect_cleanup(
            &backends, &app_paths, &distro, 3, &cancel,
        ))
    });
    let user_cats: Vec<_> = categories
        .iter()
        .copied()
        .filter(|c| {
            matches!(
                c,
                rig_tui::CleanCategoryId::AurCache | rig_tui::CleanCategoryId::RigCache
            )
        })
        .collect();
    if !user_cats.is_empty() {
        let (removed, freed, errs) = crate::clean::run_user_only_cleanup(&inspection, &user_cats);
        if removed > 0 || !errs.is_empty() {
            crate::ops::record_tx_history(
                app_paths.state_dir.as_deref(),
                &crate::ops::HistoryEntry {
                    timestamp_secs: crate::ops::now_unix_secs(),
                    action: "clean".to_owned(),
                    packages: vec![format!("user-cache ({removed} items)")],
                    exit_code: Some(i32::from(!errs.is_empty())),
                    success: errs.is_empty(),
                },
            );
        }
        let note = if errs.is_empty() {
            format!(
                "Cleaned {removed} user cache item(s) ({}).",
                rig_core::format_bytes_iec(rig_core::ByteSize(freed))
            )
        } else {
            format!("User cache cleanup error: {}", errs[0])
        };
        let _ = update(state, Msg::StatusNotice(note));
    }

    let cmds = crate::clean::build_cleanup_commands(&backends, &inspection, &categories);
    let mut iter = cmds.into_iter();
    let Some((first_label, first_cmd)) = iter.next() else {
        return;
    };
    let (tcols, trows) = exec_term_inner_size(viewport);
    let (spec, _esc) = match wrap_command_with_privilege(
        &first_cmd,
        &cfg,
        None,
        cfg.general.scrollback_rows,
        no_color,
        (tcols, trows),
    ) {
        Ok(res) => res,
        Err(err) => {
            let _ = update(
                state,
                Msg::StatusNotice(format!("Failed preparing cleanup command: {err}")),
            );
            return;
        }
    };
    let remaining: VecDeque<PendingStep> = iter
        .map(|(_, cmd)| PendingStep {
            cmd,
            plan_slice: TxPlan::default(),
            pm_interactive: true,
            pty_interactive: true,
            is_apt_fifo: false,
        })
        .collect();
    spawn_raw_pty(
        state,
        services,
        spec,
        first_label,
        true,
        None,
        None,
        None,
        None,
        Some(("clean".to_owned(), vec![first_cmd.program.clone()])),
        remaining,
        None,
    );
}

fn spawn_add_custom_repo(
    state: &mut AppState,
    services: &mut LoopServices,
    planned: PlannedRepoCommand,
) {
    let bin = find_in_path(&planned.program).or_else(|| {
        if planned.program == "dnf5" {
            find_in_path("dnf")
        } else {
            None
        }
    });
    let Some(bin_path) = bin else {
        let hint = if planned.program == "add-apt-repository" {
            "add-apt-repository not found — install software-properties-common first.".to_owned()
        } else {
            format!("Required tool '{}' not found in PATH.", planned.program)
        };
        let _ = update(state, Msg::StatusNotice(hint));
        return;
    };

    let cmd = CommandSpec {
        program: bin_path.to_string_lossy().into_owned(),
        args: planned.args.clone(),
        env: vec![
            ("LC_ALL".to_owned(), "C".to_owned()),
            ("LANG".to_owned(), "C".to_owned()),
        ],
        needs_root: planned.needs_root,
    };
    let (tcols, trows) = exec_term_inner_size(state.viewport);
    let (spec, _esc) = match wrap_command_with_privilege(
        &cmd,
        &services.cfg,
        None,
        services.cfg.general.scrollback_rows,
        state.theme.monochrome,
        (tcols, trows),
    ) {
        Ok(res) => res,
        Err(err) => {
            let _ = update(
                state,
                Msg::StatusNotice(format!("Failed preparing repo command: {err}")),
            );
            return;
        }
    };
    let action_tag = if planned.refresh_target == RepoRefreshTarget::Flatpak {
        "add-repo-flatpak"
    } else {
        "add-repo"
    };
    spawn_raw_pty(
        state,
        services,
        spec,
        planned.display_line(),
        true,
        None,
        None,
        None,
        None,
        Some((action_tag.to_owned(), vec![planned.display_line()])),
        VecDeque::new(),
        None,
    );
}

fn resolve_icons_from_env(mode: rig_core::IconMode) -> rig_tui::IconSet {
    let term = std::env::var("TERM").ok();
    let lc_all = std::env::var("LC_ALL").ok();
    let lang = std::env::var("LANG").ok();
    detect_icon_mode(mode, term.as_deref(), lc_all.as_deref(), lang.as_deref())
}

fn apply_and_save_setting(
    state: &mut AppState,
    services: &mut LoopServices,
    change: SettingChange,
) {
    let save_res: Result<(), String> = match change {
        SettingChange::Color(mode) => {
            services.cfg.general.color = mode;
            let val = match mode {
                rig_core::ColorMode::Auto => "\"auto\"",
                rig_core::ColorMode::Always => "\"always\"",
                rig_core::ColorMode::Never => "\"never\"",
            };
            services
                .config_file
                .as_deref()
                .map_or(Ok(()), |p| save_general_setting(p, "color", val))
        }
        SettingChange::Icons(mode) => {
            services.cfg.general.icons = mode;
            let resolved = resolve_icons_from_env(mode);
            let _ = update(state, Msg::IconsResolved(resolved));
            let val = match mode {
                rig_core::IconMode::Auto => "\"auto\"",
                rig_core::IconMode::Ascii => "\"ascii\"",
                rig_core::IconMode::Unicode => "\"unicode\"",
                rig_core::IconMode::Nerd => "\"nerd\"",
            };
            services
                .config_file
                .as_deref()
                .map_or(Ok(()), |p| save_general_setting(p, "icons", val))
        }
        SettingChange::ReducedMotion(val) => {
            services.cfg.general.reduced_motion = val;
            services.config_file.as_deref().map_or(Ok(()), |p| {
                save_general_setting(p, "reduced_motion", if val { "true" } else { "false" })
            })
        }
        SettingChange::ShowTerminalPane(val) => {
            services.cfg.general.show_terminal_pane = val;
            services.config_file.as_deref().map_or(Ok(()), |p| {
                save_general_setting(p, "show_terminal_pane", if val { "true" } else { "false" })
            })
        }
        SettingChange::DefaultExecMode(mode) => {
            services.cfg.general.default_exec_mode = mode;
            let val = match mode {
                ExecMode::NonInteractive => "\"non-interactive\"",
                ExecMode::Interactive => "\"interactive\"",
            };
            services.config_file.as_deref().map_or(Ok(()), |p| {
                save_general_setting(p, "default_exec_mode", val)
            })
        }
        SettingChange::PrivilegeEscalator(mode) => {
            services.cfg.general.privilege_escalator = mode;
            let val = match mode {
                rig_core::EscalatorMode::Auto => "\"auto\"",
                rig_core::EscalatorMode::Sudo => "\"sudo\"",
                rig_core::EscalatorMode::Doas => "\"doas\"",
            };
            services.config_file.as_deref().map_or(Ok(()), |p| {
                save_general_setting(p, "privilege_escalator", val)
            })
        }
        SettingChange::SudoAskpassMode(mode) => {
            services.cfg.general.sudo_askpass_mode = mode;
            let val = match mode {
                AskpassMode::Pty => "\"pty\"",
                AskpassMode::Socket => "\"socket\"",
            };
            services.config_file.as_deref().map_or(Ok(()), |p| {
                save_general_setting(p, "sudo_askpass_mode", val)
            })
        }
        SettingChange::SudoLoop(val) => {
            services.cfg.general.sudo_loop = val;
            services.config_file.as_deref().map_or(Ok(()), |p| {
                save_general_setting(p, "sudo_loop", if val { "true" } else { "false" })
            })
        }
        SettingChange::AurFetchPolicy(policy) => {
            services.cfg.general.aur_fetch_policy = policy;
            let val = format!("\"{}\"", policy.as_str());
            services.config_file.as_deref().map_or(Ok(()), |p| {
                save_general_setting(p, "aur_fetch_policy", &val)
            })
        }
        SettingChange::AurEagerPreload(val) => {
            services.cfg.general.aur_eager_preload = val;
            services.config_file.as_deref().map_or(Ok(()), |p| {
                save_general_setting(p, "aur_eager_preload", if val { "true" } else { "false" })
            })
        }
        SettingChange::PkgbuildReview(val) => {
            services.cfg.general.pkgbuild_review = val;
            services.config_file.as_deref().map_or(Ok(()), |p| {
                save_general_setting(p, "pkgbuild_review", if val { "true" } else { "false" })
            })
        }
        SettingChange::IgnoreMissingAurHelper(val) => {
            services.cfg.general.ignore_missing_aur_helper = val;
            services.config_file.as_deref().map_or(Ok(()), |p| {
                save_general_setting(
                    p,
                    "ignore_missing_aur_helper",
                    if val { "true" } else { "false" },
                )
            })
        }
        SettingChange::FlatpakFetchPolicy(policy) => {
            services.cfg.general.flatpak_fetch_policy = policy;
            let val = format!("\"{}\"", policy.as_str());
            services.config_file.as_deref().map_or(Ok(()), |p| {
                save_general_setting(p, "flatpak_fetch_policy", &val)
            })
        }
        SettingChange::FlatpakDefaultScope(scope) => {
            services.cfg.general.flatpak_default_scope = scope;
            let val = format!("\"{}\"", scope.as_str());
            services.config_file.as_deref().map_or(Ok(()), |p| {
                save_general_setting(p, "flatpak_default_scope", &val)
            })
        }
        SettingChange::IgnoreMissingFlatpak(val) => {
            services.cfg.general.ignore_missing_flatpak = val;
            services.config_file.as_deref().map_or(Ok(()), |p| {
                save_general_setting(
                    p,
                    "ignore_missing_flatpak",
                    if val { "true" } else { "false" },
                )
            })
        }
        SettingChange::SnapFetchPolicy(policy) => {
            services.cfg.general.snap_fetch_policy = policy;
            let val = format!("\"{}\"", policy.as_str());
            services.config_file.as_deref().map_or(Ok(()), |p| {
                save_general_setting(p, "snap_fetch_policy", &val)
            })
        }
        SettingChange::CacheTtlHours(hours) => {
            let clamped = hours.clamp(1, 720);
            services.cfg.general.cache_ttl_hours = clamped;
            services.config_file.as_deref().map_or(Ok(()), |p| {
                save_general_setting(p, "cache_ttl_hours", &clamped.to_string())
            })
        }
        SettingChange::UpdateSchedule(schedule) => {
            services.cfg.updates.schedule = schedule.clone();
            let escaped = schedule.as_str().replace('\\', "\\\\").replace('"', "\\\"");
            let val = format!("\"{escaped}\"");
            services
                .config_file
                .as_deref()
                .map_or(Ok(()), |p| save_updates_setting(p, "schedule", &val))
        }
        SettingChange::UpdateGuidedChecklist(val) => {
            services.cfg.updates.guided_checklist = val;
            services.config_file.as_deref().map_or(Ok(()), |p| {
                save_updates_setting(p, "guided_checklist", if val { "true" } else { "false" })
            })
        }
        SettingChange::UpdateBackgroundWarmup(val) => {
            services.cfg.updates.background_warmup = val;
            services.config_file.as_deref().map_or(Ok(()), |p| {
                save_updates_setting(p, "background_warmup", if val { "true" } else { "false" })
            })
        }
        SettingChange::TerminalProgress(val) => {
            services.cfg.general.terminal_progress = val;
            services.config_file.as_deref().map_or(Ok(()), |p| {
                save_general_setting(p, "terminal_progress", if val { "true" } else { "false" })
            })
        }
        SettingChange::TerminalOsc52(val) => {
            services.cfg.general.terminal_osc52 = val;
            services.config_file.as_deref().map_or(Ok(()), |p| {
                save_general_setting(p, "terminal_osc52", if val { "true" } else { "false" })
            })
        }
        SettingChange::ScrollbackRows(rows) => {
            let clamped = rows.clamp(1_000, 50_000);
            services.cfg.general.scrollback_rows = clamped;
            services.config_file.as_deref().map_or(Ok(()), |p| {
                save_general_setting(p, "scrollback_rows", &clamped.to_string())
            })
        }
        SettingChange::SearchSmartCase(val) => {
            services.cfg.search.smart_case = val;
            services
                .search
                .set_search_config(services.cfg.search.clone());
            services.config_file.as_deref().map_or(Ok(()), |p| {
                save_search_setting(p, "smart_case", if val { "true" } else { "false" })
            })
        }
        SettingChange::SearchNormalizeLatin(val) => {
            services.cfg.search.normalize_latin = val;
            services
                .search
                .set_search_config(services.cfg.search.clone());
            services.config_file.as_deref().map_or(Ok(()), |p| {
                save_search_setting(p, "normalize_latin", if val { "true" } else { "false" })
            })
        }
    };
    if let Err(err) = save_res {
        let _ = update(
            state,
            Msg::StatusNotice(format!("Save setting failed: {err}")),
        );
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
        CrosstermEvent::Paste(text) => Some(Msg::Paste(text)),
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
        CtKeyCode::Insert => KeyCode::Insert,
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
