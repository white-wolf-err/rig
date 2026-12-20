use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use rig_core::config::ExecMode;
use rig_core::{
    AppliedChange, BackendId, Catalog, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind, PhaseStatus, PkgDetail, PkgKey, QueryAst, Tab, TermSnapshot, ThemeId, TxOp,
    TxPlan, TxRequest, parse_query,
};
use tui_input::InputRequest;
use zeroize::Zeroizing;

use crate::keymap::Action;
use crate::progress_view::exec_term_inner_size;
use crate::search::filter_indices_with_chip;
use crate::state::{
    AppState, ChipFilter, ConfirmModalState, ExecCompletion, ExecModalState, FocusPane, ModalState,
    PasswordBuffer, PasswordModalState, RemoveFilter,
};
use crate::view::{
    HitTarget, LayoutBreakpoint, confirm_max_scroll, detail_max_scroll, hit_test,
    point_in_detail_pane,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Key(KeyEvent),
    Mouse(MouseEvent),
    Resize(u16, u16),
    SwitchTab(Tab),
    CatalogLoading,
    SyncStarted(u64),
    CatalogLoaded(Box<Arc<Catalog>>),
    CatalogLoadedGen {
        generation: u64,
        catalog: Box<Arc<Catalog>>,
    },
    UpdatesRefreshed(BTreeMap<PkgKey, String>),
    BackendsUpdated(String),
    SearchResults {
        generation: u64,
        indices: Vec<usize>,
        highlights: BTreeMap<usize, Vec<u32>>,
        running: bool,
    },
    DetailLoaded {
        key: PkgKey,
        detail: Box<PkgDetail>,
    },
    TxPlanReady {
        request: TxRequest,
        plan: TxPlan,
        protected_targets: Vec<PkgKey>,
    },
    TxPlanFailed(String),
    RequestSudoPassword {
        plan: TxPlan,
        interactive: bool,
        error: Option<String>,
    },
    StatusNotice(String),
    SpinnerTick,
    ExecStarted {
        command_label: String,
        interactive: bool,
    },
    ExecTick {
        elapsed: Duration,
    },
    ExecProgress(rig_core::ProgressState),
    TermSnapshotReady(Arc<TermSnapshot>),
    ExecFinished {
        exit_code: Option<i32>,
        interrupted: bool,
        success: bool,
        tail_lines: Vec<String>,
        applied: Vec<AppliedChange>,
    },
    Quit,
}

#[derive(Clone, PartialEq, Eq)]
pub enum Effect {
    SaveTheme(ThemeId),
    QuerySearch {
        generation: u64,
        tab: Tab,
        chip: ChipFilter,
        query: String,
    },
    InspectPackage(PkgKey),
    RefreshCatalog,
    PlanTransaction(TxRequest),
    ExecutePlan {
        plan: TxPlan,
        interactive: bool,
    },
    SubmitSudoPassword {
        plan: TxPlan,
        interactive: bool,
        password: Zeroizing<String>,
    },
    TermWrite(Vec<u8>),
    TermResize {
        cols: u16,
        rows: u16,
    },
    TermScroll(usize),
    CancelExec,
    Exit,
}

impl fmt::Debug for Effect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SaveTheme(id) => f.debug_tuple("SaveTheme").field(id).finish(),
            Self::QuerySearch {
                generation,
                tab,
                chip,
                query,
            } => f
                .debug_struct("QuerySearch")
                .field("generation", generation)
                .field("tab", tab)
                .field("chip", chip)
                .field("query", query)
                .finish(),
            Self::InspectPackage(key) => f.debug_tuple("InspectPackage").field(key).finish(),
            Self::RefreshCatalog => f.write_str("RefreshCatalog"),
            Self::PlanTransaction(req) => f.debug_tuple("PlanTransaction").field(req).finish(),
            Self::ExecutePlan { plan, interactive } => f
                .debug_struct("ExecutePlan")
                .field("plan", plan)
                .field("interactive", interactive)
                .finish(),
            Self::SubmitSudoPassword {
                plan, interactive, ..
            } => f
                .debug_struct("SubmitSudoPassword")
                .field("plan", plan)
                .field("interactive", interactive)
                .field("password", &"[REDACTED]")
                .finish(),
            Self::TermWrite(bytes) => f.debug_tuple("TermWrite").field(bytes).finish(),
            Self::TermResize { cols, rows } => f
                .debug_struct("TermResize")
                .field("cols", cols)
                .field("rows", rows)
                .finish(),
            Self::TermScroll(off) => f.debug_tuple("TermScroll").field(off).finish(),
            Self::CancelExec => f.write_str("CancelExec"),
            Self::Exit => f.write_str("Exit"),
        }
    }
}

/// Pure TEA state transition function. Unit-testable with zero terminal or I/O dependencies.
pub fn update(state: &mut AppState, msg: Msg) -> Vec<Effect> {
    let mut effects = Vec::new();
    match msg {
        Msg::Resize(cols, rows) => {
            if state.viewport != (cols, rows) {
                state.viewport = (cols, rows);
                if LayoutBreakpoint::from_width(cols) == LayoutBreakpoint::Wide
                    && matches!(state.modal, Some(ModalState::DetailOverlay))
                {
                    state.modal = None;
                }
                let max_scroll = detail_max_scroll(state);
                if state.detail_scroll > max_scroll {
                    state.detail_scroll = max_scroll;
                }
                state.dirty = true;
                if state.has_running_exec() {
                    let (tcols, trows) = exec_term_inner_size(state.viewport);
                    effects.push(Effect::TermResize {
                        cols: tcols,
                        rows: trows,
                    });
                }
            }
        }
        Msg::SwitchTab(tab) => {
            switch_tab(state, tab, &mut effects);
        }
        Msg::CatalogLoading => {
            state.catalog_loading = true;
            state.dirty = true;
        }
        Msg::SyncStarted(generation) => {
            if generation >= state.sync_generation {
                state.sync_generation = generation;
                state.catalog_loading = true;
                state.dirty = true;
            }
        }
        Msg::CatalogLoaded(catalog) => {
            state.catalog_loading = false;
            if state.status_notice.as_deref() == Some("Refreshing package catalog...") {
                state.status_notice = None;
            }
            state.repo_counts = catalog.repo_counts.clone();
            state.catalog = *catalog;
            state.bump_catalog_id();
            state.recompute_counts();
            state.recompute_chips();
            state.recompute_queue_size();
            state.detail_cache.clear();
            state.detail_loading = None;
            state.detail_scroll = 0;
            refresh_filtered_view(state, &mut effects);
            state.dirty = true;
        }
        Msg::CatalogLoadedGen {
            generation,
            catalog,
        } => {
            // Ignore stale sync payloads arriving out of order (`RT-23`).
            if generation < state.sync_generation {
                return effects;
            }
            state.sync_generation = generation;
            state.catalog_loading = false;
            if state.status_notice.as_deref() == Some("Refreshing package catalog...") {
                state.status_notice = None;
            }
            state.repo_counts = catalog.repo_counts.clone();
            state.catalog = *catalog;
            state.bump_catalog_id();
            state.recompute_counts();
            state.recompute_chips();
            state.recompute_queue_size();
            state.detail_cache.clear();
            state.detail_loading = None;
            state.detail_scroll = 0;
            refresh_filtered_view(state, &mut effects);
            state.dirty = true;
        }
        Msg::UpdatesRefreshed(updates) => {
            let needs_change = state.catalog.packages.iter().any(|pkg| {
                if pkg.installed {
                    if let Some(new_ver) = updates.get(&pkg.key) {
                        !pkg.has_update
                            || pkg.version.as_str() != new_ver.as_str()
                            || pkg.installed_version.is_none()
                    } else {
                        pkg.has_update
                    }
                } else {
                    pkg.has_update
                }
            });
            if !needs_change {
                return effects;
            }
            let mut invalidated = Vec::new();
            let cat = Arc::make_mut(&mut state.catalog);
            for pkg in &mut cat.packages {
                if pkg.installed {
                    if let Some(new_ver) = updates.get(&pkg.key) {
                        let changed = !pkg.has_update
                            || pkg.version.as_str() != new_ver.as_str()
                            || pkg.installed_version.is_none();
                        if pkg.installed_version.is_none() {
                            pkg.installed_version = Some(pkg.version.clone());
                        }
                        pkg.version = new_ver.as_str().into();
                        pkg.has_update = true;
                        if changed {
                            invalidated.push(pkg.key.clone());
                        }
                    } else if pkg.has_update {
                        pkg.has_update = false;
                        if let Some(iv) = &pkg.installed_version {
                            pkg.version = iv.clone();
                        }
                        invalidated.push(pkg.key.clone());
                    }
                } else if pkg.has_update {
                    pkg.has_update = false;
                    invalidated.push(pkg.key.clone());
                }
            }
            for key in &invalidated {
                state.detail_cache.remove(key);
            }
            state.bump_catalog_id();
            state.recompute_counts();
            state.recompute_chips();
            state.recompute_queue_size();
            refresh_filtered_view(state, &mut effects);
            state.dirty = true;
        }
        Msg::BackendsUpdated(label) => {
            state.backends_label = label.into();
            state.dirty = true;
        }
        Msg::SearchResults {
            generation,
            indices,
            highlights,
            running,
        } => {
            if generation == state.search_generation {
                state.filtered = indices;
                state.match_highlights = highlights;
                state.search_running = running;
                clamp_selection_and_inspect(state, &mut effects);
                state.dirty = true;
            }
        }
        Msg::DetailLoaded { key, detail } => {
            if state.detail_loading.as_ref() == Some(&key) {
                state.detail_loading = None;
            }
            state.detail_cache.insert(key, *detail);
            state.dirty = true;
        }
        Msg::TxPlanReady {
            request,
            plan,
            protected_targets,
        } => {
            state.planning = false;
            state.status_notice = None;
            if plan.to_install.is_empty()
                && plan.to_upgrade.is_empty()
                && plan.to_remove.is_empty()
                && plan.conflicts.is_empty()
            {
                state.status_notice = Some("Nothing to apply for transaction.".to_owned());
                state.dirty = true;
                return effects;
            }
            state.modal = Some(ModalState::Confirm(Box::new(ConfirmModalState {
                request,
                plan,
                protected_targets,
                confirm_input: tui_input::Input::default(),
                scroll_offset: 0,
                default_interactive: state.default_exec_mode == ExecMode::Interactive,
            })));
            state.dirty = true;
        }
        Msg::TxPlanFailed(err) => {
            state.planning = false;
            state.status_notice = Some(err);
            state.dirty = true;
        }
        Msg::RequestSudoPassword {
            plan,
            interactive,
            error,
        } => {
            state.modal = Some(ModalState::Password(Box::new(PasswordModalState {
                prompt_title: "Administrator authentication required".to_owned(),
                error_banner: error,
                input: PasswordBuffer::new(),
                pending_plan: plan,
                pending_interactive: interactive,
            })));
            state.dirty = true;
        }
        Msg::StatusNotice(text) => {
            state.status_notice = Some(text);
            state.dirty = true;
        }
        Msg::SpinnerTick => {
            let busy =
                state.catalog_loading || state.search_running || state.detail_loading.is_some();
            if busy && !state.reduced_motion {
                state.spinner_frame = state.spinner_frame.wrapping_add(1);
                state.dirty = true;
            }
        }
        Msg::ExecStarted {
            command_label,
            interactive,
        } => {
            state.status_notice = None;
            let mut exec = ExecModalState::new(command_label, interactive);
            exec.term_expanded = state.show_terminal_pane || interactive;
            exec.origin_plan = state.last_exec_plan.clone();
            state.modal = Some(ModalState::Exec(Box::new(exec)));
            state.dirty = true;
        }
        Msg::ExecTick { elapsed } => {
            if let Some(ModalState::Exec(exec)) = &mut state.modal
                && exec.running
            {
                exec.progress.tick_elapsed(elapsed);
                if !state.reduced_motion {
                    exec.spinner_frame = exec.spinner_frame.wrapping_add(1);
                    state.spinner_frame = state.spinner_frame.wrapping_add(1);
                }
                state.dirty = true;
            }
        }
        Msg::ExecProgress(next_progress) => {
            if let Some(ModalState::Exec(exec)) = &mut state.modal
                && exec.running
            {
                let elapsed = exec.progress.elapsed;
                exec.progress = next_progress;
                exec.progress.tick_elapsed(elapsed);
                state.dirty = true;
            }
        }
        Msg::TermSnapshotReady(snap) => {
            if let Some(ModalState::Exec(exec)) = &mut state.modal {
                exec.term_snapshot = Some(snap);
                state.dirty = true;
            }
        }
        Msg::ExecFinished {
            exit_code,
            interrupted,
            success,
            tail_lines,
            applied,
        } => {
            if !applied.is_empty() {
                let changed = apply_typed_changes(&mut state.catalog, &applied);
                if !changed.is_empty() {
                    for key in &changed {
                        state.detail_cache.remove(key);
                    }
                    state.bump_catalog_id();
                    state.recompute_counts();
                    state.recompute_chips();
                    state.recompute_queue_size();
                }
            }
            if success {
                state.marked.clear();
                state.recompute_queue_size();
                effects.push(Effect::RefreshCatalog);
            }
            if let Some(ModalState::Exec(exec)) = &mut state.modal {
                exec.running = false;
                exec.interactive = false;
                exec.confirm_cancel = false;
                for phase in &mut exec.progress.phases {
                    if matches!(phase.status, PhaseStatus::Active(_)) {
                        phase.status = if success {
                            PhaseStatus::Done
                        } else {
                            PhaseStatus::Failed
                        };
                    }
                }
                let download_size = exec.origin_plan.as_ref().and_then(|p| p.download_size);
                let net_size_delta = exec
                    .origin_plan
                    .as_ref()
                    .and_then(|p| p.installed_size_delta);
                exec.completion = Some(ExecCompletion {
                    exit_code,
                    interrupted,
                    success,
                    tail_lines,
                    applied,
                    download_size,
                    net_size_delta,
                });
                state.dirty = true;
            }
        }
        Msg::Quit => {
            state.should_quit = true;
            state.dirty = true;
            effects.push(Effect::Exit);
        }
        Msg::Mouse(mouse) => handle_mouse_event(state, mouse, &mut effects),
        Msg::Key(key) => {
            if matches!(state.modal, Some(ModalState::Exec(_))) {
                handle_exec_modal_key(state, key, &mut effects);
                return effects;
            }
            if matches!(state.modal, Some(ModalState::Confirm(_))) {
                handle_confirm_modal_key(state, key, &mut effects);
                return effects;
            }
            if matches!(state.modal, Some(ModalState::Password(_))) {
                handle_password_modal_key(state, key, &mut effects);
                return effects;
            }
            if matches!(state.modal, Some(ModalState::DetailOverlay)) {
                handle_detail_overlay_key(state, key, &mut effects);
                return effects;
            }

            let in_search = state.focus == FocusPane::Search;
            let has_modal = state.modal.is_some();

            if let Some(action) = state.keymap.lookup_action(in_search, has_modal, &key) {
                apply_action(state, action, &mut effects);
            } else if in_search && !has_modal {
                handle_search_input(state, key, &mut effects);
            }
        }
    }
    effects
}

fn handle_mouse_event(state: &mut AppState, mouse: MouseEvent, effects: &mut Vec<Effect>) {
    match mouse.kind {
        MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
            let down = matches!(mouse.kind, MouseEventKind::ScrollDown);
            match &mut state.modal {
                Some(ModalState::Exec(exec)) => {
                    let max_scroll = exec.term_snapshot.as_ref().map_or(0, |s| s.scrollback_len);
                    let next = if down {
                        exec.scroll_offset.saturating_sub(3)
                    } else {
                        exec.scroll_offset.saturating_add(3).min(max_scroll)
                    };
                    if next != exec.scroll_offset {
                        exec.scroll_offset = next;
                        state.dirty = true;
                        effects.push(Effect::TermScroll(next));
                    }
                }
                Some(ModalState::DetailOverlay) => {
                    let delta = if down { 2 } else { -2 };
                    scroll_detail_by(state, delta);
                }
                Some(ModalState::Help | ModalState::Confirm(_) | ModalState::Password(_)) => {
                    // Never leak wheel events into the background list.
                }
                None => {
                    if point_in_detail_pane(state, mouse.column, mouse.row) {
                        let delta = if down { 2 } else { -2 };
                        scroll_detail_by(state, delta);
                    } else {
                        move_selection(state, if down { 1 } else { -1 }, effects);
                    }
                }
            }
        }
        MouseEventKind::Down(MouseButton::Left) => match hit_test(state, mouse.column, mouse.row) {
            HitTarget::Tab(tab) => switch_tab(state, tab, effects),
            HitTarget::Chip(idx) => {
                if let Some(chip) = state.available_chips.get(idx).cloned()
                    && state.active_chip != chip
                {
                    state.active_chip = chip;
                    sync_remove_filter_from_chip(state);
                    state.detail_scroll = 0;
                    refresh_filtered_view(state, effects);
                    state.dirty = true;
                }
            }
            HitTarget::Search => {
                state.focus = FocusPane::Search;
                state.dirty = true;
            }
            HitTarget::PackageRow(row_pos) => {
                state.focus = FocusPane::List;
                if state.selected_idx != Some(row_pos) && row_pos < state.filtered.len() {
                    state.selected_idx = Some(row_pos);
                    state.detail_scroll = 0;
                    state.dirty = true;
                    maybe_request_detail(state, effects);
                } else {
                    state.dirty = true;
                }
            }
            HitTarget::Detail | HitTarget::None => {}
        },
        MouseEventKind::Down(_) => {}
    }
}

fn scroll_detail_by(state: &mut AppState, delta: isize) {
    let max_scroll = detail_max_scroll(state);
    let next = if delta >= 0 {
        state
            .detail_scroll
            .saturating_add(delta as usize)
            .min(max_scroll)
    } else {
        state.detail_scroll.saturating_sub(delta.unsigned_abs())
    };
    if next != state.detail_scroll {
        state.detail_scroll = next;
        state.dirty = true;
    }
}

fn handle_detail_overlay_key(state: &mut AppState, key: KeyEvent, effects: &mut Vec<Effect>) {
    if key.modifiers.ctrl && matches!(key.code, KeyCode::Char('c')) {
        apply_action(state, Action::Quit, effects);
        return;
    }
    if let Some(action) = state.keymap.lookup_list_action(&key) {
        match action {
            Action::BackOut | Action::ToggleDetail => {
                state.modal = None;
                state.dirty = true;
                return;
            }
            Action::ToggleHelp => {
                state.modal = Some(ModalState::Help);
                state.dirty = true;
                return;
            }
            Action::CycleTheme => {
                apply_action(state, Action::CycleTheme, effects);
                return;
            }
            Action::MoveDown => {
                scroll_detail_by(state, 1);
                return;
            }
            Action::MoveUp => {
                scroll_detail_by(state, -1);
                return;
            }
            Action::ScrollDetailDown => {
                scroll_detail_by(state, 2);
                return;
            }
            Action::ScrollDetailUp => {
                scroll_detail_by(state, -2);
                return;
            }
            Action::HalfPageDown => {
                scroll_detail_by(state, 10);
                return;
            }
            Action::HalfPageUp => {
                scroll_detail_by(state, -10);
                return;
            }
            Action::GoTop => {
                if state.detail_scroll != 0 {
                    state.detail_scroll = 0;
                    state.dirty = true;
                }
                return;
            }
            Action::GoBottom => {
                let max_scroll = detail_max_scroll(state);
                if state.detail_scroll != max_scroll {
                    state.detail_scroll = max_scroll;
                    state.dirty = true;
                }
                return;
            }
            _ => {}
        }
    }

    // Always support hardware navigation keys even if the user remapped vim keys.
    match (key.code, key.modifiers) {
        (KeyCode::Esc, _) => {
            state.modal = None;
            state.dirty = true;
        }
        (KeyCode::Down, KeyModifiers::NONE) => scroll_detail_by(state, 1),
        (KeyCode::Up, KeyModifiers::NONE) => scroll_detail_by(state, -1),
        (KeyCode::PageDown, _) => scroll_detail_by(state, 10),
        (KeyCode::PageUp, _) => scroll_detail_by(state, -10),
        (KeyCode::Home, KeyModifiers::NONE) => {
            if state.detail_scroll != 0 {
                state.detail_scroll = 0;
                state.dirty = true;
            }
        }
        (KeyCode::End, KeyModifiers::NONE) => {
            let max_scroll = detail_max_scroll(state);
            if state.detail_scroll != max_scroll {
                state.detail_scroll = max_scroll;
                state.dirty = true;
            }
        }
        _ => {}
    }
}

fn sync_remove_filter_from_chip(state: &mut AppState) {
    if state.active_tab == Tab::Remove {
        state.remove_filter = match state.active_chip {
            ChipFilter::Explicit => RemoveFilter::Explicit,
            ChipFilter::Orphans => RemoveFilter::Orphans,
            ChipFilter::Foreign => RemoveFilter::Foreign,
            _ => RemoveFilter::All,
        };
    }
}

fn switch_tab(state: &mut AppState, tab: Tab, effects: &mut Vec<Effect>) {
    if state.active_tab != tab {
        state.active_tab = tab;
        state.active_chip = ChipFilter::All;
        state.remove_filter = RemoveFilter::All;
        state.detail_scroll = 0;
        state.recompute_chips();
        state.recompute_queue_size();
        refresh_filtered_view(state, effects);
        state.dirty = true;
    }
}

fn cycle_chip_filter(state: &mut AppState, delta: isize, effects: &mut Vec<Effect>) {
    if state.available_chips.len() <= 1 {
        return;
    }
    let len = state.available_chips.len() as isize;
    let cur = state
        .available_chips
        .iter()
        .position(|c| c == &state.active_chip)
        .unwrap_or(0) as isize;
    let next = (cur + delta).rem_euclid(len) as usize;
    state.active_chip = state.available_chips[next].clone();
    sync_remove_filter_from_chip(state);
    state.detail_scroll = 0;
    refresh_filtered_view(state, effects);
    state.dirty = true;
}

fn refresh_filtered_view(state: &mut AppState, effects: &mut Vec<Effect>) {
    state.search_generation = state.search_generation.saturating_add(1);
    if state.parsed_query.free_text.is_empty() {
        state.filtered = filter_indices_with_chip(
            &state.catalog,
            state.active_tab,
            &state.active_chip,
            &state.parsed_query,
        );
        state.match_highlights.clear();
        state.search_running = false;
        clamp_selection_and_inspect(state, effects);
    } else {
        state.search_running = true;
        effects.push(Effect::QuerySearch {
            generation: state.search_generation,
            tab: state.active_tab,
            chip: state.active_chip.clone(),
            query: state.search_input.value().to_owned(),
        });
    }
}

fn clamp_selection_and_inspect(state: &mut AppState, effects: &mut Vec<Effect>) {
    if state.filtered.is_empty() {
        state.selected_idx = None;
        state.detail_loading = None;
        return;
    }
    let next = state
        .selected_idx
        .map_or(0, |idx| idx.min(state.filtered.len() - 1));
    state.selected_idx = Some(next);
    maybe_request_detail(state, effects);
}

fn maybe_request_detail(state: &mut AppState, effects: &mut Vec<Effect>) {
    let Some((_, pkg)) = state.selected_package() else {
        state.detail_loading = None;
        return;
    };
    let key = pkg.key.clone();
    if state.detail_cache.contains_key(&key) {
        state.detail_loading = None;
        return;
    }
    if state.detail_loading.as_ref() != Some(&key) {
        state.detail_loading = Some(key.clone());
        effects.push(Effect::InspectPackage(key));
    }
}

fn apply_typed_changes(catalog: &mut Arc<Catalog>, applied: &[AppliedChange]) -> Vec<PkgKey> {
    let has_match = applied
        .iter()
        .any(|c| catalog.packages.iter().any(|p| p.key == c.key));
    if !has_match {
        return Vec::new();
    }
    let mut changed = Vec::new();
    let cat = Arc::make_mut(catalog);
    for change in applied {
        if let Some(pkg) = cat.packages.iter_mut().find(|p| p.key == change.key) {
            match change.op {
                TxOp::Install | TxOp::Upgrade | TxOp::Downgrade | TxOp::Reinstall => {
                    pkg.installed = true;
                    pkg.has_update = false;
                    if let Some(ver) = &change.new_ver {
                        pkg.installed_version = Some(ver.clone());
                    }
                }
                TxOp::Remove | TxOp::Purge => {
                    pkg.installed = false;
                    pkg.installed_version = None;
                    pkg.explicit = false;
                    pkg.orphan = false;
                }
            }
            changed.push(change.key.clone());
        }
    }
    changed
}

fn handle_confirm_modal_key(state: &mut AppState, key: KeyEvent, effects: &mut Vec<Effect>) {
    let max_scroll = match &state.modal {
        Some(ModalState::Confirm(confirm)) => confirm_max_scroll(state, confirm),
        _ => return,
    };
    let Some(ModalState::Confirm(confirm)) = &mut state.modal else {
        return;
    };

    if key.code == KeyCode::Esc {
        state.modal = None;
        state.dirty = true;
        return;
    }

    if key.code == KeyCode::Enter && key.modifiers == KeyModifiers::NONE {
        if confirm.can_confirm() {
            let plan = confirm.plan.clone();
            let interactive = confirm.default_interactive;
            state.last_exec_plan = Some(plan.clone());
            state.modal = None;
            state.dirty = true;
            effects.push(Effect::ExecutePlan { plan, interactive });
        } else {
            state.status_notice = Some(if !confirm.plan.conflicts.is_empty() {
                "Cannot confirm while unresolved conflicts exist.".to_owned()
            } else {
                "Type exact CONFIRM in uppercase to authorize protected package removal.".to_owned()
            });
            state.dirty = true;
        }
        return;
    }

    if key.code == KeyCode::Char('i')
        && key.modifiers == KeyModifiers::NONE
        && confirm.can_confirm()
    {
        let plan = confirm.plan.clone();
        state.last_exec_plan = Some(plan.clone());
        state.modal = None;
        state.dirty = true;
        effects.push(Effect::ExecutePlan {
            plan,
            interactive: true,
        });
        return;
    }

    let scroll_delta: Option<isize> = match (key.code, key.modifiers) {
        (KeyCode::Down, KeyModifiers::NONE) => Some(1),
        (KeyCode::Up, KeyModifiers::NONE) => Some(-1),
        (KeyCode::PageDown, _) => Some(8),
        (KeyCode::PageUp, _) => Some(-8),
        (KeyCode::Char('j'), KeyModifiers::NONE) if !confirm.requires_confirm_word() => Some(1),
        (KeyCode::Char('k'), KeyModifiers::NONE) if !confirm.requires_confirm_word() => Some(-1),
        (KeyCode::Char('g'), KeyModifiers::NONE) if !confirm.requires_confirm_word() => {
            if confirm.scroll_offset != 0 {
                confirm.scroll_offset = 0;
                state.dirty = true;
            }
            return;
        }
        (KeyCode::Char('G'), _) if !confirm.requires_confirm_word() => {
            if confirm.scroll_offset != max_scroll {
                confirm.scroll_offset = max_scroll;
                state.dirty = true;
            }
            return;
        }
        _ => None,
    };
    if let Some(delta) = scroll_delta {
        let next = if delta >= 0 {
            confirm
                .scroll_offset
                .saturating_add(delta as usize)
                .min(max_scroll)
        } else {
            confirm.scroll_offset.saturating_sub(delta.unsigned_abs())
        };
        if next != confirm.scroll_offset {
            confirm.scroll_offset = next;
            state.dirty = true;
        }
        return;
    }

    if confirm.requires_confirm_word()
        && let Some(req) = map_text_input_request(&key)
        && let Some(changed) = confirm.confirm_input.handle(req)
        && (changed.value || changed.cursor)
    {
        state.dirty = true;
    }
}

fn handle_password_modal_key(state: &mut AppState, key: KeyEvent, effects: &mut Vec<Effect>) {
    let Some(ModalState::Password(pw)) = &mut state.modal else {
        return;
    };

    if key.code == KeyCode::Esc {
        pw.input.reset();
        state.modal = None;
        state.status_notice = Some("Authentication cancelled.".to_owned());
        state.dirty = true;
        return;
    }

    if key.code == KeyCode::Enter && key.modifiers == KeyModifiers::NONE {
        let password = pw.input.take();
        let plan = pw.pending_plan.clone();
        let interactive = pw.pending_interactive;
        state.modal = None;
        state.dirty = true;
        effects.push(Effect::SubmitSudoPassword {
            plan,
            interactive,
            password,
        });
        return;
    }

    if let Some(req) = map_text_input_request(&key) {
        let prev_len = pw.input.char_count();
        let prev_cur = pw.input.cursor();
        match req {
            InputRequest::InsertChar(c) => pw.input.insert_char(c),
            InputRequest::DeletePrevChar => pw.input.delete_prev_char(),
            InputRequest::DeleteNextChar => pw.input.delete_next_char(),
            InputRequest::GoToPrevChar => pw.input.move_left(),
            InputRequest::GoToNextChar => pw.input.move_right(),
            InputRequest::GoToStart => pw.input.move_start(),
            InputRequest::GoToEnd => pw.input.move_end(),
            InputRequest::DeletePrevWord => pw.input.delete_prev_word(),
            InputRequest::DeleteFromStart => pw.input.delete_from_start(),
            _ => {}
        }
        if pw.input.char_count() != prev_len || pw.input.cursor() != prev_cur {
            state.dirty = true;
        }
    }
}

fn handle_exec_modal_key(state: &mut AppState, key: KeyEvent, effects: &mut Vec<Effect>) {
    let Some(ModalState::Exec(exec)) = &mut state.modal else {
        return;
    };

    if exec.running && exec.interactive {
        if key.modifiers == KeyModifiers::CTRL && matches!(key.code, KeyCode::Char(']')) {
            exec.interactive = false;
            state.dirty = true;
            return;
        }
        if let Some(bytes) = encode_key_for_pty(&key) {
            effects.push(Effect::TermWrite(bytes));
        }
        return;
    }

    // Inline double-confirm guard for cancelling an active transaction via `c`.
    if exec.running && exec.confirm_cancel {
        exec.confirm_cancel = false;
        state.dirty = true;
        if matches!(
            (key.code, key.modifiers),
            (KeyCode::Char('y' | 'Y' | 'c'), KeyModifiers::NONE)
                | (KeyCode::Char('c'), KeyModifiers::CTRL)
        ) {
            effects.push(Effect::CancelExec);
        }
        return;
    }

    match (key.code, key.modifiers) {
        (KeyCode::Char('t'), KeyModifiers::NONE) => {
            exec.term_expanded = !exec.term_expanded;
            exec.full_log_view = false;
            state.dirty = true;
        }
        (KeyCode::Char('l'), KeyModifiers::NONE) if !exec.running => {
            if exec.full_log_view && exec.term_expanded {
                exec.full_log_view = false;
                exec.term_expanded = false;
                exec.scroll_offset = 0;
                state.dirty = true;
                effects.push(Effect::TermScroll(0));
            } else {
                let top = exec.term_snapshot.as_ref().map_or(0, |s| s.scrollback_len);
                exec.full_log_view = true;
                exec.term_expanded = true;
                exec.scroll_offset = top;
                state.dirty = true;
                effects.push(Effect::TermScroll(top));
            }
        }
        (KeyCode::Char('i'), KeyModifiers::NONE) if exec.running => {
            exec.interactive = true;
            exec.term_expanded = true;
            state.dirty = true;
        }
        (KeyCode::Char('r'), KeyModifiers::NONE)
            if !exec.running && exec.completion.as_ref().is_some_and(|c| !c.success) =>
        {
            if let Some(plan) = exec.origin_plan.clone() {
                state.modal = None;
                state.dirty = true;
                effects.push(Effect::ExecutePlan {
                    plan,
                    interactive: true,
                });
            }
        }
        (KeyCode::PageUp, _) => {
            let max_scroll = exec.term_snapshot.as_ref().map_or(0, |s| s.scrollback_len);
            let next = exec.scroll_offset.saturating_add(5).min(max_scroll);
            if next != exec.scroll_offset {
                exec.scroll_offset = next;
                state.dirty = true;
                effects.push(Effect::TermScroll(next));
            }
        }
        (KeyCode::PageDown, _) => {
            let next = exec.scroll_offset.saturating_sub(5);
            if next != exec.scroll_offset {
                exec.scroll_offset = next;
                state.dirty = true;
                effects.push(Effect::TermScroll(next));
            }
        }
        (KeyCode::Char('c'), KeyModifiers::NONE) if exec.running => {
            exec.confirm_cancel = true;
            state.dirty = true;
        }
        (KeyCode::Char('c'), KeyModifiers::CTRL) if exec.running => {
            effects.push(Effect::CancelExec);
        }
        (KeyCode::Esc | KeyCode::Enter, KeyModifiers::NONE) if !exec.running => {
            state.modal = None;
            state.dirty = true;
        }
        _ => {}
    }
}

fn encode_key_for_pty(key: &KeyEvent) -> Option<Vec<u8>> {
    if key.modifiers.ctrl
        && let KeyCode::Char(c) = key.code
    {
        let byte = (c.to_ascii_lowercase() as u8) & 0x1f;
        return Some(vec![byte]);
    }
    match key.code {
        KeyCode::Char(c) => {
            let mut buf = [0u8; 4];
            let s = c.encode_utf8(&mut buf);
            Some(s.as_bytes().to_vec())
        }
        KeyCode::Enter => Some(b"\r".to_vec()),
        KeyCode::Backspace => Some(b"\x7f".to_vec()),
        KeyCode::Tab => Some(b"\t".to_vec()),
        KeyCode::Esc => Some(b"\x1b".to_vec()),
        KeyCode::Up => Some(b"\x1b[A".to_vec()),
        KeyCode::Down => Some(b"\x1b[B".to_vec()),
        KeyCode::Right => Some(b"\x1b[C".to_vec()),
        KeyCode::Left => Some(b"\x1b[D".to_vec()),
        KeyCode::Home => Some(b"\x1b[H".to_vec()),
        KeyCode::End => Some(b"\x1b[F".to_vec()),
        KeyCode::Delete => Some(b"\x1b[3~".to_vec()),
        _ => None,
    }
}

fn apply_action(state: &mut AppState, action: Action, effects: &mut Vec<Effect>) {
    match action {
        Action::MoveDown => move_selection(state, 1, effects),
        Action::MoveUp => move_selection(state, -1, effects),
        Action::PrevFilter => cycle_chip_filter(state, -1, effects),
        Action::NextFilter => cycle_chip_filter(state, 1, effects),
        Action::ScrollDetailDown => {
            scroll_detail_by(state, 2);
        }
        Action::ScrollDetailUp => {
            scroll_detail_by(state, -2);
        }
        Action::HalfPageDown => move_selection(state, 10, effects),
        Action::HalfPageUp => move_selection(state, -10, effects),
        Action::GoTop => {
            if !state.filtered.is_empty() && state.selected_idx != Some(0) {
                state.selected_idx = Some(0);
                state.detail_scroll = 0;
                state.dirty = true;
                maybe_request_detail(state, effects);
            }
        }
        Action::GoBottom => {
            if let Some(last) = state.filtered.len().checked_sub(1)
                && state.selected_idx != Some(last)
            {
                state.selected_idx = Some(last);
                state.detail_scroll = 0;
                state.dirty = true;
                maybe_request_detail(state, effects);
            }
        }
        Action::NextTab => switch_tab(state, state.active_tab.next(), effects),
        Action::PrevTab => switch_tab(state, state.active_tab.prev(), effects),
        Action::SwitchTab(tab) => switch_tab(state, tab, effects),
        Action::FocusSearch => {
            state.focus = FocusPane::Search;
            state.dirty = true;
        }
        Action::ToggleDetail => {
            if LayoutBreakpoint::from_width(state.viewport.0) == LayoutBreakpoint::Wide {
                if matches!(state.modal, Some(ModalState::DetailOverlay)) {
                    state.modal = None;
                } else {
                    state.status_notice =
                        Some("Package Info pane is already visible on wide screens.".to_owned());
                }
                state.dirty = true;
                return;
            }
            state.modal = match state.modal {
                Some(ModalState::DetailOverlay) => None,
                _ => Some(ModalState::DetailOverlay),
            };
            state.dirty = true;
        }
        Action::ToggleHelp => {
            state.modal = match state.modal {
                Some(ModalState::Help) => None,
                _ => Some(ModalState::Help),
            };
            state.dirty = true;
        }
        Action::CycleTheme => {
            state.cycle_theme();
            state.status_notice = Some(format!("Theme: {}", state.theme.display_name));
            state.dirty = true;
            effects.push(Effect::SaveTheme(ThemeId::parse(&state.theme.id)));
        }
        Action::ToggleReducedMotion => {
            state.reduced_motion = !state.reduced_motion;
            state.status_notice = Some(if state.reduced_motion {
                "Reduced motion enabled".to_owned()
            } else {
                "Reduced motion disabled".to_owned()
            });
            state.dirty = true;
        }
        Action::ToggleMark => {
            if let Some((_, pkg)) = state.selected_package() {
                let key = pkg.key.clone();
                if !state.marked.remove(&key) {
                    state.marked.insert(key);
                }
                state.recompute_queue_size();
                state.dirty = true;
            }
        }
        Action::RefreshCatalog => {
            state.catalog_loading = true;
            state.status_notice = Some("Refreshing package catalog...".to_owned());
            state.dirty = true;
            effects.push(Effect::RefreshCatalog);
        }
        Action::CycleRemoveFilter => {
            if state.active_tab != Tab::Remove {
                state.active_tab = Tab::Remove;
                state.active_chip = ChipFilter::All;
                state.remove_filter = RemoveFilter::All;
                state.recompute_chips();
                state.recompute_queue_size();
            }
            // Cycle strictly through visible state chips so `active_chip` and chip bar never desync.
            let visible_filters: Vec<RemoveFilter> = RemoveFilter::ALL
                .into_iter()
                .filter(|rf| {
                    let chip = match rf {
                        RemoveFilter::All => ChipFilter::All,
                        RemoveFilter::Explicit => ChipFilter::Explicit,
                        RemoveFilter::Orphans => ChipFilter::Orphans,
                        RemoveFilter::Foreign => ChipFilter::Foreign,
                    };
                    state.available_chips.contains(&chip)
                })
                .collect();
            let cur_pos = visible_filters
                .iter()
                .position(|&rf| rf == state.remove_filter)
                .unwrap_or(0);
            let next_filter = if visible_filters.is_empty() {
                RemoveFilter::All
            } else {
                visible_filters[(cur_pos + 1) % visible_filters.len()]
            };
            state.remove_filter = next_filter;
            state.active_chip = match state.remove_filter {
                RemoveFilter::All => ChipFilter::All,
                RemoveFilter::Explicit => ChipFilter::Explicit,
                RemoveFilter::Orphans => ChipFilter::Orphans,
                RemoveFilter::Foreign => ChipFilter::Foreign,
            };
            state.detail_scroll = 0;
            state.status_notice = Some(format!("Remove filter: {}", state.remove_filter.label()));
            refresh_filtered_view(state, effects);
            state.dirty = true;
        }
        Action::SystemUpgrade => {
            if state.catalog.packages.is_empty() {
                state.status_notice =
                    Some("No packages loaded yet — wait for sync or press r.".to_owned());
                state.dirty = true;
                return;
            }
            state.planning = true;
            state.status_notice = Some("Planning full system upgrade...".to_owned());
            state.dirty = true;
            effects.push(Effect::PlanTransaction(TxRequest {
                install: Vec::new(),
                remove: Vec::new(),
                upgrade: true,
            }));
        }
        Action::PrimaryAction => {
            if state.catalog.packages.is_empty() {
                state.status_notice =
                    Some("No packages loaded yet — wait for sync or press r.".to_owned());
                state.dirty = true;
                return;
            }
            let targets: Vec<PkgKey> = if !state.marked.is_empty() {
                state.marked.iter().cloned().collect()
            } else if let Some((_, pkg)) = state.selected_package() {
                vec![pkg.key.clone()]
            } else {
                Vec::new()
            };

            let mut keep_notice = false;
            let req = match state.active_tab {
                Tab::Install => {
                    if targets.is_empty() {
                        state.status_notice = Some("No package selected.".to_owned());
                        state.dirty = true;
                        return;
                    }
                    TxRequest {
                        install: targets,
                        remove: Vec::new(),
                        upgrade: false,
                    }
                }
                Tab::Remove => {
                    if targets.is_empty() {
                        state.status_notice = Some("No installed package selected.".to_owned());
                        state.dirty = true;
                        return;
                    }
                    TxRequest {
                        install: Vec::new(),
                        remove: targets,
                        upgrade: false,
                    }
                }
                Tab::Updates => {
                    if state.marked.is_empty() {
                        TxRequest {
                            install: Vec::new(),
                            remove: Vec::new(),
                            upgrade: true,
                        }
                    } else if state.marked.iter().any(|k| k.backend == BackendId::Arch) {
                        state.status_notice = Some(
                            "Arch prohibits partial upgrades — planning full system upgrade (-Syu)."
                                .to_owned(),
                        );
                        keep_notice = true;
                        TxRequest {
                            install: Vec::new(),
                            remove: Vec::new(),
                            upgrade: true,
                        }
                    } else {
                        // APT/DNF (and other backends allowing selective upgrades) update the marked set.
                        TxRequest {
                            install: targets,
                            remove: Vec::new(),
                            upgrade: false,
                        }
                    }
                }
            };

            state.planning = true;
            if !keep_notice {
                state.status_notice = Some("Computing dry-run transaction plan...".to_owned());
            }
            state.dirty = true;
            effects.push(Effect::PlanTransaction(req));
        }
        Action::BackOut => {
            if state.modal.is_some() {
                state.modal = None;
                state.dirty = true;
            } else if state.focus == FocusPane::Search {
                state.focus = FocusPane::List;
                state.dirty = true;
            } else if !state.search_input.value().is_empty() {
                state.search_input.reset();
                state.parsed_query = QueryAst::default();
                refresh_filtered_view(state, effects);
                state.dirty = true;
            } else if !state.marked.is_empty() {
                state.marked.clear();
                state.recompute_queue_size();
                state.dirty = true;
            }
        }
        Action::Quit => {
            state.should_quit = true;
            state.dirty = true;
            effects.push(Effect::Exit);
        }
    }
}

fn move_selection(state: &mut AppState, delta: isize, effects: &mut Vec<Effect>) {
    let len = state.filtered.len();
    if len == 0 {
        return;
    }
    let current = state.selected_idx.unwrap_or(0) as isize;
    let next = (current + delta).clamp(0, (len - 1) as isize) as usize;
    if state.selected_idx != Some(next) {
        state.selected_idx = Some(next);
        state.detail_scroll = 0;
        state.dirty = true;
        maybe_request_detail(state, effects);
    }
}

fn handle_search_input(state: &mut AppState, key: KeyEvent, effects: &mut Vec<Effect>) {
    if let Some(req) = map_text_input_request(&key)
        && let Some(changed) = state.search_input.handle(req)
    {
        if changed.value {
            state.parsed_query = parse_query(state.search_input.value());
            refresh_filtered_view(state, effects);
        }
        if changed.value || changed.cursor {
            state.dirty = true;
        }
    }
}

fn map_text_input_request(key: &KeyEvent) -> Option<InputRequest> {
    match (key.code, key.modifiers) {
        (KeyCode::Char(c), KeyModifiers::NONE | KeyModifiers::SHIFT) => {
            Some(InputRequest::InsertChar(c))
        }
        (KeyCode::Backspace, KeyModifiers::NONE) => Some(InputRequest::DeletePrevChar),
        (KeyCode::Delete, KeyModifiers::NONE) => Some(InputRequest::DeleteNextChar),
        (KeyCode::Left, KeyModifiers::NONE) => Some(InputRequest::GoToPrevChar),
        (KeyCode::Right, KeyModifiers::NONE) => Some(InputRequest::GoToNextChar),
        (KeyCode::Home, KeyModifiers::NONE) | (KeyCode::Char('a'), KeyModifiers::CTRL) => {
            Some(InputRequest::GoToStart)
        }
        (KeyCode::End, KeyModifiers::NONE) | (KeyCode::Char('e'), KeyModifiers::CTRL) => {
            Some(InputRequest::GoToEnd)
        }
        (KeyCode::Char('w'), KeyModifiers::CTRL) | (KeyCode::Backspace, KeyModifiers::CTRL) => {
            Some(InputRequest::DeletePrevWord)
        }
        (KeyCode::Char('u'), KeyModifiers::CTRL) => Some(InputRequest::DeleteFromStart),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use rig_core::{BackendId, ColorMode, IconMode, Package, PkgKey, PkgScope, ThemeId};

    use super::*;
    use crate::theme::{ColorDepth, detect_icon_mode, resolve_theme};

    fn test_state() -> AppState {
        let theme = resolve_theme(&ThemeId::TokyoNight, ColorDepth::Truecolor);
        let icons = detect_icon_mode(
            IconMode::Unicode,
            Some("xterm-256color"),
            Some("C.UTF-8"),
            None,
        );
        let mut state = AppState::new(
            "cachyos",
            "0 backends",
            theme,
            ColorDepth::Truecolor,
            icons,
            false,
        );
        let _ = ColorMode::Auto;
        state.dirty = false;
        state
    }

    #[test]
    fn esc_backs_out_innermost_layer_and_never_quits() {
        let mut state = test_state();
        update(&mut state, Msg::Key(KeyEvent::ch('?')));
        assert_eq!(state.modal, Some(ModalState::Help));

        update(&mut state, Msg::Key(KeyEvent::ch('/')));
        update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Esc)));
        assert_eq!(state.modal, None);
        assert!(!state.should_quit);

        update(&mut state, Msg::Key(KeyEvent::ch('/')));
        assert_eq!(state.focus, FocusPane::Search);
        update(&mut state, Msg::Key(KeyEvent::ch('r')));
        update(&mut state, Msg::Key(KeyEvent::ch('g')));
        assert_eq!(state.search_input.value(), "rg");

        update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Esc)));
        assert_eq!(state.focus, FocusPane::List);
        assert_eq!(state.search_input.value(), "rg");

        update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Esc)));
        assert_eq!(state.search_input.value(), "");

        let effects = update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Esc)));
        assert!(effects.is_empty());
        assert!(!state.should_quit);
    }

    #[test]
    fn tabs_cycle_and_q_quits_only_from_top_level() {
        let mut state = test_state();
        assert_eq!(state.active_tab, Tab::Install);
        update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Tab)));
        assert_eq!(state.active_tab, Tab::Remove);
        update(&mut state, Msg::Key(KeyEvent::ch('3')));
        assert_eq!(state.active_tab, Tab::Updates);

        update(&mut state, Msg::Key(KeyEvent::ch('/')));
        update(&mut state, Msg::Key(KeyEvent::ch('q')));
        assert!(!state.should_quit);
        assert_eq!(state.search_input.value(), "q");

        update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Esc)));
        let effects = update(&mut state, Msg::Key(KeyEvent::ch('q')));
        assert!(state.should_quit);
        assert_eq!(effects, vec![Effect::Exit]);
    }

    #[test]
    fn rt26_typed_applied_changes_reconcile_catalog_directly() {
        let mut state = test_state();
        let key = PkgKey::new(BackendId::Arch, "extra", PkgScope::System, "pkg-alpha");
        let cat = Catalog {
            distro_id: "cachyos".into(),
            packages: vec![Package {
                key: key.clone(),
                version: "2.0.0-1".into(),
                installed_version: None,
                desc: "test entry".into(),
                installed_size: None,
                download_size: None,
                installed: false,
                explicit: false,
                orphan: false,
                foreign: false,
                has_update: false,
            }],
            repo_counts: Vec::new(),
        };
        update(&mut state, Msg::CatalogLoaded(Box::new(Arc::new(cat))));
        update(
            &mut state,
            Msg::ExecStarted {
                command_label: "test-tx".into(),
                interactive: false,
            },
        );
        update(
            &mut state,
            Msg::ExecFinished {
                exit_code: Some(0),
                interrupted: false,
                success: true,
                tail_lines: Vec::new(),
                applied: vec![AppliedChange {
                    op: TxOp::Install,
                    key,
                    old_ver: None,
                    new_ver: Some("2.0.0-1".into()),
                }],
            },
        );
        assert!(state.catalog.packages[0].installed);
        assert_eq!(
            state.catalog.packages[0].installed_version.as_deref(),
            Some("2.0.0-1")
        );
    }

    #[test]
    fn rt08_exec_tick_never_fabricates_determinate_progress() {
        let mut state = test_state();
        update(
            &mut state,
            Msg::ExecStarted {
                command_label: "stalled-cmd".into(),
                interactive: false,
            },
        );
        update(
            &mut state,
            Msg::ExecTick {
                elapsed: Duration::from_secs(60),
            },
        );
        let Some(ModalState::Exec(exec)) = &state.modal else {
            panic!("expected Exec modal");
        };
        assert_eq!(exec.progress.elapsed, Duration::from_secs(60));
        assert_eq!(exec.progress.finished_pkgs, 0);
        assert!(matches!(
            &exec.progress.phases[0].status,
            PhaseStatus::Active(rig_core::ProgressSignal::Indeterminate { .. })
        ));
    }

    #[test]
    fn protected_package_removal_requires_exact_confirm_word() {
        let mut state = test_state();
        let linux_key = PkgKey::new(BackendId::Arch, "core", PkgScope::System, "linux");
        let plan = TxPlan {
            to_remove: vec![linux_key.clone()],
            ..TxPlan::default()
        };
        update(
            &mut state,
            Msg::TxPlanReady {
                request: TxRequest {
                    install: Vec::new(),
                    remove: vec![linux_key.clone()],
                    upgrade: false,
                },
                plan: plan.clone(),
                protected_targets: vec![linux_key],
            },
        );
        // Pressing Enter before typing CONFIRM must NOT emit ExecutePlan!
        let effects = update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Enter)));
        assert!(effects.is_empty());

        for ch in "CONFIR".chars() {
            let eff = update(&mut state, Msg::Key(KeyEvent::ch(ch)));
            assert!(eff.is_empty());
        }
        let eff = update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Enter)));
        assert!(eff.is_empty());

        update(&mut state, Msg::Key(KeyEvent::ch('M')));
        let eff = update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Enter)));
        assert_eq!(
            eff,
            vec![Effect::ExecutePlan {
                plan,
                interactive: false,
            }]
        );
        assert!(state.modal.is_none());
    }

    #[test]
    fn updates_refreshed_updates_target_version_and_counts() {
        let mut state = test_state();
        let key = PkgKey::new(BackendId::Arch, "core", PkgScope::System, "curl");
        let alt_key = PkgKey::new(BackendId::Apt, "main", PkgScope::System, "curl");
        let cat = Catalog {
            distro_id: "cachyos".into(),
            packages: vec![
                Package {
                    key: key.clone(),
                    version: "8.10.0-1".into(),
                    installed_version: Some("8.10.0-1".into()),
                    desc: "URL transfer tool".into(),
                    installed_size: Some(rig_core::ByteSize(1_048_576)),
                    download_size: None,
                    installed: true,
                    explicit: true,
                    orphan: false,
                    foreign: false,
                    has_update: false,
                },
                Package {
                    key: alt_key.clone(),
                    version: "8.10.0-1".into(),
                    installed_version: Some("8.10.0-1".into()),
                    desc: "URL transfer tool (apt)".into(),
                    installed_size: Some(rig_core::ByteSize(1_048_576)),
                    download_size: None,
                    installed: true,
                    explicit: true,
                    orphan: false,
                    foreign: false,
                    has_update: false,
                },
            ],
            repo_counts: Vec::new(),
        };
        update(&mut state, Msg::CatalogLoaded(Box::new(Arc::new(cat))));
        let id_after_load = state.catalog_id;
        assert_eq!(state.counts.updates, 0);

        state.detail_cache.insert(key.clone(), PkgDetail::default());
        let mut updates = BTreeMap::new();
        updates.insert(key.clone(), "8.11.0-1".to_owned());
        update(&mut state, Msg::UpdatesRefreshed(updates.clone()));

        assert_eq!(state.counts.updates, 1);
        assert!(state.catalog.packages[0].has_update);
        assert!(!state.catalog.packages[1].has_update); // canonical PkgKey isolation
        assert_eq!(
            state.catalog.packages[0].installed_version.as_deref(),
            Some("8.10.0-1")
        );
        assert_eq!(state.catalog.packages[0].version.as_str(), "8.11.0-1");
        assert!(!state.detail_cache.contains_key(&key)); // invalidated
        assert!(state.catalog_id > id_after_load);

        // Repeating identical updates is a no-op (no catalog_id bump or Arc::make_mut clone).
        let id_before_noop = state.catalog_id;
        let ptr_before = Arc::as_ptr(&state.catalog);
        update(&mut state, Msg::UpdatesRefreshed(updates));
        assert_eq!(state.catalog_id, id_before_noop);
        assert_eq!(Arc::as_ptr(&state.catalog), ptr_before);

        // Removing key from authoritative map resets stale has_update back to false.
        update(&mut state, Msg::UpdatesRefreshed(BTreeMap::new()));
        assert_eq!(state.counts.updates, 0);
        assert!(!state.catalog.packages[0].has_update);
        assert_eq!(state.catalog.packages[0].version.as_str(), "8.10.0-1");
    }

    #[test]
    fn rt23_stale_sync_generation_is_ignored() {
        let mut state = test_state();
        let make_cat = |pkg_name: &str| {
            Arc::new(Catalog {
                distro_id: "cachyos".into(),
                packages: vec![Package {
                    key: PkgKey::new(BackendId::Arch, "core", PkgScope::System, pkg_name),
                    version: "1.0.0-1".into(),
                    installed_version: None,
                    desc: String::new().into(),
                    installed_size: None,
                    download_size: None,
                    installed: false,
                    explicit: false,
                    orphan: false,
                    foreign: false,
                    has_update: false,
                }],
                repo_counts: Vec::new(),
            })
        };

        update(&mut state, Msg::SyncStarted(1));
        update(&mut state, Msg::SyncStarted(2));
        update(
            &mut state,
            Msg::CatalogLoadedGen {
                generation: 2,
                catalog: Box::new(make_cat("gen2-pkg")),
            },
        );
        update(
            &mut state,
            Msg::CatalogLoadedGen {
                generation: 1,
                catalog: Box::new(make_cat("stale-gen1-pkg")),
            },
        );
        assert_eq!(state.catalog.packages[0].key.name, "gen2-pkg");
    }

    #[test]
    fn password_modal_clears_secret_buffer_on_submit_and_esc() {
        let mut state = test_state();
        let plan = TxPlan::default();
        update(
            &mut state,
            Msg::RequestSudoPassword {
                plan: plan.clone(),
                interactive: false,
                error: None,
            },
        );
        for ch in "hunter2".chars() {
            update(&mut state, Msg::Key(KeyEvent::ch(ch)));
        }
        let debug_str = format!("{:?}", state.modal);
        assert!(!debug_str.contains("hunter2"));

        let effects = update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Enter)));
        assert_eq!(
            effects,
            vec![Effect::SubmitSudoPassword {
                plan: plan.clone(),
                interactive: false,
                password: Zeroizing::new("hunter2".to_owned()),
            }]
        );
        let eff_dbg = format!("{effects:?}");
        assert!(!eff_dbg.contains("hunter2"));
        assert!(state.modal.is_none());

        // Also test Esc reset + cursor editing.
        update(
            &mut state,
            Msg::RequestSudoPassword {
                plan,
                interactive: false,
                error: None,
            },
        );
        for ch in "abcd".chars() {
            update(&mut state, Msg::Key(KeyEvent::ch(ch)));
        }
        update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Left)));
        update(&mut state, Msg::Key(KeyEvent::ch('X')));
        update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Backspace)));
        update(&mut state, Msg::Key(KeyEvent::key(KeyCode::End)));
        if let Some(ModalState::Password(pw)) = &state.modal {
            assert_eq!(pw.input.expose_for_test(), "abcd");
        } else {
            panic!("expected password modal");
        }
        let esc_eff = update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Esc)));
        assert!(esc_eff.is_empty());
        assert!(state.modal.is_none());
    }

    #[test]
    fn detail_overlay_wide_guard_and_medium_scrolling() {
        let mut state = test_state();
        state.viewport = (120, 40);
        let detail = PkgDetail {
            depends: (0..40).map(|i| format!("dep-{i}").into()).collect(),
            optional_deps: (0..20)
                .map(|i| format!("opt-{i}: optional feature {i}").into())
                .collect(),
            ..Default::default()
        };
        let key = PkgKey::new(BackendId::Arch, "core", PkgScope::System, "bigpkg");
        let cat = Catalog {
            distro_id: "arch".into(),
            packages: vec![Package {
                key: key.clone(),
                version: "1.0.0-1".into(),
                installed_version: Some("1.0.0-1".into()),
                desc: "A package with lots of metadata and dependencies".into(),
                installed_size: Some(rig_core::ByteSize(1024)),
                download_size: Some(rig_core::ByteSize(512)),
                installed: true,
                explicit: true,
                orphan: false,
                foreign: false,
                has_update: false,
            }],
            repo_counts: Vec::new(),
        };
        update(&mut state, Msg::CatalogLoaded(Box::new(Arc::new(cat))));
        update(
            &mut state,
            Msg::DetailLoaded {
                key,
                detail: Box::new(detail),
            },
        );

        // Wide viewport: NEVER enter invisible blocking DetailOverlay!
        update(&mut state, Msg::Key(KeyEvent::ch('d')));
        assert_eq!(state.modal, None);
        assert!(
            state
                .status_notice
                .as_deref()
                .is_some_and(|n| n.contains("wide"))
        );

        // Medium viewport: opens DetailOverlay and j/k/J/K/PgDn/PgUp/g/G scroll it cleanly.
        update(&mut state, Msg::Resize(96, 26));
        update(&mut state, Msg::Key(KeyEvent::ch('d')));
        assert_eq!(state.modal, Some(ModalState::DetailOverlay));

        update(&mut state, Msg::Key(KeyEvent::ch('j')));
        assert_eq!(state.detail_scroll, 1);
        update(&mut state, Msg::Key(KeyEvent::ch('J')));
        assert_eq!(state.detail_scroll, 3);
        update(&mut state, Msg::Key(KeyEvent::ch('k')));
        assert_eq!(state.detail_scroll, 2);
        update(&mut state, Msg::Key(KeyEvent::ch('K')));
        assert_eq!(state.detail_scroll, 0);

        update(&mut state, Msg::Key(KeyEvent::key(KeyCode::PageDown)));
        let max_s = detail_max_scroll(&state);
        assert!(max_s > 0);
        assert!(state.detail_scroll <= max_s);
        update(&mut state, Msg::Key(KeyEvent::ch('G')));
        assert_eq!(state.detail_scroll, max_s);
        update(&mut state, Msg::Key(KeyEvent::ch('g')));
        assert_eq!(state.detail_scroll, 0);

        // Resizing to Wide automatically closes open DetailOverlay.
        update(&mut state, Msg::Resize(130, 40));
        assert_eq!(state.modal, None);
    }

    #[test]
    fn mouse_wheel_routes_by_modal_and_clicks_hit_targets() {
        let mut state = test_state();
        state.viewport = (120, 40);
        let mut packages = Vec::new();
        for i in 0..10 {
            packages.push(Package {
                key: PkgKey::new(
                    BackendId::Arch,
                    if i < 5 { "core" } else { "extra" },
                    PkgScope::System,
                    format!("pkg-{i:02}"),
                ),
                version: "1.0-1".into(),
                installed_version: (i < 3).then(|| "1.0-1".into()),
                desc: "desc".into(),
                installed_size: Some(rig_core::ByteSize(1024)),
                download_size: Some(rig_core::ByteSize(512)),
                installed: i < 3,
                explicit: i < 3,
                orphan: false,
                foreign: false,
                has_update: false,
            });
        }
        let mut cat = Catalog {
            distro_id: "arch".into(),
            packages,
            repo_counts: Vec::new(),
        };
        cat.recompute_repo_counts();
        update(&mut state, Msg::CatalogLoaded(Box::new(Arc::new(cat))));
        assert_eq!(state.selected_idx, Some(0));

        // Left-click tab Remove.
        let layout = crate::view::LayoutRects::compute(
            &state,
            ratatui_core::layout::Rect::new(0, 0, 120, 40),
        );
        let rem_tab = layout.tabs.iter().find(|t| t.tab == Tab::Remove).unwrap();
        update(
            &mut state,
            Msg::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: rem_tab.rect.x,
                row: rem_tab.rect.y,
            }),
        );
        assert_eq!(state.active_tab, Tab::Remove);

        // Switch back to Install by clicking tab.
        let ins_tab = layout.tabs.iter().find(|t| t.tab == Tab::Install).unwrap();
        update(
            &mut state,
            Msg::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: ins_tab.rect.x,
                row: ins_tab.rect.y,
            }),
        );
        assert_eq!(state.active_tab, Tab::Install);

        // Left-click row 2.
        let layout = crate::view::LayoutRects::compute(
            &state,
            ratatui_core::layout::Rect::new(0, 0, 120, 40),
        );
        update(
            &mut state,
            Msg::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: layout.list_rows_area.x + 2,
                row: layout.list_rows_area.y + 2,
            }),
        );
        assert_eq!(state.selected_idx, Some(2));

        // Left-click Installed chip.
        let inst_chip_idx = state
            .available_chips
            .iter()
            .position(|c| *c == ChipFilter::Installed)
            .unwrap();
        let chip_hit = layout
            .chips
            .iter()
            .find(|c| c.index == inst_chip_idx)
            .unwrap();
        update(
            &mut state,
            Msg::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: chip_hit.rect.x,
                row: chip_hit.rect.y,
            }),
        );
        assert_eq!(state.active_chip, ChipFilter::Installed);
        assert_eq!(state.filtered.len(), 3);

        // Wheel events must NOT leak when Help/Confirm/Password is open.
        state.selected_idx = Some(0);
        update(&mut state, Msg::Key(KeyEvent::ch('?')));
        update(
            &mut state,
            Msg::Mouse(MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column: layout.list_rows_area.x + 1,
                row: layout.list_rows_area.y + 1,
            }),
        );
        assert_eq!(state.selected_idx, Some(0));
        update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Esc)));

        // Exec modal routes wheel events to TermScroll.
        update(
            &mut state,
            Msg::ExecStarted {
                command_label: "test".into(),
                interactive: false,
            },
        );
        let mut snap = TermSnapshot::empty(80, 20);
        snap.scrollback_len = 25;
        update(&mut state, Msg::TermSnapshotReady(Arc::new(snap)));
        let eff = update(
            &mut state,
            Msg::Mouse(MouseEvent {
                kind: MouseEventKind::ScrollUp,
                column: 10,
                row: 10,
            }),
        );
        assert_eq!(eff, vec![Effect::TermScroll(3)]);
        let eff = update(
            &mut state,
            Msg::Mouse(MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column: 10,
                row: 10,
            }),
        );
        assert_eq!(eff, vec![Effect::TermScroll(0)]);
    }

    #[test]
    fn cycle_remove_filter_never_desyncs_with_hidden_chips() {
        let mut state = test_state();
        let cat = Catalog {
            distro_id: "debian".into(),
            packages: vec![Package {
                key: PkgKey::new(BackendId::Apt, "main", PkgScope::System, "curl"),
                version: "8.0".into(),
                installed_version: Some("8.0".into()),
                desc: "curl".into(),
                installed_size: Some(rig_core::ByteSize(1024)),
                download_size: None,
                installed: true,
                explicit: true,
                orphan: false,
                foreign: false,
                has_update: false,
            }],
            repo_counts: Vec::new(),
        };
        update(&mut state, Msg::CatalogLoaded(Box::new(Arc::new(cat))));
        // Only All and Explicit are visible (0 orphans, 0 foreign).
        update(&mut state, Msg::Key(KeyEvent::ch('f')));
        assert_eq!(state.remove_filter, RemoveFilter::Explicit);
        assert_eq!(state.active_chip, ChipFilter::Explicit);
        assert!(state.available_chips.contains(&state.active_chip));

        update(&mut state, Msg::Key(KeyEvent::ch('f')));
        assert_eq!(state.remove_filter, RemoveFilter::All);
        assert_eq!(state.active_chip, ChipFilter::All);
    }

    #[test]
    fn exec_modal_keys_double_confirm_full_log_and_retry() {
        let mut state = test_state();
        let plan = TxPlan {
            to_install: vec![PkgKey::new(
                BackendId::Arch,
                "extra",
                PkgScope::System,
                "ripgrep",
            )],
            ..TxPlan::default()
        };
        state.last_exec_plan = Some(plan.clone());
        update(
            &mut state,
            Msg::ExecStarted {
                command_label: "pacman -S ripgrep".into(),
                interactive: false,
            },
        );
        let mut snap = TermSnapshot::empty(80, 20);
        snap.scrollback_len = 42;
        update(&mut state, Msg::TermSnapshotReady(Arc::new(snap)));

        // First `c` prompts inline confirmation instead of cancelling immediately.
        let eff = update(&mut state, Msg::Key(KeyEvent::ch('c')));
        assert!(eff.is_empty());
        assert!(matches!(&state.modal, Some(ModalState::Exec(e)) if e.confirm_cancel));

        // Any non-confirm key keeps running.
        let eff = update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Esc)));
        assert!(eff.is_empty());
        assert!(
            matches!(&state.modal, Some(ModalState::Exec(e)) if !e.confirm_cancel && e.running)
        );

        // `c` then `y` confirms cancel.
        assert!(update(&mut state, Msg::Key(KeyEvent::ch('c'))).is_empty());
        let eff = update(&mut state, Msg::Key(KeyEvent::ch('y')));
        assert_eq!(eff, vec![Effect::CancelExec]);

        // Finish with failure; verify `l` jumps to scrollback top and toggles back to summary.
        update(
            &mut state,
            Msg::ExecFinished {
                exit_code: Some(1),
                interrupted: false,
                success: false,
                tail_lines: vec!["error: failed to commit".into()],
                applied: Vec::new(),
            },
        );
        let eff = update(&mut state, Msg::Key(KeyEvent::ch('l')));
        assert_eq!(eff, vec![Effect::TermScroll(42)]);
        assert!(matches!(
            &state.modal,
            Some(ModalState::Exec(e)) if e.full_log_view && e.term_expanded && e.scroll_offset == 42
        ));
        let eff = update(&mut state, Msg::Key(KeyEvent::ch('l')));
        assert_eq!(eff, vec![Effect::TermScroll(0)]);
        assert!(matches!(
            &state.modal,
            Some(ModalState::Exec(e)) if !e.full_log_view && !e.term_expanded
        ));

        // `r` retries interactively when origin_plan is present.
        let eff = update(&mut state, Msg::Key(KeyEvent::ch('r')));
        assert_eq!(
            eff,
            vec![Effect::ExecutePlan {
                plan,
                interactive: true,
            }]
        );

        // Without origin_plan, `r` is a no-op.
        state.last_exec_plan = None;
        update(
            &mut state,
            Msg::ExecStarted {
                command_label: "raw".into(),
                interactive: false,
            },
        );
        update(
            &mut state,
            Msg::ExecFinished {
                exit_code: Some(1),
                interrupted: false,
                success: false,
                tail_lines: Vec::new(),
                applied: Vec::new(),
            },
        );
        assert!(update(&mut state, Msg::Key(KeyEvent::ch('r'))).is_empty());
    }

    #[test]
    fn updates_tab_selective_for_apt_and_full_for_arch_preserving_warning() {
        let mut state = test_state();
        let apt_pkg = PkgKey::new(BackendId::Apt, "main", PkgScope::System, "curl");
        let arch_pkg = PkgKey::new(BackendId::Arch, "core", PkgScope::System, "bash");
        let cat = Catalog {
            distro_id: "multi".into(),
            packages: vec![
                Package {
                    key: apt_pkg.clone(),
                    version: "8.1".into(),
                    installed_version: Some("8.0".into()),
                    desc: "curl".into(),
                    installed_size: None,
                    download_size: None,
                    installed: true,
                    explicit: true,
                    orphan: false,
                    foreign: false,
                    has_update: true,
                },
                Package {
                    key: arch_pkg.clone(),
                    version: "5.3".into(),
                    installed_version: Some("5.2".into()),
                    desc: "bash".into(),
                    installed_size: None,
                    download_size: None,
                    installed: true,
                    explicit: true,
                    orphan: false,
                    foreign: false,
                    has_update: true,
                },
            ],
            repo_counts: Vec::new(),
        };
        update(&mut state, Msg::CatalogLoaded(Box::new(Arc::new(cat))));
        update(&mut state, Msg::SwitchTab(Tab::Updates));

        // Marking only APT package allows selective update.
        state.marked.insert(apt_pkg.clone());
        let eff = update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Enter)));
        assert_eq!(
            eff,
            vec![Effect::PlanTransaction(TxRequest {
                install: vec![apt_pkg],
                remove: Vec::new(),
                upgrade: false,
            })]
        );

        // Adding an Arch package forces full upgrade AND preserves warning notice.
        state.marked.insert(arch_pkg);
        let eff = update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Enter)));
        assert_eq!(
            eff,
            vec![Effect::PlanTransaction(TxRequest {
                install: Vec::new(),
                remove: Vec::new(),
                upgrade: true,
            })]
        );
        assert!(
            state
                .status_notice
                .as_deref()
                .is_some_and(|n| n.contains("Arch prohibits partial upgrades"))
        );
    }

    #[test]
    fn search_results_drop_stale_generation_and_apply_config_wires_fields() {
        let mut state = test_state();
        let mut cfg = rig_core::Config::default();
        cfg.general.show_terminal_pane = false;
        cfg.general.default_exec_mode = ExecMode::Interactive;
        cfg.general.remove_flags = vec!["--nosave".to_owned()];
        cfg.search.smart_case = false;
        cfg.keys.insert("quit".to_owned(), "Ctrl+q".to_owned());
        let warnings = state.apply_config(&cfg);
        assert!(warnings.is_empty());
        assert!(!state.show_terminal_pane);
        assert_eq!(state.default_exec_mode, ExecMode::Interactive);
        assert_eq!(state.remove_flags, vec!["--nosave"]);
        assert!(!state.search_config.smart_case);

        // ExecStarted honors show_terminal_pane: false for non-interactive exec.
        update(
            &mut state,
            Msg::ExecStarted {
                command_label: "test".into(),
                interactive: false,
            },
        );
        assert!(matches!(&state.modal, Some(ModalState::Exec(e)) if !e.term_expanded));
        state.modal = None;

        // TxPlanReady honors default_exec_mode: Interactive.
        let plan = TxPlan {
            to_install: vec![PkgKey::new(
                BackendId::Arch,
                "extra",
                PkgScope::System,
                "fd",
            )],
            ..TxPlan::default()
        };
        update(
            &mut state,
            Msg::TxPlanReady {
                request: TxRequest::default(),
                plan: plan.clone(),
                protected_targets: Vec::new(),
            },
        );
        let eff = update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Enter)));
        assert_eq!(
            eff,
            vec![Effect::ExecutePlan {
                plan,
                interactive: true,
            }]
        );

        // Overridden quit key works; old `q` does not.
        assert!(update(&mut state, Msg::Key(KeyEvent::ch('q'))).is_empty());
        assert!(!state.should_quit);
        let eff = update(&mut state, Msg::Key(KeyEvent::ctrl('q')));
        assert!(state.should_quit);
        assert_eq!(eff, vec![Effect::Exit]);

        // Stale search generation is ignored.
        state.search_generation = 5;
        state.filtered = vec![0];
        update(
            &mut state,
            Msg::SearchResults {
                generation: 4,
                indices: vec![],
                highlights: BTreeMap::new(),
                running: false,
            },
        );
        assert_eq!(state.filtered, vec![0]);
    }

    proptest::proptest! {
        #[test]
        fn prop_password_buffer_matches_reference_and_redacts_debug(
            ops in proptest::collection::vec(0u8..8, 0..64),
            chars in proptest::collection::vec(proptest::char::any(), 0..64),
        ) {
            let mut buf = PasswordBuffer::new();
            let mut model: Vec<char> = Vec::new();
            let mut cur = 0usize;
            for (op, ch) in ops.into_iter().zip(chars) {
                if ch == '\0' {
                    continue;
                }
                match op {
                    0..=3 => {
                        buf.insert_char(ch);
                        model.insert(cur, ch);
                        cur += 1;
                    }
                    4 => {
                        buf.delete_prev_char();
                        if cur > 0 {
                            cur -= 1;
                            model.remove(cur);
                        }
                    }
                    5 => {
                        buf.move_left();
                        cur = cur.saturating_sub(1);
                    }
                    6 => {
                        buf.move_right();
                        if cur < model.len() {
                            cur += 1;
                        }
                    }
                    _ => {
                        buf.delete_next_char();
                        if cur < model.len() {
                            model.remove(cur);
                        }
                    }
                }
                let expected: String = model.iter().collect();
                proptest::prop_assert_eq!(buf.expose_for_test(), expected.as_str());
                proptest::prop_assert_eq!(buf.cursor(), cur);
                proptest::prop_assert_eq!(format!("{buf:?}"), "[REDACTED]");
            }
            let taken = buf.take();
            let expected: String = model.iter().collect();
            proptest::prop_assert_eq!(taken.as_str(), expected.as_str());
            proptest::prop_assert!(buf.is_empty());
            proptest::prop_assert_eq!(buf.cursor(), 0);
        }

        #[test]
        fn prop_detail_scroll_never_underflows_or_exceeds_max(
            deltas in proptest::collection::vec(-20isize..=20isize, 0..40),
        ) {
            let mut state = test_state();
            state.viewport = (96, 26);
            let detail = PkgDetail {
                depends: (0..30).map(|i| format!("dep-{i}").into()).collect(),
                ..Default::default()
            };
            let key = PkgKey::new(BackendId::Arch, "core", PkgScope::System, "pkg");
            let cat = Catalog {
                distro_id: "arch".into(),
                packages: vec![Package {
                    key: key.clone(),
                    version: "1.0".into(),
                    installed_version: Some("1.0".into()),
                    desc: "desc".into(),
                    installed_size: None,
                    download_size: None,
                    installed: true,
                    explicit: true,
                    orphan: false,
                    foreign: false,
                    has_update: false,
                }],
                repo_counts: Vec::new(),
            };
            update(&mut state, Msg::CatalogLoaded(Box::new(Arc::new(cat))));
            update(&mut state, Msg::DetailLoaded { key, detail: Box::new(detail) });
            let max_s = detail_max_scroll(&state);
            for d in deltas {
                scroll_detail_by(&mut state, d);
                proptest::prop_assert!(state.detail_scroll <= max_s);
            }
        }
    }
}
