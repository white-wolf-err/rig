use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::sync::Arc;

use compact_str::CompactString;
use rig_core::{
    Catalog, Package, PkgDetail, PkgKey, ProgressState, QueryAst, RepoSummary, Tab, TermSnapshot,
    TxPlan, TxRequest,
};
use tui_input::Input;

use crate::theme::{BUILTIN_THEMES, ColorDepth, IconSet, ResolvedTheme, resolve_theme};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusPane {
    List,
    Search,
}

/// Quick filter chips shown on the Remove tab (`M6`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RemoveFilter {
    #[default]
    All,
    Explicit,
    Orphans,
    Foreign,
}

impl RemoveFilter {
    pub const ALL: [Self; 4] = [Self::All, Self::Explicit, Self::Orphans, Self::Foreign];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Explicit => "Explicit",
            Self::Orphans => "Orphans",
            Self::Foreign => "Foreign",
        }
    }

    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::All => Self::Explicit,
            Self::Explicit => Self::Orphans,
            Self::Orphans => Self::Foreign,
            Self::Foreign => Self::All,
        }
    }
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
    pub origin_plan: Option<TxPlan>,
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
            origin_plan: None,
        }
    }
}

/// Dry-run confirmation modal (`Brief §7.4 #1` / `DESIGN.md §4.4`).
#[derive(Debug, Clone)]
pub struct ConfirmModalState {
    pub request: TxRequest,
    pub plan: TxPlan,
    pub protected_targets: Vec<PkgKey>,
    pub confirm_input: Input,
}

impl PartialEq for ConfirmModalState {
    fn eq(&self, other: &Self) -> bool {
        self.request == other.request
            && self.plan == other.plan
            && self.protected_targets == other.protected_targets
            && self.confirm_input.value() == other.confirm_input.value()
    }
}

impl Eq for ConfirmModalState {}

impl ConfirmModalState {
    #[must_use]
    pub fn requires_confirm_word(&self) -> bool {
        !self.protected_targets.is_empty()
    }

    #[must_use]
    pub fn can_confirm(&self) -> bool {
        if !self.plan.conflicts.is_empty() {
            return false;
        }
        if self.requires_confirm_word() {
            return self.confirm_input.value() == "CONFIRM";
        }
        true
    }
}

/// Masked privilege escalation modal (`Brief §5.4` / `RT-17`).
/// Never logs or exposes entered password text via `Debug`.
#[derive(Clone)]
pub struct PasswordModalState {
    pub prompt_title: String,
    pub error_banner: Option<String>,
    pub input: Input,
    pub pending_plan: TxPlan,
    pub pending_interactive: bool,
}

impl PartialEq for PasswordModalState {
    fn eq(&self, other: &Self) -> bool {
        self.prompt_title == other.prompt_title
            && self.error_banner == other.error_banner
            && self.input.value() == other.input.value()
            && self.pending_plan == other.pending_plan
            && self.pending_interactive == other.pending_interactive
    }
}

impl Eq for PasswordModalState {}

impl fmt::Debug for PasswordModalState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasswordModalState")
            .field("prompt_title", &self.prompt_title)
            .field("error_banner", &self.error_banner)
            .field("input", &"[REDACTED]")
            .field("pending_interactive", &self.pending_interactive)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModalState {
    Help,
    DetailOverlay,
    Confirm(Box<ConfirmModalState>),
    Password(Box<PasswordModalState>),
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
    pub catalog_loading: bool,
    pub sync_generation: u64,
    pub remove_filter: RemoveFilter,
    pub filtered: Vec<usize>,
    pub match_highlights: BTreeMap<usize, Vec<u32>>,
    pub search_generation: u64,
    pub search_running: bool,
    pub repo_counts: Vec<RepoSummary>,
    pub selected_idx: Option<usize>,
    pub marked: BTreeSet<PkgKey>,
    pub detail_cache: HashMap<PkgKey, PkgDetail>,
    pub detail_loading: Option<PkgKey>,
    pub planning: bool,
    pub last_exec_plan: Option<TxPlan>,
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
            catalog_loading: false,
            sync_generation: 0,
            remove_filter: RemoveFilter::All,
            filtered: Vec::new(),
            match_highlights: BTreeMap::new(),
            search_generation: 0,
            search_running: false,
            repo_counts: Vec::new(),
            selected_idx: None,
            marked: BTreeSet::new(),
            detail_cache: HashMap::new(),
            detail_loading: None,
            planning: false,
            last_exec_plan: None,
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

    #[must_use]
    pub fn selected_package(&self) -> Option<(usize, &Package)> {
        let row = self.selected_idx?;
        let pkg_idx = *self.filtered.get(row)?;
        self.catalog.packages.get(pkg_idx).map(|p| (pkg_idx, p))
    }
}
