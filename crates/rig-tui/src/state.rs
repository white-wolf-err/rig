use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt;
use std::sync::Arc;

use compact_str::CompactString;
use rig_core::config::{
    AskpassMode, AurHelperMode, ColorMode, EscalatorMode, ExecMode, FetchPolicy,
    FlatpakDefaultScope, IconMode, MissingSourceKind, UpdateSchedule,
};
use rig_core::{
    AppliedChange, ByteSize, Catalog, Config, HostRepoCaps, Package, PkgDetail, PkgKey,
    PlannedRepoCommand, ProgressState, QueryAst, RepoSummary, SearchConfig, Tab, TermSnapshot,
    TxPlan, TxRequest,
};
use tui_input::Input;
use zeroize::{Zeroize, Zeroizing};

use crate::keymap::Keymap;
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

const INITIAL_SECRET_CAP: usize = 256;

/// Zeroizing single-line secret buffer that wipes memory on reset, shrink, growth, and drop.
/// Never exposes plaintext via `Debug`.
#[derive(Clone)]
pub struct PasswordBuffer {
    buf: Zeroizing<String>,
    cursor: usize, // char index in 0..=char_len
}

impl Default for PasswordBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl PartialEq for PasswordBuffer {
    fn eq(&self, other: &Self) -> bool {
        self.buf.as_str() == other.buf.as_str() && self.cursor == other.cursor
    }
}

impl Eq for PasswordBuffer {}

impl fmt::Debug for PasswordBuffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl PasswordBuffer {
    #[must_use]
    pub fn new() -> Self {
        Self {
            buf: Zeroizing::new(String::with_capacity(INITIAL_SECRET_CAP)),
            cursor: 0,
        }
    }

    #[must_use]
    pub fn char_count(&self) -> usize {
        self.buf.chars().count()
    }

    #[must_use]
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    fn byte_index_for_char(&self, char_idx: usize) -> usize {
        self.buf
            .char_indices()
            .nth(char_idx)
            .map_or(self.buf.len(), |(b, _)| b)
    }

    fn replace_contents(&mut self, next: Zeroizing<String>, next_cursor: usize) {
        let mut old = std::mem::replace(&mut self.buf, next);
        old.zeroize();
        self.cursor = next_cursor;
    }

    pub fn insert_char(&mut self, ch: char) {
        let needed = self.buf.len() + ch.len_utf8();
        let byte_idx = self.byte_index_for_char(self.cursor);
        if needed > self.buf.capacity() {
            // Grow explicitly so the old heap buffer is zeroized before freeing.
            let new_cap = (self.buf.capacity().max(INITIAL_SECRET_CAP) * 2).max(needed);
            let mut next = Zeroizing::new(String::with_capacity(new_cap));
            next.push_str(&self.buf[..byte_idx]);
            next.push(ch);
            next.push_str(&self.buf[byte_idx..]);
            self.replace_contents(next, self.cursor + 1);
        } else {
            self.buf.insert(byte_idx, ch);
            self.cursor += 1;
        }
    }

    pub fn delete_prev_char(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let prev_idx = self.byte_index_for_char(self.cursor - 1);
        let cur_idx = self.byte_index_for_char(self.cursor);
        let mut next = Zeroizing::new(String::with_capacity(
            self.buf.capacity().max(INITIAL_SECRET_CAP),
        ));
        next.push_str(&self.buf[..prev_idx]);
        next.push_str(&self.buf[cur_idx..]);
        self.replace_contents(next, self.cursor - 1);
    }

    pub fn delete_next_char(&mut self) {
        let total = self.char_count();
        if self.cursor >= total {
            return;
        }
        let cur_idx = self.byte_index_for_char(self.cursor);
        let next_idx = self.byte_index_for_char(self.cursor + 1);
        let mut next = Zeroizing::new(String::with_capacity(
            self.buf.capacity().max(INITIAL_SECRET_CAP),
        ));
        next.push_str(&self.buf[..cur_idx]);
        next.push_str(&self.buf[next_idx..]);
        self.replace_contents(next, self.cursor);
    }

    pub fn delete_prev_word(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let end_b = self.byte_index_for_char(self.cursor);
        let prefix = &self.buf[..end_b];
        let mut new_end_b = end_b;
        let mut saw_non_ws = false;
        for (idx, ch) in prefix.char_indices().rev() {
            if ch.is_whitespace() {
                if saw_non_ws {
                    break;
                }
                new_end_b = idx;
            } else {
                saw_non_ws = true;
                new_end_b = idx;
            }
        }
        let new_cursor = self.buf[..new_end_b].chars().count();
        let mut next = Zeroizing::new(String::with_capacity(
            self.buf.capacity().max(INITIAL_SECRET_CAP),
        ));
        next.push_str(&self.buf[..new_end_b]);
        next.push_str(&self.buf[end_b..]);
        self.replace_contents(next, new_cursor);
    }

    pub fn delete_from_start(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let cur_idx = self.byte_index_for_char(self.cursor);
        let mut next = Zeroizing::new(String::with_capacity(
            self.buf.capacity().max(INITIAL_SECRET_CAP),
        ));
        next.push_str(&self.buf[cur_idx..]);
        self.replace_contents(next, 0);
    }

    pub fn move_left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub fn move_right(&mut self) {
        let max = self.char_count();
        if self.cursor < max {
            self.cursor += 1;
        }
    }

    pub fn move_start(&mut self) {
        self.cursor = 0;
    }

    pub fn move_end(&mut self) {
        self.cursor = self.char_count();
    }

    pub fn reset(&mut self) {
        self.buf.zeroize();
        self.cursor = 0;
    }

    /// Moves the `Zeroizing<String>` out without creating a plain `String` clone.
    pub fn take(&mut self) -> Zeroizing<String> {
        self.cursor = 0;
        std::mem::replace(
            &mut self.buf,
            Zeroizing::new(String::with_capacity(INITIAL_SECRET_CAP)),
        )
    }

    #[cfg(test)]
    pub(crate) fn expose_for_test(&self) -> &str {
        self.buf.as_str()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecCompletion {
    pub exit_code: Option<i32>,
    pub interrupted: bool,
    pub success: bool,
    pub tail_lines: Vec<String>,
    pub applied: Vec<AppliedChange>,
    pub download_size: Option<ByteSize>,
    pub net_size_delta: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecModalState {
    pub command_label: String,
    pub running: bool,
    pub interactive: bool,
    pub term_expanded: bool,
    pub full_log_view: bool,
    pub confirm_cancel: bool,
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
            full_log_view: false,
            confirm_cancel: false,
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
    pub scroll_offset: usize,
    pub default_interactive: bool,
}

impl PartialEq for ConfirmModalState {
    fn eq(&self, other: &Self) -> bool {
        self.request == other.request
            && self.plan == other.plan
            && self.protected_targets == other.protected_targets
            && self.confirm_input.value() == other.confirm_input.value()
            && self.scroll_offset == other.scroll_offset
            && self.default_interactive == other.default_interactive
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
/// Never logs or exposes entered password text via `Debug`, and zeroizes on reset/drop.
#[derive(Clone)]
pub struct PasswordModalState {
    pub prompt_title: String,
    pub error_banner: Option<String>,
    pub input: PasswordBuffer,
    pub pending_plan: TxPlan,
    pub pending_interactive: bool,
}

impl PartialEq for PasswordModalState {
    fn eq(&self, other: &Self) -> bool {
        self.prompt_title == other.prompt_title
            && self.error_banner == other.error_banner
            && self.input == other.input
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

/// Real availability state for optional sources (`AUR` helper on Arch, `Flatpak` on Linux).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceStatus {
    /// `true` once populated by runtime probing (keeps layout-only unit/snapshot tests clean).
    pub populated: bool,
    pub is_arch: bool,
    pub has_paru: bool,
    pub has_yay: bool,
    pub aur_mode: AurHelperMode,
    pub active_aur_helper: Option<CompactString>,
    pub has_flatpak: bool,
    pub has_snap: bool,
    pub ignore_missing_aur_helper: bool,
    pub ignore_missing_flatpak: bool,
}

impl SourceStatus {
    #[must_use]
    pub fn aur_missing(&self) -> bool {
        self.populated
            && self.is_arch
            && self.aur_mode != AurHelperMode::None
            && self.active_aur_helper.is_none()
    }

    #[must_use]
    pub fn flatpak_missing(&self) -> bool {
        self.populated && !self.has_flatpak
    }

    #[must_use]
    pub fn unignored_missing(&self) -> Vec<MissingSourceKind> {
        let mut out = Vec::new();
        if self.aur_missing() && !self.ignore_missing_aur_helper {
            out.push(MissingSourceKind::AurHelper);
        }
        if self.flatpak_missing() && !self.ignore_missing_flatpak {
            out.push(MissingSourceKind::Flatpak);
        }
        out
    }

    #[must_use]
    pub fn aur_badge(&self) -> Option<(CompactString, bool)> {
        if !self.populated || !self.is_arch {
            return None;
        }
        if let Some(h) = &self.active_aur_helper {
            return Some((CompactString::new(format!("aur:{h}")), false));
        }
        if self.aur_mode == AurHelperMode::None {
            return Some((CompactString::const_new("aur:off"), false));
        }
        Some((CompactString::const_new("aur:missing"), true))
    }

    #[must_use]
    pub fn flatpak_badge(&self) -> Option<(CompactString, bool)> {
        if !self.populated {
            return None;
        }
        if self.has_flatpak {
            Some((CompactString::const_new("flatpak"), false))
        } else {
            Some((CompactString::const_new("flatpak:missing"), true))
        }
    }

    #[must_use]
    pub fn snap_badge(&self) -> Option<(CompactString, bool)> {
        if !self.populated || !self.has_snap {
            return None;
        }
        Some((CompactString::const_new("snap"), false))
    }
}

/// Interactive prompt shown when an optional source (AUR helper or Flatpak) is missing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingSourceModalState {
    pub kind: MissingSourceKind,
    /// `0` = `paru`, `1` = `yay` (used only when `kind == MissingSourceKind::AurHelper`).
    pub selected_helper: u8,
    /// Whether the selected AUR helper package exists in an enabled sync repo (never guessed).
    pub aur_in_repo: bool,
    pub remaining: Vec<MissingSourceKind>,
}

impl MissingSourceModalState {
    #[must_use]
    pub fn chosen_aur_mode(&self) -> AurHelperMode {
        if self.selected_helper == 0 {
            AurHelperMode::Paru
        } else {
            AurHelperMode::Yay
        }
    }
}

/// Interactive AUR helper chooser (`auto`, `paru`, `yay`, `none`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AurHelperPickerState {
    pub selected: usize,
}

/// Real persisted settings exposed in the `,` Settings modal (zero fake options).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingId {
    Theme,
    Color,
    Icons,
    ReducedMotion,
    ShowTerminalPane,
    DefaultExecMode,
    PrivilegeEscalator,
    SudoAskpassMode,
    SudoLoop,
    AurHelper,
    AurFetchPolicy,
    AurEagerPreload,
    PkgbuildReview,
    IgnoreMissingAurHelper,
    FlatpakFetchPolicy,
    FlatpakDefaultScope,
    IgnoreMissingFlatpak,
    SnapFetchPolicy,
    CacheTtlHours,
    UpdateSchedule,
    UpdateGuidedChecklist,
    UpdateBackgroundWarmup,
    TerminalProgress,
    TerminalOsc52,
    ScrollbackRows,
    SearchSmartCase,
    SearchNormalizeLatin,
}

impl SettingId {
    pub const SCROLLBACK_PRESETS: [usize; 6] = [1_000, 2_000, 5_000, 10_000, 20_000, 50_000];
    pub const CACHE_TTL_PRESETS: [u32; 4] = [12, 24, 48, 168];

    #[must_use]
    pub fn visible_for(is_arch: bool) -> Vec<Self> {
        let status = SourceStatus {
            is_arch,
            ..SourceStatus::default()
        };
        Self::visible_for_status(&status)
    }

    #[must_use]
    pub fn visible_for_status(status: &SourceStatus) -> Vec<Self> {
        let mut items = vec![
            Self::Theme,
            Self::Color,
            Self::Icons,
            Self::ReducedMotion,
            Self::ShowTerminalPane,
            Self::DefaultExecMode,
            Self::PrivilegeEscalator,
            Self::SudoAskpassMode,
            Self::SudoLoop,
        ];
        if status.is_arch {
            items.push(Self::AurHelper);
            items.push(Self::AurFetchPolicy);
            items.push(Self::AurEagerPreload);
            items.push(Self::PkgbuildReview);
            if status.aur_missing() || status.ignore_missing_aur_helper {
                items.push(Self::IgnoreMissingAurHelper);
            }
        }
        if status.has_flatpak {
            items.push(Self::FlatpakFetchPolicy);
            items.push(Self::FlatpakDefaultScope);
        }
        if status.flatpak_missing() || status.ignore_missing_flatpak {
            items.push(Self::IgnoreMissingFlatpak);
        }
        if status.has_snap {
            items.push(Self::SnapFetchPolicy);
        }
        if status.is_arch || status.has_flatpak || status.has_snap {
            items.push(Self::CacheTtlHours);
        }
        items.extend([
            Self::UpdateSchedule,
            Self::UpdateGuidedChecklist,
            Self::UpdateBackgroundWarmup,
            Self::TerminalProgress,
            Self::TerminalOsc52,
            Self::ScrollbackRows,
            Self::SearchSmartCase,
            Self::SearchNormalizeLatin,
        ]);
        items
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Theme => "Theme",
            Self::Color => "Color output",
            Self::Icons => "Icons",
            Self::ReducedMotion => "Reduced motion",
            Self::ShowTerminalPane => "Show terminal pane",
            Self::DefaultExecMode => "Default exec mode",
            Self::PrivilegeEscalator => "Privilege escalator",
            Self::SudoAskpassMode => "Sudo askpass mode",
            Self::SudoLoop => "Sudo keepalive loop",
            Self::AurHelper => "AUR helper",
            Self::AurFetchPolicy => "AUR fetch policy",
            Self::AurEagerPreload => "AUR eager preload",
            Self::PkgbuildReview => "PKGBUILD review",
            Self::IgnoreMissingAurHelper => "Ignore missing AUR",
            Self::FlatpakFetchPolicy => "Flatpak fetch policy",
            Self::FlatpakDefaultScope => "Flatpak default scope",
            Self::IgnoreMissingFlatpak => "Ignore missing Flatpak",
            Self::SnapFetchPolicy => "Snap fetch policy",
            Self::CacheTtlHours => "Catalog cache TTL",
            Self::UpdateSchedule => "Update check schedule",
            Self::UpdateGuidedChecklist => "Update checklist",
            Self::UpdateBackgroundWarmup => "Startup cache warm-up",
            Self::TerminalProgress => "Terminal progress",
            Self::TerminalOsc52 => "Clipboard copy (OSC 52)",
            Self::ScrollbackRows => "PTY scrollback rows",
            Self::SearchSmartCase => "Search smart case",
            Self::SearchNormalizeLatin => "Search normalize latin",
        }
    }

    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::Theme => "Color palette (cycles built-in themes; saved to config.toml)",
            Self::Color => "Color output policy: auto, always, or never",
            Self::Icons => "Icon set: auto, unicode, ascii, or nerd (opt-in)",
            Self::ReducedMotion => "Disable spinner and animation motion",
            Self::ShowTerminalPane => "Expand live PTY terminal by default while running",
            Self::DefaultExecMode => "Start transactions non-interactive or interactive",
            Self::PrivilegeEscalator => "Privilege tool preference: auto, sudo, or doas",
            Self::SudoAskpassMode => "Password prompt mode: pty (native) or socket (askpass)",
            Self::SudoLoop => "Refresh sudo ticket during long mixed builds (no secrets stored)",
            Self::AurHelper => "Preferred AUR helper (Arch): auto, paru, yay, or none",
            Self::AurFetchPolicy => "AUR catalog lookup mode: cached or live",
            Self::AurEagerPreload => "Preload AUR catalog automatically after TUI startup",
            Self::PkgbuildReview => "Gate AUR installs on PKGBUILD review/diff before executing",
            Self::IgnoreMissingAurHelper => "Silence the startup prompt when paru/yay is missing",
            Self::FlatpakFetchPolicy => "Flatpak catalog lookup mode: cached or live",
            Self::FlatpakDefaultScope => "Default scope for Flatpak installs: user or system",
            Self::IgnoreMissingFlatpak => "Silence the startup prompt when Flatpak is missing",
            Self::SnapFetchPolicy => "Snap catalog lookup mode: cached or live",
            Self::CacheTtlHours => "Freshness window for AUR/Flatpak catalog caches (12h-7d)",
            Self::UpdateSchedule => "Update check cadence: off, weekly, twice-weekly, or daily",
            Self::UpdateGuidedChecklist => "Show news/config/orphan/reboot checks around updates",
            Self::UpdateBackgroundWarmup => "Warm stale user-owned caches after TUI startup",
            Self::TerminalProgress => "Emit OSC 9;4 progress bar in supporting terminals",
            Self::TerminalOsc52 => "Copy package/command with y/Y via OSC 52",
            Self::ScrollbackRows => "Bounded finalized rows retained per transaction",
            Self::SearchSmartCase => "Case-insensitive search unless query has uppercase",
            Self::SearchNormalizeLatin => "Fold Latin accents during fuzzy matching",
        }
    }
}

/// Interactive Settings modal state (`,`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SettingsModalState {
    pub selected: usize,
}

/// Interactive Add Custom Repository modal state (`a`).
#[derive(Debug, Clone)]
pub struct AddRepoModalState {
    pub input: Input,
    pub preview: Result<PlannedRepoCommand, String>,
}

impl PartialEq for AddRepoModalState {
    fn eq(&self, other: &Self) -> bool {
        self.input.value() == other.input.value() && self.preview == other.preview
    }
}

impl Eq for AddRepoModalState {}

/// Interactive AUR `PKGBUILD` review and unified-diff modal (`v`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PkgbuildModalState {
    pub pkg_name: String,
    pub aur_targets: Vec<String>,
    pub target_idx: usize,
    pub loading: bool,
    pub error: Option<String>,
    pub content: Option<String>,
    pub previous: Option<String>,
    pub show_diff: bool,
    pub scroll_offset: usize,
    pub return_confirm: Option<Box<ConfirmModalState>>,
    pub pending_exec_interactive: Option<bool>,
    pub baseline_saved: bool,
}

/// Real OS & package metrics displayed in the TUI `S` Status modal (zero I/O in `rig-tui`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemStatusSnapshot {
    pub distro: String,
    pub kernel: Option<String>,
    pub backend_label: String,
    pub network_summary: String,
    pub native_total: usize,
    pub official: usize,
    pub foreign: usize,
    pub is_arch: bool,
    pub explicit: usize,
    pub deps: usize,
    pub orphans: usize,
    pub flatpak_apps_system: Option<usize>,
    pub flatpak_apps_user: Option<usize>,
    pub flatpak_runtimes: Option<usize>,
    pub snap_installed: Option<usize>,
    pub installed_bytes: Option<u64>,
    pub measured_size_count: usize,
    pub top_largest: Vec<(String, u64)>,
    pub updates_checked: bool,
    pub updates_native: Option<usize>,
    pub updates_aur: Option<usize>,
    pub updates_flatpak: Option<usize>,
    pub updates_snap: Option<usize>,
    pub locks_summary: String,
    pub cache_label: Option<String>,
    pub config_drift: Option<(String, usize)>,
    pub reboot_note: Option<String>,
    pub last_tx: Option<String>,
}

/// Interactive system Status / Metrics overlay state (`S`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StatusModalState {
    pub loading: bool,
    pub snapshot: Option<Box<SystemStatusSnapshot>>,
    pub error: Option<String>,
}

/// Cleanup categories selectable in the Maintenance / Clean overlay (opened via `c` in Status).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CleanCategoryId {
    NativeCache,
    UninstalledCache,
    Orphans,
    AurCache,
    FlatpakUnused,
    RigCache,
}

/// Real measured cleanup status for a single category (zero fake estimates).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanItemSummary {
    pub id: CleanCategoryId,
    pub label: String,
    pub available: bool,
    pub reclaimable_bytes: Option<u64>,
    pub exact_reclaimable: bool,
    pub item_count: Option<usize>,
    pub needs_root: bool,
    pub note: Option<String>,
}

/// Read-only cleanup inspection snapshot passed into the pure TUI modal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CleanReportSnapshot {
    pub keep: usize,
    pub items: Vec<CleanItemSummary>,
    pub snap_note: Option<String>,
}

/// Interactive Maintenance / Clean overlay state (`S` -> `c`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CleanModalState {
    pub loading: bool,
    pub report: Option<Box<CleanReportSnapshot>>,
    pub selected: usize,
    pub checked: BTreeSet<CleanCategoryId>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModalState {
    Help,
    DetailOverlay,
    Confirm(Box<ConfirmModalState>),
    Password(Box<PasswordModalState>),
    Exec(Box<ExecModalState>),
    MissingSource(MissingSourceModalState),
    AurHelperPicker(AurHelperPickerState),
    Settings(SettingsModalState),
    AddRepo(AddRepoModalState),
    Pkgbuild(Box<PkgbuildModalState>),
    Status(StatusModalState),
    Clean(CleanModalState),
}

/// Precomputed real counts derived from the loaded `Catalog` (recomputed only on data change).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CatalogCounts {
    pub total: usize,
    pub installed: usize,
    pub updates: usize,
    pub explicit: usize,
    pub orphans: usize,
    pub foreign: usize,
}

impl CatalogCounts {
    #[must_use]
    pub fn from_catalog(catalog: &Catalog) -> Self {
        let mut counts = Self {
            total: catalog.packages.len(),
            ..Self::default()
        };
        for pkg in &catalog.packages {
            if pkg.installed {
                counts.installed += 1;
                if pkg.explicit {
                    counts.explicit += 1;
                }
            }
            if pkg.has_update {
                counts.updates += 1;
            }
            if pkg.orphan {
                counts.orphans += 1;
            }
            if pkg.foreign {
                counts.foreign += 1;
            }
        }
        counts
    }
}

/// Horizontal quick filter chips navigated with `h`/`l` (or `←`/`→`) in the `Filter [h/l]` bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChipFilter {
    All,
    Installed,
    Updates,
    NotInstalled,
    Explicit,
    Orphans,
    Foreign,
    Repo(CompactString),
    Aur,
    Flatpak,
    Snap,
}

impl ChipFilter {
    #[must_use]
    pub fn label(&self) -> CompactString {
        match self {
            Self::All => CompactString::const_new("All"),
            Self::Installed => CompactString::const_new("Installed"),
            Self::Updates => CompactString::const_new("Updates"),
            Self::NotInstalled => CompactString::const_new("Not Installed"),
            Self::Explicit => CompactString::const_new("Explicit"),
            Self::Orphans => CompactString::const_new("Orphans"),
            Self::Foreign => CompactString::const_new("Foreign"),
            Self::Repo(repo) => repo.clone(),
            Self::Aur => CompactString::const_new("AUR"),
            Self::Flatpak => CompactString::const_new("Flatpak"),
            Self::Snap => CompactString::const_new("Snap"),
        }
    }
}

/// Lazy loading state for the full AUR package list (~130k entries from `aur.archlinux.org`).
/// Stays `Idle` until the user navigates into the `AUR` chip on the Install tab (or `rig --aur`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum AurCatalogState {
    #[default]
    Idle,
    Loading {
        phase: String,
        bytes_done: Option<u64>,
        bytes_total: Option<u64>,
    },
    Ready {
        count: usize,
        from_stale_cache: bool,
        offline_reason: Option<String>,
    },
    Failed {
        reason: String,
        has_installed_aur: bool,
    },
}

/// Lazy loading state for the full Flatpak application catalog (`flatpak remote-ls`).
/// Stays `Idle` until the user navigates into the `Flatpak` chip on the Install tab.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum FlatpakCatalogState {
    #[default]
    Idle,
    Loading {
        phase: String,
    },
    Ready {
        count: usize,
        from_stale_cache: bool,
        offline_reason: Option<String>,
    },
    Failed {
        reason: String,
        has_installed_flatpak: bool,
    },
}

/// Lazy loading state for the Snap Store featured listing (`snap find`).
/// Stays `Idle` until the user navigates into the `Snap` chip on the Install tab.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SnapCatalogState {
    #[default]
    Idle,
    Loading {
        phase: String,
    },
    Ready {
        count: usize,
    },
    Failed {
        reason: String,
        has_installed_snap: bool,
    },
}

pub const MAX_DETAIL_CACHE_ENTRIES: usize = 512;

/// Single source of truth for the TEA UI state.
#[derive(Debug, Clone)]
pub struct AppState {
    pub active_tab: Tab,
    pub focus: FocusPane,
    pub modal: Option<ModalState>,
    pub distro_label: CompactString,
    pub backends_label: CompactString,
    pub has_aur_helper: bool,
    pub aur_catalog_state: AurCatalogState,
    pub has_flatpak: bool,
    pub flatpak_catalog_state: FlatpakCatalogState,
    pub has_snap: bool,
    pub snap_catalog_state: SnapCatalogState,
    pub repo_caps: HostRepoCaps,
    pub source_status: SourceStatus,
    pub catalog: Arc<Catalog>,
    pub catalog_id: u64,
    pub counts: CatalogCounts,
    pub catalog_loading: bool,
    pub sync_generation: u64,
    pub remove_filter: RemoveFilter,
    pub active_chip: ChipFilter,
    pub available_chips: Vec<ChipFilter>,
    pub filtered: Vec<usize>,
    pub match_highlights: BTreeMap<usize, Vec<u32>>,
    pub search_generation: u64,
    pub search_running: bool,
    pub repo_counts: Vec<RepoSummary>,
    pub selected_idx: Option<usize>,
    pub detail_scroll: usize,
    pub marked: BTreeSet<PkgKey>,
    pub queue_size_cache: Option<ByteSize>,
    pub detail_cache: HashMap<PkgKey, PkgDetail>,
    pub detail_cache_order: VecDeque<PkgKey>,
    pub detail_loading: Option<PkgKey>,
    pub planning: bool,
    pub last_exec_plan: Option<TxPlan>,
    pub search_input: Input,
    pub parsed_query: QueryAst,
    pub search_config: SearchConfig,
    pub keymap: Keymap,
    pub show_terminal_pane: bool,
    pub terminal_progress: bool,
    pub terminal_osc52: bool,
    pub pkgbuild_review: bool,
    pub default_exec_mode: ExecMode,
    pub privilege_escalator: EscalatorMode,
    pub sudo_askpass_mode: AskpassMode,
    pub sudo_loop: bool,
    pub aur_fetch_policy: FetchPolicy,
    pub aur_eager_preload: bool,
    pub flatpak_fetch_policy: FetchPolicy,
    pub flatpak_default_scope: FlatpakDefaultScope,
    pub snap_fetch_policy: FetchPolicy,
    pub cache_ttl_hours: u32,
    pub update_schedule: UpdateSchedule,
    pub update_guided_checklist: bool,
    pub update_background_warmup: bool,
    pub scrollback_rows: usize,
    pub remove_flags: Vec<String>,
    pub theme: ResolvedTheme,
    pub theme_index: usize,
    pub color_mode: ColorMode,
    pub color_depth: ColorDepth,
    pub detected_color_depth: ColorDepth,
    pub icon_mode: IconMode,
    pub icons: IconSet,
    pub reduced_motion: bool,
    pub spinner_frame: usize,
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
        let mut state = Self {
            active_tab: Tab::Install,
            focus: FocusPane::List,
            modal: None,
            distro_label: distro_label.into(),
            backends_label: backends_label.into(),
            has_aur_helper: false,
            aur_catalog_state: AurCatalogState::Idle,
            has_flatpak: false,
            flatpak_catalog_state: FlatpakCatalogState::Idle,
            has_snap: false,
            snap_catalog_state: SnapCatalogState::Idle,
            repo_caps: HostRepoCaps::default(),
            source_status: SourceStatus::default(),
            catalog: Arc::new(Catalog::default()),
            catalog_id: 0,
            counts: CatalogCounts::default(),
            catalog_loading: false,
            sync_generation: 0,
            remove_filter: RemoveFilter::All,
            active_chip: ChipFilter::All,
            available_chips: Vec::new(),
            filtered: Vec::new(),
            match_highlights: BTreeMap::new(),
            search_generation: 0,
            search_running: false,
            repo_counts: Vec::new(),
            selected_idx: None,
            detail_scroll: 0,
            marked: BTreeSet::new(),
            queue_size_cache: None,
            detail_cache: HashMap::new(),
            detail_cache_order: VecDeque::new(),
            detail_loading: None,
            planning: false,
            last_exec_plan: None,
            search_input: Input::default(),
            parsed_query: QueryAst::default(),
            search_config: SearchConfig::default(),
            keymap: Keymap::default(),
            show_terminal_pane: true,
            terminal_progress: true,
            terminal_osc52: true,
            pkgbuild_review: false,
            default_exec_mode: ExecMode::NonInteractive,
            privilege_escalator: EscalatorMode::Auto,
            sudo_askpass_mode: AskpassMode::Pty,
            sudo_loop: false,
            aur_fetch_policy: FetchPolicy::Cached,
            aur_eager_preload: false,
            flatpak_fetch_policy: FetchPolicy::Cached,
            flatpak_default_scope: FlatpakDefaultScope::User,
            snap_fetch_policy: FetchPolicy::Cached,
            cache_ttl_hours: 24,
            update_schedule: UpdateSchedule::Off,
            update_guided_checklist: true,
            update_background_warmup: false,
            scrollback_rows: 5_000,
            remove_flags: Vec::new(),
            theme,
            theme_index,
            color_mode: ColorMode::Auto,
            color_depth,
            detected_color_depth: color_depth,
            icon_mode: icons.kind,
            icons,
            reduced_motion,
            spinner_frame: 0,
            viewport: (120, 40),
            status_notice: None,
            dirty: true,
            should_quit: false,
        };
        state.recompute_chips();
        state
    }

    /// Wires behavioral `[general]`, `[search]`, and `[keys]` settings from `Config`.
    /// Returns any human-readable warnings produced while parsing `[keys]` overrides.
    pub fn apply_config(&mut self, cfg: &Config) -> Vec<String> {
        self.reduced_motion = cfg.general.reduced_motion;
        self.color_mode = cfg.general.color;
        self.show_terminal_pane = cfg.general.show_terminal_pane;
        self.terminal_progress = cfg.general.terminal_progress;
        self.terminal_osc52 = cfg.general.terminal_osc52;
        self.pkgbuild_review = cfg.general.pkgbuild_review;
        self.default_exec_mode = cfg.general.default_exec_mode;
        self.privilege_escalator = cfg.general.privilege_escalator;
        self.sudo_askpass_mode = cfg.general.sudo_askpass_mode;
        self.sudo_loop = cfg.general.sudo_loop;
        self.aur_fetch_policy = cfg.general.aur_fetch_policy;
        self.aur_eager_preload = cfg.general.aur_eager_preload;
        self.flatpak_fetch_policy = cfg.general.flatpak_fetch_policy;
        self.flatpak_default_scope = cfg.general.flatpak_default_scope;
        self.snap_fetch_policy = cfg.general.snap_fetch_policy;
        self.cache_ttl_hours = cfg.general.cache_ttl_hours;
        self.update_schedule = cfg.updates.schedule.clone();
        self.update_guided_checklist = cfg.updates.guided_checklist;
        self.update_background_warmup = cfg.updates.background_warmup;
        self.scrollback_rows = cfg.general.scrollback_rows;
        self.icon_mode = cfg.general.icons;
        self.remove_flags = cfg.general.remove_flags.clone();
        self.search_config = cfg.search.clone();
        self.source_status.aur_mode = cfg.general.aur_helper;
        self.source_status.ignore_missing_aur_helper = cfg.general.ignore_missing_aur_helper;
        self.source_status.ignore_missing_flatpak = cfg.general.ignore_missing_flatpak;
        let warnings = self.keymap.apply_key_overrides(&cfg.keys);
        self.dirty = true;
        warnings
    }

    /// Inserts `detail` into the bounded LRU-like detail cache (`P-09`).
    pub fn insert_detail_cache(&mut self, key: PkgKey, detail: PkgDetail) {
        if let Some(pos) = self.detail_cache_order.iter().position(|k| k == &key) {
            self.detail_cache_order.remove(pos);
        }
        self.detail_cache_order.push_back(key.clone());
        self.detail_cache.insert(key, detail);
        while self.detail_cache_order.len() > MAX_DETAIL_CACHE_ENTRIES {
            if let Some(evicted) = self.detail_cache_order.pop_front() {
                self.detail_cache.remove(&evicted);
            }
        }
    }

    pub fn clear_detail_cache(&mut self) {
        self.detail_cache.clear();
        self.detail_cache_order.clear();
    }

    pub fn bump_catalog_id(&mut self) {
        self.catalog_id = self.catalog_id.wrapping_add(1);
    }

    pub fn recompute_queue_size(&mut self) {
        if self.marked.is_empty() {
            self.queue_size_cache = None;
            return;
        }
        let mut sum: u64 = 0;
        let mut matched = 0usize;
        for pkg in &self.catalog.packages {
            if !self.marked.contains(&pkg.key) {
                continue;
            }
            let sz = match self.active_tab {
                Tab::Remove => pkg.installed_size,
                Tab::Install | Tab::Updates => pkg.download_size.or(pkg.installed_size),
            };
            let Some(sz) = sz else {
                self.queue_size_cache = None;
                return;
            };
            sum = sum.saturating_add(sz.as_u64());
            matched += 1;
            if matched == self.marked.len() {
                self.queue_size_cache = Some(ByteSize(sum));
                return;
            }
        }
        self.queue_size_cache = None;
    }

    pub fn recompute_chips(&mut self) {
        let mut chips = Vec::new();
        match self.active_tab {
            Tab::Install => {
                // Fixed order: All, optional host-available backends (AUR, Flatpak),
                // state chips with matches, then real present repos (deduping backend labels).
                chips.push(ChipFilter::All);
                if self.has_aur_helper {
                    chips.push(ChipFilter::Aur);
                }
                if self.has_flatpak {
                    chips.push(ChipFilter::Flatpak);
                }
                if self.has_snap {
                    chips.push(ChipFilter::Snap);
                }
                if self.counts.total == 0 || self.counts.installed > 0 {
                    chips.push(ChipFilter::Installed);
                }
                if self.counts.total == 0 || self.counts.updates > 0 {
                    chips.push(ChipFilter::Updates);
                }
                if self.counts.total == 0 || self.counts.total > self.counts.installed {
                    chips.push(ChipFilter::NotInstalled);
                }
                for repo in &self.repo_counts {
                    if repo.count == 0 {
                        continue;
                    }
                    if self.has_aur_helper && repo.repo.eq_ignore_ascii_case("aur") {
                        continue;
                    }
                    if self.has_flatpak && repo.repo.eq_ignore_ascii_case("flatpak") {
                        continue;
                    }
                    if self.has_snap && repo.repo.eq_ignore_ascii_case("snap") {
                        continue;
                    }
                    chips.push(ChipFilter::Repo(repo.repo.clone()));
                }
            }
            Tab::Remove => {
                chips.push(ChipFilter::All);
                if self.counts.installed == 0 || self.counts.explicit > 0 {
                    chips.push(ChipFilter::Explicit);
                }
                if self.counts.installed == 0 || self.counts.orphans > 0 {
                    chips.push(ChipFilter::Orphans);
                }
                if self.counts.installed == 0 || self.counts.foreign > 0 {
                    chips.push(ChipFilter::Foreign);
                }
                let mut repos = BTreeSet::new();
                for pkg in &self.catalog.packages {
                    if pkg.installed {
                        repos.insert(pkg.key.repo.clone());
                    }
                }
                for repo in repos {
                    chips.push(ChipFilter::Repo(repo));
                }
            }
            Tab::Updates => {
                chips.push(ChipFilter::All);
                let mut repos = BTreeSet::new();
                for pkg in &self.catalog.packages {
                    if pkg.has_update {
                        repos.insert(pkg.key.repo.clone());
                    }
                }
                for repo in repos {
                    chips.push(ChipFilter::Repo(repo));
                }
            }
        }
        if !chips.contains(&self.active_chip) {
            self.active_chip = ChipFilter::All;
        }
        self.available_chips = chips;
    }

    pub fn recompute_counts(&mut self) {
        self.counts = CatalogCounts::from_catalog(&self.catalog);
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
