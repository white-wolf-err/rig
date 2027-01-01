#![forbid(unsafe_code)]

pub mod keymap;
pub mod pkgbuild;
pub mod progress_view;
pub mod search;
pub mod state;
pub mod term_pane;
pub mod theme;
pub mod update;
pub mod view;

pub use keymap::{
    Action, KEYBINDINGS, KeyBinding, KeyContext, Keymap, ResolvedKeyBinding, footer_hints,
    format_key_event, help_sections, lookup_action, parse_key_spec,
};
pub use pkgbuild::{
    DiffLine, DiffLineKind, PkgbuildDiff, PkgbuildNote, compute_unified_diff, scan_pkgbuild_notes,
};
pub use progress_view::{
    exec_term_inner_size, exec_term_inner_size_for, format_speed_sparkline, format_subcell_bar,
};
pub use search::{
    NucleoSearchEngine, SearchEngine, SearchOutcome, filter_indices, filter_indices_with_chip,
    filter_indices_with_remove, matches_chip_filter, matches_remove_filter,
    matches_tab_and_filters,
};
pub use state::{
    AddRepoModalState, AppState, AurCatalogState, AurHelperPickerState, CatalogCounts, ChipFilter,
    CleanCategoryId, CleanItemSummary, CleanModalState, CleanReportSnapshot, ConfirmModalState,
    ExecCompletion, ExecModalState, FlatpakCatalogState, FocusPane, MAX_DETAIL_CACHE_ENTRIES,
    MissingSourceModalState, ModalState, PasswordBuffer, PasswordModalState, PkgbuildModalState,
    RemoveFilter, SettingId, SettingsModalState, SnapCatalogState, SourceStatus, StatusModalState,
    SystemStatusSnapshot,
};
pub use term_pane::TermPaneWidget;
pub use theme::{
    BUILTIN_THEMES, ColorDepth, ColorEnv, IconSet, PaletteSpec, ResolvedTheme, ThemeOverride,
    builtin_palette, contrast_ratio, detect_color_depth, detect_icon_mode, parse_hex_rgb,
    resolve_custom_theme, resolve_theme, rgb_to_xterm256, theme_contrast_warnings,
};
pub use update::{Effect, Msg, SettingChange, update};
pub use view::{
    ChipHit, HitTarget, LayoutBreakpoint, LayoutRects, TabHit, confirm_max_scroll,
    detail_max_scroll, hit_test, pkgbuild_max_scroll, point_in_detail_pane, view,
};
