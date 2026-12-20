use rig_core::{KeyCode, KeyEvent, KeyModifiers, Tab};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyContext {
    Global,
    List,
    Search,
    Overlay,
}

impl KeyContext {
    #[must_use]
    pub const fn section_title(self) -> &'static str {
        match self {
            Self::Global => "Navigation & Tabs",
            Self::List => "Package List & Actions",
            Self::Search => "Search Input",
            Self::Overlay => "Overlays",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    MoveDown,
    MoveUp,
    HalfPageDown,
    HalfPageUp,
    GoTop,
    GoBottom,
    NextTab,
    PrevTab,
    SwitchTab(Tab),
    FocusSearch,
    ToggleDetail,
    ToggleHelp,
    CycleTheme,
    ToggleReducedMotion,
    PrimaryAction,
    ToggleMark,
    SystemUpgrade,
    RefreshCatalog,
    CycleRemoveFilter,
    BackOut,
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyBinding {
    pub context: KeyContext,
    pub keys_label: &'static str,
    pub short_label: &'static str,
    pub description: &'static str,
    pub show_in_footer: bool,
    pub action: Action,
}

/// Single-source-of-truth keymap (`lazygit` pattern, `F-22` / `RT-30`).
/// Input dispatch, footer key hints, and `?` help modal all read from this slice.
pub const KEYBINDINGS: &[KeyBinding] = &[
    KeyBinding {
        context: KeyContext::List,
        keys_label: "j / ↓",
        short_label: "Move",
        description: "Move selection down",
        show_in_footer: true,
        action: Action::MoveDown,
    },
    KeyBinding {
        context: KeyContext::List,
        keys_label: "k / ↑",
        short_label: "Up",
        description: "Move selection up",
        show_in_footer: false,
        action: Action::MoveUp,
    },
    KeyBinding {
        context: KeyContext::List,
        keys_label: "Ctrl+d / PgDn",
        short_label: "Page+",
        description: "Half-page down",
        show_in_footer: false,
        action: Action::HalfPageDown,
    },
    KeyBinding {
        context: KeyContext::List,
        keys_label: "Ctrl+u / PgUp",
        short_label: "Page-",
        description: "Half-page up",
        show_in_footer: false,
        action: Action::HalfPageUp,
    },
    KeyBinding {
        context: KeyContext::List,
        keys_label: "g / Home",
        short_label: "Top",
        description: "Jump to first package",
        show_in_footer: false,
        action: Action::GoTop,
    },
    KeyBinding {
        context: KeyContext::List,
        keys_label: "G / End",
        short_label: "Bottom",
        description: "Jump to last package",
        show_in_footer: false,
        action: Action::GoBottom,
    },
    KeyBinding {
        context: KeyContext::List,
        keys_label: "Space",
        short_label: "Mark",
        description: "Mark or unmark package in queue",
        show_in_footer: true,
        action: Action::ToggleMark,
    },
    KeyBinding {
        context: KeyContext::List,
        keys_label: "Enter",
        short_label: "Act",
        description: "Plan & execute marked / selected",
        show_in_footer: true,
        action: Action::PrimaryAction,
    },
    KeyBinding {
        context: KeyContext::List,
        keys_label: "u",
        short_label: "Upgrade",
        description: "Plan full system upgrade (-Syu)",
        show_in_footer: false,
        action: Action::SystemUpgrade,
    },
    KeyBinding {
        context: KeyContext::List,
        keys_label: "r",
        short_label: "Refresh",
        description: "Refresh package catalog",
        show_in_footer: false,
        action: Action::RefreshCatalog,
    },
    KeyBinding {
        context: KeyContext::List,
        keys_label: "f",
        short_label: "Filter",
        description: "Cycle Remove tab filter chip",
        show_in_footer: false,
        action: Action::CycleRemoveFilter,
    },
    KeyBinding {
        context: KeyContext::Global,
        keys_label: "/",
        short_label: "Search",
        description: "Focus search bar",
        show_in_footer: true,
        action: Action::FocusSearch,
    },
    KeyBinding {
        context: KeyContext::Global,
        keys_label: "Tab / 1-3",
        short_label: "Tab",
        description: "Switch Install / Remove / Updates",
        show_in_footer: true,
        action: Action::NextTab,
    },
    KeyBinding {
        context: KeyContext::Global,
        keys_label: "Shift+Tab",
        short_label: "PrevTab",
        description: "Previous tab",
        show_in_footer: false,
        action: Action::PrevTab,
    },
    KeyBinding {
        context: KeyContext::Global,
        keys_label: "d",
        short_label: "Detail",
        description: "Toggle detail pane / overlay",
        show_in_footer: true,
        action: Action::ToggleDetail,
    },
    KeyBinding {
        context: KeyContext::Global,
        keys_label: "t",
        short_label: "Theme",
        description: "Cycle color theme",
        show_in_footer: true,
        action: Action::CycleTheme,
    },
    KeyBinding {
        context: KeyContext::Global,
        keys_label: "m",
        short_label: "Motion",
        description: "Toggle reduced motion",
        show_in_footer: false,
        action: Action::ToggleReducedMotion,
    },
    KeyBinding {
        context: KeyContext::Global,
        keys_label: "?",
        short_label: "Help",
        description: "Toggle keybindings help",
        show_in_footer: true,
        action: Action::ToggleHelp,
    },
    KeyBinding {
        context: KeyContext::Overlay,
        keys_label: "Esc",
        short_label: "Back",
        description: "Close modal / search (never quits)",
        show_in_footer: false,
        action: Action::BackOut,
    },
    KeyBinding {
        context: KeyContext::Global,
        keys_label: "q",
        short_label: "Quit",
        description: "Quit rig from top level",
        show_in_footer: true,
        action: Action::Quit,
    },
];

/// Maps a key event in the current input focus/modal context to a typed `Action`.
#[must_use]
pub fn lookup_action(in_search: bool, has_modal: bool, key: &KeyEvent) -> Option<Action> {
    if key.modifiers == KeyModifiers::CTRL && matches!(key.code, KeyCode::Char('c')) {
        return Some(Action::Quit);
    }

    if key.code == KeyCode::Esc {
        return Some(Action::BackOut);
    }

    if has_modal {
        return match key.code {
            KeyCode::Char('?') => Some(Action::ToggleHelp),
            KeyCode::Char('d') => Some(Action::ToggleDetail),
            KeyCode::Char('t') => Some(Action::CycleTheme),
            _ => None,
        };
    }

    if in_search {
        return match (key.code, key.modifiers) {
            (KeyCode::Enter, KeyModifiers::NONE) => Some(Action::BackOut),
            (KeyCode::Tab, KeyModifiers::NONE) => Some(Action::NextTab),
            (KeyCode::BackTab, _) => Some(Action::PrevTab),
            _ => None,
        };
    }

    match (key.code, key.modifiers) {
        (KeyCode::Char('j') | KeyCode::Down, KeyModifiers::NONE) => Some(Action::MoveDown),
        (KeyCode::Char('k') | KeyCode::Up, KeyModifiers::NONE) => Some(Action::MoveUp),
        (KeyCode::Char('d'), KeyModifiers::CTRL) | (KeyCode::PageDown, _) => {
            Some(Action::HalfPageDown)
        }
        (KeyCode::Char('u'), KeyModifiers::CTRL) | (KeyCode::PageUp, _) => Some(Action::HalfPageUp),
        (KeyCode::Char('g') | KeyCode::Home, KeyModifiers::NONE) => Some(Action::GoTop),
        (KeyCode::Char('G'), _) | (KeyCode::End, KeyModifiers::NONE) => Some(Action::GoBottom),
        (KeyCode::Tab, KeyModifiers::NONE) => Some(Action::NextTab),
        (KeyCode::BackTab, _) => Some(Action::PrevTab),
        (KeyCode::Char('1'), KeyModifiers::NONE) => Some(Action::SwitchTab(Tab::Install)),
        (KeyCode::Char('2'), KeyModifiers::NONE) => Some(Action::SwitchTab(Tab::Remove)),
        (KeyCode::Char('3'), KeyModifiers::NONE) => Some(Action::SwitchTab(Tab::Updates)),
        (KeyCode::Char('/'), KeyModifiers::NONE) => Some(Action::FocusSearch),
        (KeyCode::Char('d'), KeyModifiers::NONE) => Some(Action::ToggleDetail),
        (KeyCode::Char('t'), KeyModifiers::NONE) => Some(Action::CycleTheme),
        (KeyCode::Char('m'), KeyModifiers::NONE) => Some(Action::ToggleReducedMotion),
        (KeyCode::Char('?'), _) => Some(Action::ToggleHelp),
        (KeyCode::Char(' '), KeyModifiers::NONE) => Some(Action::ToggleMark),
        (KeyCode::Enter, KeyModifiers::NONE) => Some(Action::PrimaryAction),
        (KeyCode::Char('u'), KeyModifiers::NONE) => Some(Action::SystemUpgrade),
        (KeyCode::Char('r'), KeyModifiers::NONE) => Some(Action::RefreshCatalog),
        (KeyCode::Char('f'), KeyModifiers::NONE) => Some(Action::CycleRemoveFilter),
        (KeyCode::Char('q'), KeyModifiers::NONE) => Some(Action::Quit),
        _ => None,
    }
}

#[must_use]
pub fn footer_hints() -> Vec<&'static KeyBinding> {
    KEYBINDINGS.iter().filter(|b| b.show_in_footer).collect()
}

#[must_use]
pub fn help_sections() -> [(KeyContext, Vec<&'static KeyBinding>); 3] {
    let global = KEYBINDINGS
        .iter()
        .filter(|b| b.context == KeyContext::Global)
        .collect();
    let list = KEYBINDINGS
        .iter()
        .filter(|b| b.context == KeyContext::List)
        .collect();
    let overlay = KEYBINDINGS
        .iter()
        .filter(|b| b.context == KeyContext::Overlay)
        .collect();
    [
        (KeyContext::Global, global),
        (KeyContext::List, list),
        (KeyContext::Overlay, overlay),
    ]
}
