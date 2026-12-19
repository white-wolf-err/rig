#![forbid(unsafe_code)]

pub mod keymap;
pub mod progress_view;
pub mod state;
pub mod term_pane;
pub mod theme;
pub mod update;
pub mod view;

pub use keymap::{
    Action, KEYBINDINGS, KeyBinding, KeyContext, footer_hints, help_sections, lookup_action,
};
pub use progress_view::{exec_term_inner_size, format_subcell_bar};
pub use state::{AppState, ExecCompletion, ExecModalState, FocusPane, ModalState};
pub use term_pane::TermPaneWidget;
pub use theme::{
    BUILTIN_THEMES, ColorDepth, ColorEnv, IconSet, PaletteSpec, ResolvedTheme, detect_color_depth,
    detect_icon_mode, resolve_theme,
};
pub use update::{Effect, Msg, update};
pub use view::view;
