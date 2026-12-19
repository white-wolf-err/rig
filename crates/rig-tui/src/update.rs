use std::sync::Arc;
use std::time::Duration;

use rig_core::{
    AppliedChange, Catalog, KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind,
    PhaseStatus, QueryAst, Tab, TermSnapshot, ThemeId, TxOp, parse_query,
};
use tui_input::InputRequest;

use crate::keymap::{Action, lookup_action};
use crate::progress_view::exec_term_inner_size;
use crate::state::{AppState, ExecCompletion, ExecModalState, FocusPane, ModalState};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Key(KeyEvent),
    Mouse(MouseEvent),
    Resize(u16, u16),
    SwitchTab(Tab),
    CatalogLoaded(Box<Arc<Catalog>>),
    StatusNotice(String),
    ExecStarted {
        command_label: String,
        interactive: bool,
    },
    ExecTick {
        elapsed: Duration,
    },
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
    TermWrite(Vec<u8>),
    TermResize { cols: u16, rows: u16 },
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
            if state.active_tab != tab {
                state.active_tab = tab;
                state.selected_idx = state.catalog.packages.first().map(|_| 0);
                state.dirty = true;
            }
        }
        Msg::CatalogLoaded(catalog) => {
            state.repo_counts = catalog.repo_counts.clone();
            state.selected_idx = catalog.packages.first().map(|_| 0);
            state.catalog = *catalog;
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
            state.modal = Some(ModalState::Exec(Box::new(ExecModalState::new(
                command_label,
                interactive,
            ))));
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
            MouseEventKind::ScrollDown => move_selection(state, 1),
            MouseEventKind::ScrollUp => move_selection(state, -1),
            MouseEventKind::Down(_) => {}
        },
        Msg::Key(key) => {
            if matches!(state.modal, Some(ModalState::Exec(_))) {
                handle_exec_modal_key(state, key, &mut effects);
                return effects;
            }

            let in_search = state.focus == FocusPane::Search;
            let has_modal = state.modal.is_some();

            if let Some(action) = lookup_action(in_search, has_modal, &key) {
                apply_action(state, action, &mut effects);
            } else if in_search && !has_modal {
                handle_search_input(state, key);
            }
        }
    }
    effects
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
        (KeyCode::Char('i'), KeyModifiers::NONE) if exec.running => {
            exec.interactive = true;
            exec.term_expanded = true;
            state.dirty = true;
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
        Action::MoveDown => move_selection(state, 1),
        Action::MoveUp => move_selection(state, -1),
        Action::HalfPageDown => move_selection(state, 10),
        Action::HalfPageUp => move_selection(state, -10),
        Action::GoTop => {
            if !state.catalog.packages.is_empty() && state.selected_idx != Some(0) {
                state.selected_idx = Some(0);
                state.dirty = true;
            }
        }
        Action::GoBottom => {
            if let Some(last) = state.catalog.packages.len().checked_sub(1)
                && state.selected_idx != Some(last)
            {
                state.selected_idx = Some(last);
                state.dirty = true;
            }
        }
        Action::NextTab => {
            state.active_tab = state.active_tab.next();
            state.dirty = true;
        }
        Action::PrevTab => {
            state.active_tab = state.active_tab.prev();
            state.dirty = true;
        }
        Action::SwitchTab(tab) => {
            if state.active_tab != tab {
                state.active_tab = tab;
                state.dirty = true;
            }
        }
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
            if let Some(idx) = state.selected_idx
                && let Some(pkg) = state.catalog.packages.get(idx)
            {
                if !state.marked.remove(&pkg.key) {
                    state.marked.insert(pkg.key.clone());
                }
                state.dirty = true;
            }
        }
        Action::PrimaryAction => {
            if state.catalog.packages.is_empty() {
                state.status_notice =
                    Some("No packages loaded yet — backend sync arrives in M2.".to_owned());
                state.dirty = true;
            }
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

fn move_selection(state: &mut AppState, delta: isize) {
    let len = state.catalog.packages.len();
    if len == 0 {
        return;
    }
    let current = state.selected_idx.unwrap_or(0) as isize;
    let next = (current + delta).clamp(0, (len - 1) as isize) as usize;
    if state.selected_idx != Some(next) {
        state.selected_idx = Some(next);
        state.dirty = true;
    }
}

fn handle_search_input(state: &mut AppState, key: KeyEvent) {
    let req = match (key.code, key.modifiers) {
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
    };

    if let Some(req) = req
        && let Some(changed) = state.search_input.handle(req)
    {
        if changed.value {
            state.parsed_query = parse_query(state.search_input.value());
        }
        if changed.value || changed.cursor {
            state.dirty = true;
        }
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
}
