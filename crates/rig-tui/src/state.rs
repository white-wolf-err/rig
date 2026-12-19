use std::collections::BTreeSet;
use std::sync::Arc;

use compact_str::CompactString;
use rig_core::{Catalog, PkgKey, QueryAst, RepoSummary, Tab};
use tui_input::Input;

use crate::theme::{BUILTIN_THEMES, ColorDepth, IconSet, ResolvedTheme, resolve_theme};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusPane {
    List,
    Search,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModalState {
    Help,
    DetailOverlay,
}

/// Single source of truth for the TEA UI state.
#[derive(Debug, Clone)]
pub struct AppState {
    pub active_tab: Tab,
    pub focus: FocusPane,
    pub modal: Option<ModalState>,
    pub distro_label: CompactString,
    pub backends_label: CompactString,
    pub catalog: Arc<Catalog>,
    pub repo_counts: Vec<RepoSummary>,
    pub selected_idx: Option<usize>,
    pub marked: BTreeSet<PkgKey>,
    pub search_input: Input,
    pub parsed_query: QueryAst,
    pub theme: ResolvedTheme,
    pub theme_index: usize,
    pub color_depth: ColorDepth,
    pub icons: IconSet,
    pub reduced_motion: bool,
    pub viewport: (u16, u16),
    pub status_notice: Option<String>,
    pub dirty: bool,
    pub should_quit: bool,
}

impl AppState {
    #[must_use]
    pub fn new(
        distro_label: impl Into<CompactString>,
        backends_label: impl Into<CompactString>,
        theme: ResolvedTheme,
        color_depth: ColorDepth,
        icons: IconSet,
        reduced_motion: bool,
    ) -> Self {
        let theme_index = BUILTIN_THEMES
            .iter()
            .position(|&id| id == theme.id)
            .unwrap_or(0);
        Self {
            active_tab: Tab::Install,
            focus: FocusPane::List,
            modal: None,
            distro_label: distro_label.into(),
            backends_label: backends_label.into(),
            catalog: Arc::new(Catalog::default()),
            repo_counts: Vec::new(),
            selected_idx: None,
            marked: BTreeSet::new(),
            search_input: Input::default(),
            parsed_query: QueryAst::default(),
            theme,
            theme_index,
            color_depth,
            icons,
            reduced_motion,
            viewport: (120, 40),
            status_notice: None,
            dirty: true,
            should_quit: false,
        }
    }

    pub fn cycle_theme(&mut self) {
        self.theme_index = (self.theme_index + 1) % BUILTIN_THEMES.len();
        let next_id = rig_core::ThemeId::parse(BUILTIN_THEMES[self.theme_index]);
        self.theme = resolve_theme(&next_id, self.color_depth);
    }
}
