use std::collections::BTreeSet;
use std::sync::Arc;

use compact_str::CompactString;
use rig_core::{Catalog, PkgKey, ProgressState, QueryAst, RepoSummary, Tab, TermSnapshot};
use tui_input::Input;

use crate::theme::{BUILTIN_THEMES, ColorDepth, IconSet, ResolvedTheme, resolve_theme};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusPane {
    List,
    Search,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecCompletion {
    pub exit_code: Option<i32>,
    pub interrupted: bool,
    pub success: bool,
    pub tail_lines: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecModalState {
    pub command_label: String,
    pub running: bool,
    pub interactive: bool,
    pub term_expanded: bool,
    pub scroll_offset: usize,
    pub spinner_frame: usize,
    pub progress: ProgressState,
    pub term_snapshot: Option<Arc<TermSnapshot>>,
    pub completion: Option<ExecCompletion>,
}

impl ExecModalState {
    #[must_use]
    pub fn new(command_label: String, interactive: bool) -> Self {
        let mut progress = ProgressState::new(None);
        progress.phases[0].status =
            rig_core::PhaseStatus::Active(rig_core::ProgressSignal::Indeterminate {
                label: CompactString::from("Running in PTY (indeterminate)"),
            });
        Self {
            command_label,
            running: true,
            interactive,
            term_expanded: true,
            scroll_offset: 0,
            spinner_frame: 0,
            progress,
            term_snapshot: None,
            completion: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModalState {
    Help,
    DetailOverlay,
    Exec(Box<ExecModalState>),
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

    #[must_use]
    pub fn has_running_exec(&self) -> bool {
        matches!(&self.modal, Some(ModalState::Exec(e)) if e.running)
    }
}
