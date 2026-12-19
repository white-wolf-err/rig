#![forbid(unsafe_code)]

pub mod keymap;
pub mod state;
pub mod theme;
pub mod update;
pub mod view;

pub use keymap::{
    Action, KEYBINDINGS, KeyBinding, KeyContext, footer_hints, help_sections, lookup_action,
};
pub use state::{AppState, FocusPane, ModalState};
pub use theme::{
    BUILTIN_THEMES, ColorDepth, ColorEnv, IconSet, PaletteSpec, ResolvedTheme, detect_color_depth,
    detect_icon_mode, resolve_theme,
};
pub use update::{Effect, Msg, update};
pub use view::view;
