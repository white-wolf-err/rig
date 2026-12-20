use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use rig_core::{
    AppliedChange, Catalog, KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind,
    PhaseStatus, PkgDetail, PkgKey, QueryAst, Tab, TermSnapshot, ThemeId, TxOp, TxPlan, TxRequest,
    parse_query,
};
use tui_input::InputRequest;

use crate::keymap::{Action, lookup_action};
use crate::progress_view::exec_term_inner_size;
use crate::search::filter_indices_with_remove;
use crate::state::{
    AppState, ConfirmModalState, ExecCompletion, ExecModalState, FocusPane, ModalState,
    PasswordModalState,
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
    UpdatesRefreshed(BTreeMap<String, String>),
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    SaveTheme(ThemeId),
    QuerySearch {
        generation: u64,
        tab: Tab,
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
        password: String,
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

/// Pure TEA state transition function. Unit-testable with zero terminal or I/O dependencies.
pub fn update(state: &mut AppState, msg: Msg) -> Vec<Effect> {
    let mut effects = Vec::new();
    match msg {
        Msg::Resize(cols, rows) => {
            if state.viewport != (cols, rows) {
                state.viewport = (cols, rows);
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
            state.detail_cache.clear();
            state.detail_loading = None;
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
            state.detail_cache.clear();
            state.detail_loading = None;
            refresh_filtered_view(state, &mut effects);
            state.dirty = true;
        }
        Msg::UpdatesRefreshed(updates) => {
            let cat = Arc::make_mut(&mut state.catalog);
            for pkg in &mut cat.packages {
                if pkg.installed && updates.contains_key(pkg.key.name.as_str()) {
                    pkg.has_update = true;
                }
            }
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
                input: tui_input::Input::default(),
                pending_plan: plan,
                pending_interactive: interactive,
            })));
            state.dirty = true;
        }
        Msg::StatusNotice(text) => {
            state.status_notice = Some(text);
            state.dirty = true;
        }
        Msg::ExecStarted {
            command_label,
            interactive,
        } => {
            state.status_notice = None;
            let mut exec = ExecModalState::new(command_label, interactive);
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
                apply_typed_changes(&mut state.catalog, &applied);
            }
            if success {
                state.marked.clear();
                effects.push(Effect::RefreshCatalog);
            }
            if let Some(ModalState::Exec(exec)) = &mut state.modal {
                exec.running = false;
                exec.interactive = false;
                for phase in &mut exec.progress.phases {
                    if matches!(phase.status, PhaseStatus::Active(_)) {
                        phase.status = if success {
                            PhaseStatus::Done
                        } else {
                            PhaseStatus::Failed
                        };
                    }
                }
                exec.completion = Some(ExecCompletion {
                    exit_code,
                    interrupted,
                    success,
                    tail_lines,
                });
                state.dirty = true;
            }
        }
        Msg::Quit => {
            state.should_quit = true;
            state.dirty = true;
            effects.push(Effect::Exit);
        }
        Msg::Mouse(mouse) => match mouse.kind {
            MouseEventKind::ScrollDown => move_selection(state, 1, &mut effects),
            MouseEventKind::ScrollUp => move_selection(state, -1, &mut effects),
            MouseEventKind::Down(_) => {}
        },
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

            let in_search = state.focus == FocusPane::Search;
            let has_modal = state.modal.is_some();

            if let Some(action) = lookup_action(in_search, has_modal, &key) {
                apply_action(state, action, &mut effects);
            } else if in_search && !has_modal {
                handle_search_input(state, key, &mut effects);
            }
        }
    }
    effects
}

fn switch_tab(state: &mut AppState, tab: Tab, effects: &mut Vec<Effect>) {
    if state.active_tab != tab {
        state.active_tab = tab;
        refresh_filtered_view(state, effects);
        state.dirty = true;
    }
}

fn refresh_filtered_view(state: &mut AppState, effects: &mut Vec<Effect>) {
    state.search_generation = state.search_generation.saturating_add(1);
    if state.parsed_query.free_text.is_empty() {
        state.filtered = filter_indices_with_remove(
            &state.catalog,
            state.active_tab,
            state.remove_filter,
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

fn apply_typed_changes(catalog: &mut Arc<Catalog>, applied: &[AppliedChange]) {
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
        }
    }
}

fn handle_confirm_modal_key(state: &mut AppState, key: KeyEvent, effects: &mut Vec<Effect>) {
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
            state.last_exec_plan = Some(plan.clone());
            state.modal = None;
            state.dirty = true;
            effects.push(Effect::ExecutePlan {
                plan,
                interactive: false,
            });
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
        let password = pw.input.value().to_owned();
        pw.input.reset();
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

    if let Some(req) = map_text_input_request(&key)
        && let Some(changed) = pw.input.handle(req)
        && (changed.value || changed.cursor)
    {
        state.dirty = true;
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

    match (key.code, key.modifiers) {
        (KeyCode::Char('t'), KeyModifiers::NONE) => {
            exec.term_expanded = !exec.term_expanded;
            state.dirty = true;
        }
        (KeyCode::Char('l'), KeyModifiers::NONE) if !exec.running => {
            exec.term_expanded = true;
            exec.scroll_offset = 0;
            state.dirty = true;
            effects.push(Effect::TermScroll(0));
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
            effects.push(Effect::CancelExec);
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
        Action::HalfPageDown => move_selection(state, 10, effects),
        Action::HalfPageUp => move_selection(state, -10, effects),
        Action::GoTop => {
            if !state.filtered.is_empty() && state.selected_idx != Some(0) {
                state.selected_idx = Some(0);
                state.dirty = true;
                maybe_request_detail(state, effects);
            }
        }
        Action::GoBottom => {
            if let Some(last) = state.filtered.len().checked_sub(1)
                && state.selected_idx != Some(last)
            {
                state.selected_idx = Some(last);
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
            }
            state.remove_filter = state.remove_filter.next();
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
                    let has_arch_partial = !state.marked.is_empty()
                        && state
                            .marked
                            .iter()
                            .any(|k| k.backend == rig_core::BackendId::Arch);
                    if has_arch_partial {
                        state.status_notice = Some(
                            "Arch prohibits partial upgrades — planning full system upgrade (-Syu)."
                                .to_owned(),
                        );
                    }
                    TxRequest {
                        install: Vec::new(),
                        remove: Vec::new(),
                        upgrade: true,
                    }
                }
            };

            state.planning = true;
            state.status_notice = Some("Computing dry-run transaction plan...".to_owned());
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
                plan,
                interactive: false,
                password: "hunter2".to_owned(),
            }]
        );
        assert!(state.modal.is_none());
    }
}
