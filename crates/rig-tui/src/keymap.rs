use std::collections::BTreeMap;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    MoveDown,
    MoveUp,
    PrevFilter,
    NextFilter,
    ScrollDetailDown,
    ScrollDetailUp,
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
    ClearMarks,
    SystemUpgrade,
    RefreshCatalog,
    ReloadConfig,
    OpenSettings,
    OpenStatus,
    OpenAddRepo,
    OpenAurHelperPicker,
    ViewPkgbuild,
    CopyPackageName,
    CopyInstallCommand,
    CycleRemoveFilter,
    BackOut,
    Quit,
}

impl Action {
    /// Parses a `[keys]` config action name (snake_case or kebab-case).
    #[must_use]
    pub fn from_config_name(raw: &str) -> Option<Self> {
        let norm = raw.trim().to_ascii_lowercase().replace('-', "_");
        match norm.as_str() {
            "move_down" => Some(Self::MoveDown),
            "move_up" => Some(Self::MoveUp),
            "prev_filter" => Some(Self::PrevFilter),
            "next_filter" => Some(Self::NextFilter),
            "scroll_detail_down" => Some(Self::ScrollDetailDown),
            "scroll_detail_up" => Some(Self::ScrollDetailUp),
            "half_page_down" => Some(Self::HalfPageDown),
            "half_page_up" => Some(Self::HalfPageUp),
            "go_top" => Some(Self::GoTop),
            "go_bottom" => Some(Self::GoBottom),
            "next_tab" => Some(Self::NextTab),
            "prev_tab" => Some(Self::PrevTab),
            "switch_install" | "tab_install" => Some(Self::SwitchTab(Tab::Install)),
            "switch_remove" | "tab_remove" => Some(Self::SwitchTab(Tab::Remove)),
            "switch_updates" | "tab_updates" => Some(Self::SwitchTab(Tab::Updates)),
            "focus_search" => Some(Self::FocusSearch),
            "toggle_detail" => Some(Self::ToggleDetail),
            "toggle_help" => Some(Self::ToggleHelp),
            "cycle_theme" => Some(Self::CycleTheme),
            "toggle_reduced_motion" => Some(Self::ToggleReducedMotion),
            "primary_action" => Some(Self::PrimaryAction),
            "toggle_mark" => Some(Self::ToggleMark),
            "clear_marks" | "clear_selection" | "deselect_all" => Some(Self::ClearMarks),
            "system_upgrade" => Some(Self::SystemUpgrade),
            "refresh_catalog" => Some(Self::RefreshCatalog),
            "reload_config" => Some(Self::ReloadConfig),
            "settings" | "open_settings" => Some(Self::OpenSettings),
            "status" | "open_status" => Some(Self::OpenStatus),
            "add_repo" | "open_add_repo" => Some(Self::OpenAddRepo),
            "aur_helper" | "open_aur_helper_picker" => Some(Self::OpenAurHelperPicker),
            "view_pkgbuild" | "pkgbuild" => Some(Self::ViewPkgbuild),
            "copy_name" | "copy_package_name" => Some(Self::CopyPackageName),
            "copy_install" | "copy_install_command" => Some(Self::CopyInstallCommand),
            "cycle_remove_filter" => Some(Self::CycleRemoveFilter),
            "back_out" => Some(Self::BackOut),
            "quit" => Some(Self::Quit),
            _ => None,
        }
    }

    #[must_use]
    pub const fn context(self) -> KeyContext {
        match self {
            Self::MoveDown
            | Self::MoveUp
            | Self::PrevFilter
            | Self::NextFilter
            | Self::ScrollDetailDown
            | Self::ScrollDetailUp
            | Self::HalfPageDown
            | Self::HalfPageUp
            | Self::GoTop
            | Self::GoBottom
            | Self::ToggleMark
            | Self::ClearMarks
            | Self::PrimaryAction
            | Self::SystemUpgrade
            | Self::RefreshCatalog
            | Self::ViewPkgbuild
            | Self::CopyPackageName
            | Self::CopyInstallCommand
            | Self::CycleRemoveFilter => KeyContext::List,
            Self::BackOut => KeyContext::Overlay,
            Self::NextTab
            | Self::PrevTab
            | Self::SwitchTab(_)
            | Self::FocusSearch
            | Self::ToggleDetail
            | Self::ToggleHelp
            | Self::CycleTheme
            | Self::ToggleReducedMotion
            | Self::ReloadConfig
            | Self::OpenSettings
            | Self::OpenStatus
            | Self::OpenAddRepo
            | Self::OpenAurHelperPicker
            | Self::Quit => KeyContext::Global,
        }
    }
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedKeyBinding {
    pub context: KeyContext,
    pub keys_label: String,
    pub short_label: &'static str,
    pub description: &'static str,
    pub show_in_footer: bool,
    pub action: Action,
}

impl From<&KeyBinding> for ResolvedKeyBinding {
    fn from(b: &KeyBinding) -> Self {
        Self {
            context: b.context,
            keys_label: b.keys_label.to_owned(),
            short_label: b.short_label,
            description: b.description,
            show_in_footer: b.show_in_footer,
            action: b.action,
        }
    }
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
        keys_label: "h / ←",
        short_label: "Filter-",
        description: "Previous filter chip",
        show_in_footer: false,
        action: Action::PrevFilter,
    },
    KeyBinding {
        context: KeyContext::List,
        keys_label: "l / →",
        short_label: "Filter",
        description: "Next filter chip",
        show_in_footer: false,
        action: Action::NextFilter,
    },
    KeyBinding {
        context: KeyContext::List,
        keys_label: "J",
        short_label: "Info+",
        description: "Scroll Package Info pane down",
        show_in_footer: false,
        action: Action::ScrollDetailDown,
    },
    KeyBinding {
        context: KeyContext::List,
        keys_label: "K",
        short_label: "Info-",
        description: "Scroll Package Info pane up",
        show_in_footer: false,
        action: Action::ScrollDetailUp,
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
        keys_label: "c",
        short_label: "Clear",
        description: "Clear all selected packages",
        show_in_footer: false,
        action: Action::ClearMarks,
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
        description: "Plan full system upgrade",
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
        keys_label: "v",
        short_label: "PKGBUILD",
        description: "Review AUR PKGBUILD / diff",
        show_in_footer: false,
        action: Action::ViewPkgbuild,
    },
    KeyBinding {
        context: KeyContext::List,
        keys_label: "y",
        short_label: "Copy",
        description: "Copy selected package name",
        show_in_footer: false,
        action: Action::CopyPackageName,
    },
    KeyBinding {
        context: KeyContext::List,
        keys_label: "Y",
        short_label: "CopyCmd",
        description: "Copy install command",
        show_in_footer: false,
        action: Action::CopyInstallCommand,
    },
    KeyBinding {
        context: KeyContext::Global,
        keys_label: "a",
        short_label: "AddRepo",
        description: "Add custom repo (URL/COPR/PPA)",
        show_in_footer: false,
        action: Action::OpenAddRepo,
    },
    KeyBinding {
        context: KeyContext::Global,
        keys_label: ",",
        short_label: "Settings",
        description: "Open settings menu",
        show_in_footer: false,
        action: Action::OpenSettings,
    },
    KeyBinding {
        context: KeyContext::Global,
        keys_label: "S",
        short_label: "Status",
        description: "Show system package metrics",
        show_in_footer: false,
        action: Action::OpenStatus,
    },
    KeyBinding {
        context: KeyContext::Global,
        keys_label: "A",
        short_label: "AUR",
        description: "Choose AUR helper (paru/yay, Arch)",
        show_in_footer: false,
        action: Action::OpenAurHelperPicker,
    },
    KeyBinding {
        context: KeyContext::Global,
        keys_label: "R",
        short_label: "Reload",
        description: "Reload config & theme",
        show_in_footer: false,
        action: Action::ReloadConfig,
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
        short_label: "Tabs",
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
        (KeyCode::Char('h') | KeyCode::Left, KeyModifiers::NONE) => Some(Action::PrevFilter),
        (KeyCode::Char('l') | KeyCode::Right, KeyModifiers::NONE) => Some(Action::NextFilter),
        (KeyCode::Char('J'), _) => Some(Action::ScrollDetailDown),
        (KeyCode::Char('K'), _) => Some(Action::ScrollDetailUp),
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
        (KeyCode::Char('c'), KeyModifiers::NONE) => Some(Action::ClearMarks),
        (KeyCode::Enter, KeyModifiers::NONE) => Some(Action::PrimaryAction),
        (KeyCode::Char('u'), KeyModifiers::NONE) => Some(Action::SystemUpgrade),
        (KeyCode::Char('r'), KeyModifiers::NONE) => Some(Action::RefreshCatalog),
        (KeyCode::Char('R'), _) => Some(Action::ReloadConfig),
        (KeyCode::Char('a'), KeyModifiers::NONE) => Some(Action::OpenAddRepo),
        (KeyCode::Char(','), KeyModifiers::NONE) => Some(Action::OpenSettings),
        (KeyCode::Char('S'), _) => Some(Action::OpenStatus),
        (KeyCode::Char('A'), _) => Some(Action::OpenAurHelperPicker),
        (KeyCode::Char('v'), KeyModifiers::NONE) => Some(Action::ViewPkgbuild),
        (KeyCode::Char('y'), KeyModifiers::NONE) => Some(Action::CopyPackageName),
        (KeyCode::Char('Y'), _) => Some(Action::CopyInstallCommand),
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

/// Parses a human-readable key specification such as `Ctrl+q`, `Alt+j`, `Shift+Tab`, `F1`, `Space`, or `n`.
pub fn parse_key_spec(raw: &str) -> Result<KeyEvent, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty key binding".to_owned());
    }
    let mut mods = KeyModifiers::NONE;
    let mut parts: Vec<&str> = Vec::new();
    let mut rest = trimmed;
    loop {
        if let Some(after) = rest
            .strip_prefix("C-")
            .or_else(|| rest.strip_prefix("c-"))
            .or_else(|| rest.strip_prefix("Ctrl+"))
            .or_else(|| rest.strip_prefix("ctrl+"))
            .or_else(|| rest.strip_prefix("CTRL+"))
        {
            mods.ctrl = true;
            rest = after;
        } else if let Some(after) = rest
            .strip_prefix("M-")
            .or_else(|| rest.strip_prefix("m-"))
            .or_else(|| rest.strip_prefix("Alt+"))
            .or_else(|| rest.strip_prefix("alt+"))
            .or_else(|| rest.strip_prefix("ALT+"))
        {
            mods.alt = true;
            rest = after;
        } else if let Some(after) = rest
            .strip_prefix("S-")
            .or_else(|| rest.strip_prefix("s-"))
            .or_else(|| rest.strip_prefix("Shift+"))
            .or_else(|| rest.strip_prefix("shift+"))
            .or_else(|| rest.strip_prefix("SHIFT+"))
        {
            mods.shift = true;
            rest = after;
        } else {
            parts.push(rest);
            break;
        }
    }
    let key_tok = parts.pop().unwrap_or("");
    if key_tok.is_empty() {
        return Err(format!("missing key name in '{raw}'"));
    }

    let code = match key_tok.to_ascii_lowercase().as_str() {
        "enter" | "return" | "ret" => KeyCode::Enter,
        "esc" | "escape" => KeyCode::Esc,
        "tab" if mods.shift => {
            mods.shift = false;
            KeyCode::BackTab
        }
        "tab" => KeyCode::Tab,
        "backtab" => KeyCode::BackTab,
        "space" | "spc" => KeyCode::Char(' '),
        "backspace" | "bs" => KeyCode::Backspace,
        "insert" | "ins" => KeyCode::Insert,
        "delete" | "del" => KeyCode::Delete,
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "home" => KeyCode::Home,
        "end" => KeyCode::End,
        "pgup" | "pageup" | "page_up" => KeyCode::PageUp,
        "pgdn" | "pagedown" | "page_down" => KeyCode::PageDown,
        other if other.starts_with('f') && other.len() <= 3 => {
            if let Ok(n) = other[1..].parse::<u8>()
                && (1..=12).contains(&n)
            {
                KeyCode::F(n)
            } else {
                return Err(format!("invalid function key '{raw}'"));
            }
        }
        _ => {
            let mut chars = key_tok.chars();
            let Some(ch) = chars.next() else {
                return Err(format!("missing key character in '{raw}'"));
            };
            if chars.next().is_some() {
                return Err(format!("unknown key token '{key_tok}' in '{raw}'"));
            }
            if mods.ctrl {
                KeyCode::Char(ch.to_ascii_lowercase())
            } else if mods.shift && !mods.alt {
                KeyCode::Char(ch.to_ascii_uppercase())
            } else {
                KeyCode::Char(ch)
            }
        }
    };
    Ok(KeyEvent::new(code, mods))
}

/// Formats a `KeyEvent` into a compact human-readable label for footers and help screens.
#[must_use]
pub fn format_key_event(key: &KeyEvent) -> String {
    let mut out = String::new();
    if key.modifiers.ctrl {
        out.push_str("Ctrl+");
    }
    if key.modifiers.alt {
        out.push_str("Alt+");
    }
    if key.modifiers.shift && !matches!(key.code, KeyCode::Char(c) if c.is_ascii_uppercase()) {
        out.push_str("Shift+");
    }
    match key.code {
        KeyCode::Char(' ') => out.push_str("Space"),
        KeyCode::Char(c) => out.push(c),
        KeyCode::Enter => out.push_str("Enter"),
        KeyCode::Esc => out.push_str("Esc"),
        KeyCode::Tab => out.push_str("Tab"),
        KeyCode::BackTab => out.push_str("Shift+Tab"),
        KeyCode::Backspace => out.push_str("Backspace"),
        KeyCode::Insert => out.push_str("Ins"),
        KeyCode::Delete => out.push_str("Del"),
        KeyCode::Up => out.push('↑'),
        KeyCode::Down => out.push('↓'),
        KeyCode::Left => out.push('←'),
        KeyCode::Right => out.push('→'),
        KeyCode::Home => out.push_str("Home"),
        KeyCode::End => out.push_str("End"),
        KeyCode::PageUp => out.push_str("PgUp"),
        KeyCode::PageDown => out.push_str("PgDn"),
        KeyCode::F(n) => out.push_str(&format!("F{n}")),
    }
    out
}

fn key_matches_override(expected: &KeyEvent, actual: &KeyEvent) -> bool {
    if expected.code != actual.code {
        return false;
    }
    if expected.modifiers.ctrl != actual.modifiers.ctrl
        || expected.modifiers.alt != actual.modifiers.alt
    {
        return false;
    }
    // Terminals vary on whether uppercase ASCII chars include SHIFT.
    if matches!(expected.code, KeyCode::Char(c) if c.is_ascii_uppercase()) {
        return true;
    }
    expected.modifiers.shift == actual.modifiers.shift
}

/// Configurable keymap built from `KEYBINDINGS` plus optional `[keys]` overrides.
/// Drives input dispatch, footer hints, and the `?` help modal from a single source of truth.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keymap {
    bindings: Vec<ResolvedKeyBinding>,
    overrides: Vec<(Action, KeyEvent)>,
}

impl Default for Keymap {
    fn default() -> Self {
        Self {
            bindings: KEYBINDINGS.iter().map(ResolvedKeyBinding::from).collect(),
            overrides: Vec::new(),
        }
    }
}

impl Keymap {
    /// Applies `[keys]` config overrides (`action_name = key_spec`).
    /// Returns human-readable warnings for invalid actions, invalid keys, or conflicts.
    pub fn apply_key_overrides(&mut self, map: &BTreeMap<String, String>) -> Vec<String> {
        let mut warnings = Vec::new();
        let mut parsed: Vec<(String, Action, KeyEvent, String)> = Vec::new();

        for (raw_action, raw_key) in map {
            let Some(action) = Action::from_config_name(raw_action) else {
                warnings.push(format!("Unknown keybinding action '{raw_action}' ignored."));
                continue;
            };
            let key = match parse_key_spec(raw_key) {
                Ok(k) => k,
                Err(err) => {
                    warnings.push(format!(
                        "Invalid key '{raw_key}' for action '{raw_action}': {err}."
                    ));
                    continue;
                }
            };
            parsed.push((raw_action.clone(), action, key, raw_key.clone()));
        }

        // Apply all valid overrides first so intentional swaps don't trigger false default-shadow warnings.
        for (_, action, key, _) in &parsed {
            if let Some(entry) = self.overrides.iter_mut().find(|(a, _)| *a == *action) {
                entry.1 = *key;
            } else {
                self.overrides.push((*action, *key));
            }
            let label = format_key_event(key);
            if let Some(binding) = self.bindings.iter_mut().find(|b| b.action == *action) {
                binding.keys_label = label;
            }
        }

        // Warn on conflicts against both other overrides and remaining active default bindings.
        let mut reported_override_pairs: Vec<(Action, Action)> = Vec::new();
        for (raw_action, action, key, raw_key) in &parsed {
            let action_ctx = action.context();
            for &(other_act, other_key) in &self.overrides {
                if other_act != *action
                    && key_matches_override(&other_key, key)
                    && !reported_override_pairs.contains(&(*action, other_act))
                    && !reported_override_pairs.contains(&(other_act, *action))
                    && (other_act.context() == action_ctx
                        || other_act.context() == KeyContext::Global
                        || action_ctx == KeyContext::Global)
                {
                    reported_override_pairs.push((*action, other_act));
                    warnings.push(format!(
                        "Key '{raw_key}' for '{raw_action}' conflicts with overridden action {:?}.",
                        other_act
                    ));
                }
            }

            let mut reported_defaults: Vec<Action> = Vec::new();
            for (in_search, has_modal) in [(false, false), (true, false), (false, true)] {
                if let Some(default_act) = lookup_action(in_search, has_modal, key)
                    && default_act != *action
                    && !self.has_override(default_act)
                    && !reported_defaults.contains(&default_act)
                    && (default_act.context() == action_ctx
                        || default_act.context() == KeyContext::Global
                        || action_ctx == KeyContext::Global)
                {
                    reported_defaults.push(default_act);
                    warnings.push(format!(
                        "Key '{raw_key}' for '{raw_action}' conflicts with active default action {:?}.",
                        default_act
                    ));
                }
            }
        }
        warnings
    }

    #[must_use]
    pub fn lookup_action(
        &self,
        in_search: bool,
        has_modal: bool,
        key: &KeyEvent,
    ) -> Option<Action> {
        // 1. Check explicit user overrides first (latest override wins on conflict).
        for &(action, bound) in self.overrides.iter().rev() {
            if !key_matches_override(&bound, key) {
                continue;
            }
            if has_modal {
                if matches!(
                    action,
                    Action::Quit
                        | Action::BackOut
                        | Action::ToggleHelp
                        | Action::ToggleDetail
                        | Action::CycleTheme
                ) {
                    return Some(action);
                }
                continue;
            }
            if in_search {
                let is_chord = bound.modifiers.ctrl || bound.modifiers.alt;
                let is_nav = matches!(
                    bound.code,
                    KeyCode::Esc | KeyCode::Tab | KeyCode::BackTab | KeyCode::F(_)
                );
                if matches!(
                    action,
                    Action::BackOut | Action::NextTab | Action::PrevTab | Action::Quit
                ) || (action.context() == KeyContext::Global && (is_chord || is_nav))
                {
                    return Some(action);
                }
                continue;
            }
            return Some(action);
        }

        // 2. Fall back to default bindings, skipping any action that was rebound away.
        let default_action = lookup_action(in_search, has_modal, key)?;
        if self.has_override(default_action) {
            return None;
        }
        Some(default_action)
    }

    /// Resolves an action against user overrides or defaults regardless of modal state,
    /// used by `DetailOverlay` to honor custom scroll/navigation bindings.
    #[must_use]
    pub fn lookup_list_action(&self, key: &KeyEvent) -> Option<Action> {
        self.lookup_action(false, false, key)
    }

    /// Returns the display key label for `action` (reflecting any override).
    #[must_use]
    pub fn label_for_action(&self, action: Action) -> Option<&str> {
        self.bindings
            .iter()
            .find(|b| b.action == action)
            .map(|b| b.keys_label.as_str())
    }

    #[must_use]
    pub fn has_override(&self, action: Action) -> bool {
        self.overrides.iter().any(|(a, _)| *a == action)
    }

    #[must_use]
    pub fn footer_hints(&self) -> Vec<&ResolvedKeyBinding> {
        self.bindings.iter().filter(|b| b.show_in_footer).collect()
    }

    #[must_use]
    pub fn help_sections(&self) -> [(KeyContext, Vec<&ResolvedKeyBinding>); 3] {
        let global = self
            .bindings
            .iter()
            .filter(|b| b.context == KeyContext::Global)
            .collect();
        let list = self
            .bindings
            .iter()
            .filter(|b| b.context == KeyContext::List)
            .collect();
        let overlay = self
            .bindings
            .iter()
            .filter(|b| b.context == KeyContext::Overlay)
            .collect();
        [
            (KeyContext::Global, global),
            (KeyContext::List, list),
            (KeyContext::Overlay, overlay),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_overrides_dispatch_disable_old_default_and_update_labels() {
        let mut map = BTreeMap::new();
        map.insert("quit".to_owned(), "Ctrl+q".to_owned());
        map.insert("move_down".to_owned(), "n".to_owned());
        map.insert("toggle_help".to_owned(), "F1".to_owned());
        map.insert("bad_action".to_owned(), "x".to_owned());
        map.insert("move_up".to_owned(), "Ctrl+".to_owned());

        let mut km = Keymap::default();
        let warnings = km.apply_key_overrides(&map);
        assert_eq!(warnings.len(), 2);

        // New bindings dispatch.
        assert_eq!(
            km.lookup_action(false, false, &KeyEvent::ctrl('q')),
            Some(Action::Quit)
        );
        assert_eq!(
            km.lookup_action(false, false, &KeyEvent::ch('n')),
            Some(Action::MoveDown)
        );
        assert_eq!(
            km.lookup_action(false, true, &KeyEvent::key(KeyCode::F(1))),
            Some(Action::ToggleHelp)
        );

        // Old defaults are disabled once overridden.
        assert_eq!(km.lookup_action(false, false, &KeyEvent::ch('q')), None);
        assert_eq!(km.lookup_action(false, false, &KeyEvent::ch('j')), None);
        assert_eq!(km.lookup_action(false, false, &KeyEvent::ch('?')), None);

        // Footer and help labels reflect overrides.
        assert_eq!(km.label_for_action(Action::Quit), Some("Ctrl+q"));
        assert!(
            km.footer_hints()
                .iter()
                .any(|b| b.action == Action::Quit && b.keys_label == "Ctrl+q")
        );
        let help = km.help_sections();
        assert!(
            help[0]
                .1
                .iter()
                .any(|b| b.action == Action::ToggleHelp && b.keys_label == "F1")
        );
    }

    #[test]
    fn key_overrides_report_conflicts() {
        let mut map = BTreeMap::new();
        map.insert("move_down".to_owned(), "n".to_owned());
        map.insert("move_up".to_owned(), "n".to_owned());
        let mut km = Keymap::default();
        let warnings = km.apply_key_overrides(&map);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("conflicts"));
    }

    #[test]
    fn keybindings_include_separate_scroll_detail_up() {
        assert!(
            KEYBINDINGS
                .iter()
                .any(|b| b.action == Action::ScrollDetailDown)
        );
        assert!(
            KEYBINDINGS
                .iter()
                .any(|b| b.action == Action::ScrollDetailUp)
        );
    }

    #[test]
    fn key_overrides_allow_swap_and_detect_search_context_default_conflicts() {
        let mut swap = BTreeMap::new();
        swap.insert("move_down".to_owned(), "k".to_owned());
        swap.insert("move_up".to_owned(), "j".to_owned());
        let mut km = Keymap::default();
        assert!(km.apply_key_overrides(&swap).is_empty());

        let mut conflict = BTreeMap::new();
        conflict.insert("toggle_help".to_owned(), "Enter".to_owned());
        let mut km2 = Keymap::default();
        let warnings = km2.apply_key_overrides(&conflict);
        assert!(warnings.iter().any(|w| w.contains("PrimaryAction")));
        assert!(warnings.iter().any(|w| w.contains("BackOut")));
    }
}
