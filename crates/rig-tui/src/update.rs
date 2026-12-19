use std::sync::Arc;

use rig_core::{
    Catalog, KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind, QueryAst, Tab, ThemeId,
    parse_query,
};
use tui_input::InputRequest;

use crate::keymap::{Action, lookup_action};
use crate::state::{AppState, FocusPane, ModalState};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Key(KeyEvent),
    Mouse(MouseEvent),
    Resize(u16, u16),
    SwitchTab(Tab),
    CatalogLoaded(Box<Arc<Catalog>>),
    StatusNotice(String),
    Quit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    SaveTheme(ThemeId),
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
            // Esc backs out of the innermost layer and NEVER quits the app.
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
    use rig_core::{ColorMode, IconMode, ThemeId};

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
        // While Help modal is open, '/' does not steal focus; Esc closes Help first.
        update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Esc)));
        assert_eq!(state.modal, None);
        assert!(!state.should_quit);

        // Focus search and type text, then Esc unfocuses, next Esc clears text, next Esc stays open.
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

        // In search mode, 'q' types into search instead of quitting.
        update(&mut state, Msg::Key(KeyEvent::ch('/')));
        update(&mut state, Msg::Key(KeyEvent::ch('q')));
        assert!(!state.should_quit);
        assert_eq!(state.search_input.value(), "q");

        // Leave search mode and press 'q' to quit cleanly.
        update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Esc)));
        let effects = update(&mut state, Msg::Key(KeyEvent::ch('q')));
        assert!(state.should_quit);
        assert_eq!(effects, vec![Effect::Exit]);
    }
}
