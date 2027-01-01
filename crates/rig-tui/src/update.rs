use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use rig_core::config::{
    AskpassMode, AurHelperMode, ColorMode, EscalatorMode, ExecMode, FetchPolicy,
    FlatpakDefaultScope, IconMode, MissingSourceKind, UpdateSchedule,
};
use rig_core::{
    AppliedChange, BackendId, Catalog, HostRepoCaps, KeyCode, KeyEvent, KeyModifiers, MouseButton,
    MouseEvent, MouseEventKind, PhaseStatus, PkgDetail, PkgKey, PlannedRepoCommand, QueryAst, Tab,
    TermSnapshot, ThemeId, TxOp, TxPlan, TxRequest, parse_query, plan_add_repo,
};
use tui_input::InputRequest;
use zeroize::Zeroizing;

use crate::keymap::Action;
use crate::progress_view::{exec_header_height, exec_term_inner_size_for};
use crate::search::filter_indices_with_chip;
use crate::state::{
    AddRepoModalState, AppState, AurCatalogState, AurHelperPickerState, ChipFilter,
    CleanCategoryId, CleanModalState, CleanReportSnapshot, ConfirmModalState, ExecCompletion,
    ExecModalState, FlatpakCatalogState, FocusPane, MissingSourceModalState, ModalState,
    PasswordBuffer, PasswordModalState, PkgbuildModalState, RemoveFilter, SettingId,
    SettingsModalState, SnapCatalogState, SourceStatus, StatusModalState, SystemStatusSnapshot,
};
use crate::theme::IconSet;
use crate::view::{
    HitTarget, LayoutBreakpoint, confirm_max_scroll, detail_max_scroll, hit_test,
    pkgbuild_max_scroll, point_in_detail_pane,
};

mod actions;
mod modals;
#[cfg(test)]
mod tests;

use actions::{apply_action, handle_search_input, map_text_input_request, move_selection};
#[cfg(test)]
use modals::encode_key_for_pty;
use modals::{
    handle_add_repo_modal_key, handle_aur_helper_picker_key, handle_clean_modal_key,
    handle_confirm_modal_key, handle_detail_overlay_key, handle_exec_modal_key,
    handle_missing_source_modal_key, handle_password_modal_key, handle_pkgbuild_modal_key,
    handle_settings_modal_key, handle_status_modal_key, scroll_detail_by,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Key(KeyEvent),
    Mouse(MouseEvent),
    Paste(String),
    Resize(u16, u16),
    SwitchTab(Tab),
    CatalogLoading,
    SyncStarted(u64),
    CatalogLoaded(Box<Arc<Catalog>>),
    CatalogLoadedGen {
        generation: u64,
        catalog: Box<Arc<Catalog>>,
    },
    UpdatesRefreshed(BTreeMap<PkgKey, String>),
    BackendsUpdated(String),
    SearchResults {
        generation: u64,
        indices: Vec<usize>,
        highlights: BTreeMap<usize, Vec<u32>>,
        running: bool,
    },
    DetailLoaded {
        key: PkgKey,
        detail: Box<PkgDetail>,
    },
    TxPlanReady {
        request: TxRequest,
        plan: TxPlan,
        protected_targets: Vec<PkgKey>,
    },
    TxPlanFailed(String),
    RequestSudoPassword {
        plan: TxPlan,
        interactive: bool,
        error: Option<String>,
    },
    StatusNotice(String),
    AurCatalogProgress {
        phase: String,
        bytes_done: Option<u64>,
        bytes_total: Option<u64>,
    },
    AurCatalogLoaded {
        count: usize,
        from_stale_cache: bool,
        offline_reason: Option<String>,
    },
    AurCatalogFailed {
        reason: String,
    },
    FlatpakCatalogProgress {
        phase: String,
    },
    FlatpakCatalogLoaded {
        count: usize,
        from_stale_cache: bool,
        offline_reason: Option<String>,
    },
    FlatpakCatalogFailed {
        reason: String,
    },
    SnapCatalogProgress {
        phase: String,
    },
    SnapCatalogLoaded {
        count: usize,
    },
    SnapCatalogFailed {
        reason: String,
    },
    IconsResolved(IconSet),
    PkgbuildLoaded {
        name: String,
        content: String,
        previous: Option<String>,
    },
    PkgbuildFailed {
        name: String,
        reason: String,
    },
    StatusLoaded(Box<SystemStatusSnapshot>),
    StatusFailed(String),
    CleanReportLoaded(Box<CleanReportSnapshot>),
    CleanReportFailed(String),
    SourceStatusUpdated(SourceStatus),
    RepoCapsUpdated(HostRepoCaps),
    OpenMissingSourcePrompt {
        kind: MissingSourceKind,
        aur_in_repo: bool,
        remaining: Vec<MissingSourceKind>,
    },
    SpinnerTick,
    ExecStarted {
        command_label: String,
        interactive: bool,
    },
    ExecTick {
        elapsed: Duration,
    },
    ExecProgress(rig_core::ProgressState),
    TermSnapshotReady(Arc<TermSnapshot>),
    ExecFinished {
        exit_code: Option<i32>,
        interrupted: bool,
        success: bool,
        tail_lines: Vec<String>,
        applied: Vec<AppliedChange>,
    },
    Quit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingChange {
    Color(ColorMode),
    Icons(IconMode),
    ReducedMotion(bool),
    ShowTerminalPane(bool),
    DefaultExecMode(ExecMode),
    PrivilegeEscalator(EscalatorMode),
    SudoAskpassMode(AskpassMode),
    SudoLoop(bool),
    AurFetchPolicy(FetchPolicy),
    AurEagerPreload(bool),
    PkgbuildReview(bool),
    IgnoreMissingAurHelper(bool),
    FlatpakFetchPolicy(FetchPolicy),
    FlatpakDefaultScope(FlatpakDefaultScope),
    IgnoreMissingFlatpak(bool),
    SnapFetchPolicy(FetchPolicy),
    CacheTtlHours(u32),
    UpdateSchedule(UpdateSchedule),
    UpdateGuidedChecklist(bool),
    UpdateBackgroundWarmup(bool),
    TerminalProgress(bool),
    TerminalOsc52(bool),
    ScrollbackRows(usize),
    SearchSmartCase(bool),
    SearchNormalizeLatin(bool),
}

#[derive(Clone, PartialEq, Eq)]
pub enum Effect {
    SaveTheme(ThemeId),
    SetAurHelper(AurHelperMode),
    SaveSetting(SettingChange),
    AddCustomRepo(PlannedRepoCommand),
    InstallMissingSource {
        kind: MissingSourceKind,
        aur_mode: AurHelperMode,
    },
    IgnoreMissingSource(MissingSourceKind),
    ReloadConfig,
    CopyToClipboard {
        label: String,
        text: String,
    },
    QuerySearch {
        generation: u64,
        tab: Tab,
        chip: ChipFilter,
        query: String,
    },
    InspectPackage(PkgKey),
    LoadAurCatalog {
        force_refresh: bool,
    },
    LoadFlatpakCatalog {
        force_refresh: bool,
    },
    LoadSnapCatalog {
        force_refresh: bool,
    },
    FetchPkgbuild {
        name: String,
        force_refresh: bool,
    },
    LoadSystemStatus,
    LoadCleanReport,
    RunCleanup(Vec<CleanCategoryId>),
    SavePkgbuildBaseline {
        name: String,
        content: String,
    },
    RefreshCatalog,
    PlanTransaction(TxRequest),
    ExecutePlan {
        plan: TxPlan,
        interactive: bool,
    },
    SubmitSudoPassword {
        plan: TxPlan,
        interactive: bool,
        password: Zeroizing<String>,
    },
    TermWrite(Vec<u8>),
    TermResize {
        cols: u16,
        rows: u16,
    },
    TermScroll(usize),
    CancelExec,
    Exit,
}

impl fmt::Debug for Effect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SaveTheme(id) => f.debug_tuple("SaveTheme").field(id).finish(),
            Self::SetAurHelper(mode) => f.debug_tuple("SetAurHelper").field(mode).finish(),
            Self::SaveSetting(change) => f.debug_tuple("SaveSetting").field(change).finish(),
            Self::AddCustomRepo(cmd) => f.debug_tuple("AddCustomRepo").field(cmd).finish(),
            Self::InstallMissingSource { kind, aur_mode } => f
                .debug_struct("InstallMissingSource")
                .field("kind", kind)
                .field("aur_mode", aur_mode)
                .finish(),
            Self::IgnoreMissingSource(kind) => {
                f.debug_tuple("IgnoreMissingSource").field(kind).finish()
            }
            Self::ReloadConfig => f.write_str("ReloadConfig"),
            Self::LoadSystemStatus => f.write_str("LoadSystemStatus"),
            Self::LoadCleanReport => f.write_str("LoadCleanReport"),
            Self::RunCleanup(cats) => f.debug_tuple("RunCleanup").field(cats).finish(),
            Self::CopyToClipboard { label, .. } => f
                .debug_struct("CopyToClipboard")
                .field("label", label)
                .finish(),
            Self::QuerySearch {
                generation,
                tab,
                chip,
                query,
            } => f
                .debug_struct("QuerySearch")
                .field("generation", generation)
                .field("tab", tab)
                .field("chip", chip)
                .field("query", query)
                .finish(),
            Self::InspectPackage(key) => f.debug_tuple("InspectPackage").field(key).finish(),
            Self::LoadAurCatalog { force_refresh } => f
                .debug_struct("LoadAurCatalog")
                .field("force_refresh", force_refresh)
                .finish(),
            Self::LoadFlatpakCatalog { force_refresh } => f
                .debug_struct("LoadFlatpakCatalog")
                .field("force_refresh", force_refresh)
                .finish(),
            Self::LoadSnapCatalog { force_refresh } => f
                .debug_struct("LoadSnapCatalog")
                .field("force_refresh", force_refresh)
                .finish(),
            Self::FetchPkgbuild {
                name,
                force_refresh,
            } => f
                .debug_struct("FetchPkgbuild")
                .field("name", name)
                .field("force_refresh", force_refresh)
                .finish(),
            Self::SavePkgbuildBaseline { name, .. } => f
                .debug_struct("SavePkgbuildBaseline")
                .field("name", name)
                .finish(),
            Self::RefreshCatalog => f.write_str("RefreshCatalog"),
            Self::PlanTransaction(req) => f.debug_tuple("PlanTransaction").field(req).finish(),
            Self::ExecutePlan { plan, interactive } => f
                .debug_struct("ExecutePlan")
                .field("plan", plan)
                .field("interactive", interactive)
                .finish(),
            Self::SubmitSudoPassword {
                plan, interactive, ..
            } => f
                .debug_struct("SubmitSudoPassword")
                .field("plan", plan)
                .field("interactive", interactive)
                .field("password", &"[REDACTED]")
                .finish(),
            Self::TermWrite(bytes) => f.debug_tuple("TermWrite").field(bytes).finish(),
            Self::TermResize { cols, rows } => f
                .debug_struct("TermResize")
                .field("cols", cols)
                .field("rows", rows)
                .finish(),
            Self::TermScroll(off) => f.debug_tuple("TermScroll").field(off).finish(),
            Self::CancelExec => f.write_str("CancelExec"),
            Self::Exit => f.write_str("Exit"),
        }
    }
}

/// Pure TEA state transition function. Unit-testable with zero terminal or I/O dependencies.
pub fn update(state: &mut AppState, msg: Msg) -> Vec<Effect> {
    let mut effects = Vec::new();
    match msg {
        Msg::Resize(cols, rows) => {
            if state.viewport != (cols, rows) {
                state.viewport = (cols, rows);
                if LayoutBreakpoint::from_width(cols) == LayoutBreakpoint::Wide
                    && matches!(state.modal, Some(ModalState::DetailOverlay))
                {
                    state.modal = None;
                }
                let max_scroll = detail_max_scroll(state);
                if state.detail_scroll > max_scroll {
                    state.detail_scroll = max_scroll;
                }
                state.dirty = true;
                if let Some(ModalState::Exec(exec)) = &state.modal
                    && exec.running
                {
                    let header_h = exec_header_height(
                        exec,
                        &state.theme,
                        &state.icons,
                        state.reduced_motion,
                        state.viewport,
                    );
                    let (tcols, trows) = exec_term_inner_size_for(state.viewport, header_h);
                    effects.push(Effect::TermResize {
                        cols: tcols,
                        rows: trows,
                    });
                }
            }
        }
        Msg::SwitchTab(tab) => {
            switch_tab(state, tab, &mut effects);
        }
        Msg::CatalogLoading => {
            state.catalog_loading = true;
            state.dirty = true;
        }
        Msg::SyncStarted(generation) => {
            if generation >= state.sync_generation {
                state.sync_generation = generation;
                state.catalog_loading = true;
                state.dirty = true;
            }
        }
        Msg::CatalogLoaded(catalog) => {
            state.catalog_loading = false;
            if state.status_notice.as_deref() == Some("Refreshing package catalog...") {
                state.status_notice = None;
            }
            state.repo_counts = catalog.repo_counts.clone();
            state.catalog = *catalog;
            state.bump_catalog_id();
            state.recompute_counts();
            state.recompute_chips();
            state.recompute_queue_size();
            state.detail_loading = None;
            state.clear_detail_cache();
            state.detail_scroll = 0;
            refresh_filtered_view(state, &mut effects);
            state.dirty = true;
        }
        Msg::CatalogLoadedGen {
            generation,
            catalog,
        } => {
            // Ignore stale sync payloads arriving out of order (`RT-23`).
            if generation < state.sync_generation {
                return effects;
            }
            state.sync_generation = generation;
            state.catalog_loading = false;
            if state.status_notice.as_deref() == Some("Refreshing package catalog...") {
                state.status_notice = None;
            }
            state.repo_counts = catalog.repo_counts.clone();
            state.catalog = *catalog;
            state.bump_catalog_id();
            state.recompute_counts();
            state.recompute_chips();
            state.recompute_queue_size();
            state.detail_loading = None;
            state.clear_detail_cache();
            state.detail_scroll = 0;
            refresh_filtered_view(state, &mut effects);
            state.dirty = true;
        }
        Msg::UpdatesRefreshed(updates) => {
            let needs_change = state.catalog.packages.iter().any(|pkg| {
                if pkg.installed {
                    if let Some(new_ver) = updates.get(&pkg.key) {
                        !pkg.has_update
                            || pkg.version.as_str() != new_ver.as_str()
                            || pkg.installed_version.is_none()
                    } else {
                        pkg.has_update
                    }
                } else {
                    pkg.has_update
                }
            });
            if !needs_change {
                return effects;
            }
            let mut invalidated = Vec::new();
            let cat = Arc::make_mut(&mut state.catalog);
            for pkg in &mut cat.packages {
                if pkg.installed {
                    if let Some(new_ver) = updates.get(&pkg.key) {
                        let changed = !pkg.has_update
                            || pkg.version.as_str() != new_ver.as_str()
                            || pkg.installed_version.is_none();
                        if pkg.installed_version.is_none() {
                            pkg.installed_version = Some(pkg.version.clone());
                        }
                        pkg.version = new_ver.as_str().into();
                        pkg.has_update = true;
                        if changed {
                            invalidated.push(pkg.key.clone());
                        }
                    } else if pkg.has_update {
                        pkg.has_update = false;
                        if let Some(iv) = &pkg.installed_version {
                            pkg.version = iv.clone();
                        }
                        invalidated.push(pkg.key.clone());
                    }
                } else if pkg.has_update {
                    pkg.has_update = false;
                    invalidated.push(pkg.key.clone());
                }
            }
            for key in &invalidated {
                state.detail_cache.remove(key);
            }
            state.bump_catalog_id();
            state.recompute_counts();
            state.recompute_chips();
            state.recompute_queue_size();
            refresh_filtered_view(state, &mut effects);
            state.dirty = true;
        }
        Msg::BackendsUpdated(label) => {
            state.backends_label = label.into();
            state.dirty = true;
        }
        Msg::SourceStatusUpdated(status) => {
            state.has_aur_helper = status.active_aur_helper.is_some();
            state.has_flatpak = status.has_flatpak;
            state.has_snap = status.has_snap;
            state.source_status = status;
            state.recompute_chips();
            state.dirty = true;
        }
        Msg::RepoCapsUpdated(caps) => {
            state.repo_caps = caps;
            state.dirty = true;
        }
        Msg::OpenMissingSourcePrompt {
            kind,
            aur_in_repo,
            remaining,
        } => {
            if state.modal.is_none() {
                state.modal = Some(ModalState::MissingSource(MissingSourceModalState {
                    kind,
                    selected_helper: 0,
                    aur_in_repo,
                    remaining,
                }));
                state.dirty = true;
            }
        }
        Msg::SearchResults {
            generation,
            indices,
            highlights,
            running,
        } => {
            if generation == state.search_generation {
                state.filtered = indices;
                state.match_highlights = highlights;
                state.search_running = running;
                clamp_selection_and_inspect(state, &mut effects);
                state.dirty = true;
            }
        }
        Msg::DetailLoaded { key, detail } => {
            if state.detail_loading.as_ref() == Some(&key) {
                state.detail_loading = None;
            }
            state.insert_detail_cache(key, *detail);
            state.dirty = true;
        }
        Msg::TxPlanReady {
            request,
            plan,
            protected_targets,
        } => {
            state.planning = false;
            state.status_notice = None;
            if plan.to_install.is_empty()
                && plan.to_upgrade.is_empty()
                && plan.to_remove.is_empty()
                && plan.conflicts.is_empty()
            {
                state.status_notice = Some("Nothing to apply for transaction.".to_owned());
                state.dirty = true;
                return effects;
            }
            state.modal = Some(ModalState::Confirm(Box::new(ConfirmModalState {
                request,
                plan,
                protected_targets,
                confirm_input: tui_input::Input::default(),
                scroll_offset: 0,
                default_interactive: state.default_exec_mode == ExecMode::Interactive,
            })));
            state.dirty = true;
        }
        Msg::TxPlanFailed(err) => {
            state.planning = false;
            state.status_notice = Some(err);
            state.dirty = true;
        }
        Msg::RequestSudoPassword {
            plan,
            interactive,
            error,
        } => {
            state.modal = Some(ModalState::Password(Box::new(PasswordModalState {
                prompt_title: "Administrator authentication required".to_owned(),
                error_banner: error,
                input: PasswordBuffer::new(),
                pending_plan: plan,
                pending_interactive: interactive,
            })));
            state.dirty = true;
        }
        Msg::StatusNotice(text) => {
            state.status_notice = Some(text);
            state.dirty = true;
        }
        Msg::AurCatalogProgress {
            phase,
            bytes_done,
            bytes_total,
        } => {
            state.aur_catalog_state = AurCatalogState::Loading {
                phase,
                bytes_done,
                bytes_total,
            };
            state.dirty = true;
        }
        Msg::AurCatalogLoaded {
            count,
            from_stale_cache,
            offline_reason,
        } => {
            state.aur_catalog_state = AurCatalogState::Ready {
                count,
                from_stale_cache,
                offline_reason: offline_reason.clone(),
            };
            if from_stale_cache {
                let reason = offline_reason
                    .as_deref()
                    .unwrap_or("offline — using cached AUR catalog");
                state.status_notice = Some(format!("AUR offline: {reason}"));
            } else if state
                .status_notice
                .as_deref()
                .is_some_and(|n| n.starts_with("Refreshing AUR catalog") || n.starts_with("AUR:"))
            {
                state.status_notice = None;
            }
            state.dirty = true;
        }
        Msg::AurCatalogFailed { reason } => {
            let has_installed_aur = state
                .catalog
                .packages
                .iter()
                .any(|p| p.key.backend == BackendId::Aur && p.installed);
            state.aur_catalog_state = AurCatalogState::Failed {
                reason: reason.clone(),
                has_installed_aur,
            };
            state.status_notice = Some(format!("AUR: {reason}"));
            state.dirty = true;
        }
        Msg::FlatpakCatalogProgress { phase } => {
            state.flatpak_catalog_state = FlatpakCatalogState::Loading { phase };
            state.dirty = true;
        }
        Msg::FlatpakCatalogLoaded {
            count,
            from_stale_cache,
            offline_reason,
        } => {
            state.flatpak_catalog_state = FlatpakCatalogState::Ready {
                count,
                from_stale_cache,
                offline_reason: offline_reason.clone(),
            };
            if from_stale_cache {
                let reason = offline_reason
                    .as_deref()
                    .unwrap_or("offline — using cached Flatpak catalog");
                state.status_notice = Some(format!("Flatpak offline: {reason}"));
            } else if state
                .status_notice
                .as_deref()
                .is_some_and(|n| n.starts_with("Refreshing Flatpak") || n.starts_with("Flatpak:"))
            {
                state.status_notice = None;
            }
            state.dirty = true;
        }
        Msg::FlatpakCatalogFailed { reason } => {
            let has_installed_flatpak = state
                .catalog
                .packages
                .iter()
                .any(|p| p.key.backend == BackendId::Flatpak && p.installed);
            state.flatpak_catalog_state = FlatpakCatalogState::Failed {
                reason: reason.clone(),
                has_installed_flatpak,
            };
            state.status_notice = Some(format!("Flatpak: {reason}"));
            state.dirty = true;
        }
        Msg::SnapCatalogProgress { phase } => {
            state.snap_catalog_state = SnapCatalogState::Loading { phase };
            state.dirty = true;
        }
        Msg::SnapCatalogLoaded { count } => {
            state.snap_catalog_state = SnapCatalogState::Ready { count };
            if state
                .status_notice
                .as_deref()
                .is_some_and(|n| n.starts_with("Refreshing Snap") || n.starts_with("Snap:"))
            {
                state.status_notice = None;
            }
            state.dirty = true;
        }
        Msg::SnapCatalogFailed { reason } => {
            let has_installed_snap = state
                .catalog
                .packages
                .iter()
                .any(|p| p.key.backend == BackendId::Snap && p.installed);
            state.snap_catalog_state = SnapCatalogState::Failed {
                reason: reason.clone(),
                has_installed_snap,
            };
            state.status_notice = Some(format!("Snap: {reason}"));
            state.dirty = true;
        }
        Msg::IconsResolved(icons) => {
            state.icons = icons;
            state.dirty = true;
        }
        Msg::StatusLoaded(snapshot) => {
            if let Some(ModalState::Status(st)) = &mut state.modal {
                st.loading = false;
                st.error = None;
                st.snapshot = Some(snapshot);
                state.dirty = true;
            }
        }
        Msg::StatusFailed(reason) => {
            if let Some(ModalState::Status(st)) = &mut state.modal {
                st.loading = false;
                st.error = Some(reason);
                state.dirty = true;
            }
        }
        Msg::CleanReportLoaded(report) => {
            if let Some(ModalState::Clean(cm)) = &mut state.modal {
                cm.loading = false;
                cm.error = None;
                let max_sel = report.items.len().saturating_sub(1);
                cm.selected = cm.selected.min(max_sel);
                cm.checked.retain(|id| {
                    report
                        .items
                        .iter()
                        .any(|item| item.id == *id && item.available)
                });
                cm.report = Some(report);
                state.dirty = true;
            }
        }
        Msg::CleanReportFailed(reason) => {
            if let Some(ModalState::Clean(cm)) = &mut state.modal {
                cm.loading = false;
                cm.error = Some(reason);
                state.dirty = true;
            }
        }
        Msg::PkgbuildLoaded {
            name,
            content,
            previous,
        } => {
            if let Some(ModalState::Pkgbuild(pb)) = &mut state.modal
                && pb.pkg_name == name
            {
                pb.loading = false;
                pb.error = None;
                pb.content = Some(content);
                pb.previous = previous;
                pb.baseline_saved = false;
                pb.scroll_offset = 0;
                state.dirty = true;
            }
        }
        Msg::PkgbuildFailed { name, reason } => {
            if let Some(ModalState::Pkgbuild(pb)) = &mut state.modal
                && pb.pkg_name == name
            {
                pb.loading = false;
                pb.error = Some(reason);
                state.dirty = true;
            }
        }
        Msg::SpinnerTick => {
            let busy = state.catalog_loading
                || state.search_running
                || state.detail_loading.is_some()
                || matches!(state.aur_catalog_state, AurCatalogState::Loading { .. })
                || matches!(
                    state.flatpak_catalog_state,
                    FlatpakCatalogState::Loading { .. }
                )
                || matches!(state.snap_catalog_state, SnapCatalogState::Loading { .. })
                || matches!(&state.modal, Some(ModalState::Pkgbuild(p)) if p.loading);
            if busy && !state.reduced_motion {
                state.spinner_frame = state.spinner_frame.wrapping_add(1);
                state.dirty = true;
            }
        }
        Msg::ExecStarted {
            command_label,
            interactive,
        } => {
            state.status_notice = None;
            let mut exec = ExecModalState::new(command_label, interactive);
            exec.term_expanded = state.show_terminal_pane || interactive;
            exec.origin_plan = state.last_exec_plan.take();
            state.modal = Some(ModalState::Exec(Box::new(exec)));
            state.dirty = true;
        }
        Msg::ExecTick { elapsed } => {
            if let Some(ModalState::Exec(exec)) = &mut state.modal
                && exec.running
            {
                exec.progress.tick_elapsed(elapsed);
                if !state.reduced_motion {
                    exec.spinner_frame = exec.spinner_frame.wrapping_add(1);
                    state.spinner_frame = state.spinner_frame.wrapping_add(1);
                }
                state.dirty = true;
            }
        }
        Msg::ExecProgress(next_progress) => {
            if let Some(ModalState::Exec(exec)) = &mut state.modal
                && exec.running
            {
                let prev_h = exec_header_height(
                    exec,
                    &state.theme,
                    &state.icons,
                    state.reduced_motion,
                    state.viewport,
                );
                let elapsed = exec.progress.elapsed;
                exec.progress = next_progress;
                exec.progress.tick_elapsed(elapsed);
                let next_h = exec_header_height(
                    exec,
                    &state.theme,
                    &state.icons,
                    state.reduced_motion,
                    state.viewport,
                );
                if exec.term_expanded {
                    let prev_sz = exec_term_inner_size_for(state.viewport, prev_h);
                    let next_sz = exec_term_inner_size_for(state.viewport, next_h);
                    if next_sz != prev_sz {
                        effects.push(Effect::TermResize {
                            cols: next_sz.0,
                            rows: next_sz.1,
                        });
                    }
                }
                state.dirty = true;
            }
        }
        Msg::TermSnapshotReady(snap) => {
            if let Some(ModalState::Exec(exec)) = &mut state.modal {
                exec.term_snapshot = Some(snap);
                state.dirty = true;
            }
        }
        Msg::ExecFinished {
            exit_code,
            interrupted,
            success,
            tail_lines,
            applied,
        } => {
            if !applied.is_empty() {
                let changed = apply_typed_changes(&mut state.catalog, &applied);
                if !changed.is_empty() {
                    for key in &changed {
                        state.detail_cache.remove(key);
                    }
                    state.bump_catalog_id();
                    state.recompute_counts();
                    state.recompute_chips();
                    state.recompute_queue_size();
                    refresh_filtered_view(state, &mut effects);
                }
            }
            if success {
                state.marked.clear();
                state.recompute_queue_size();
                effects.push(Effect::RefreshCatalog);
            }
            if let Some(ModalState::Exec(exec)) = &mut state.modal {
                exec.running = false;
                exec.interactive = false;
                exec.confirm_cancel = false;
                // Auto-switch from the live PTY to the Summary screen unless the user is
                // actively reading scrollback history.
                if exec.scroll_offset == 0 {
                    exec.term_expanded = false;
                    exec.full_log_view = false;
                }
                for phase in &mut exec.progress.phases {
                    if matches!(phase.status, PhaseStatus::Active(_)) {
                        phase.status = if success {
                            PhaseStatus::Done
                        } else {
                            PhaseStatus::Failed
                        };
                    }
                }
                let download_size = exec.origin_plan.as_ref().and_then(|p| p.download_size);
                let net_size_delta = exec
                    .origin_plan
                    .as_ref()
                    .and_then(|p| p.installed_size_delta);
                exec.completion = Some(ExecCompletion {
                    exit_code,
                    interrupted,
                    success,
                    tail_lines,
                    applied,
                    download_size,
                    net_size_delta,
                });
                state.dirty = true;
            }
        }
        Msg::Quit => {
            state.should_quit = true;
            state.dirty = true;
            effects.push(Effect::Exit);
        }
        Msg::Mouse(mouse) => handle_mouse_event(state, mouse, &mut effects),
        Msg::Paste(text) => handle_paste_event(state, &text, &mut effects),
        Msg::Key(key) => {
            if matches!(state.modal, Some(ModalState::Exec(_))) {
                handle_exec_modal_key(state, key, &mut effects);
                return effects;
            }
            if matches!(state.modal, Some(ModalState::Confirm(_))) {
                handle_confirm_modal_key(state, key, &mut effects);
                return effects;
            }
            if matches!(state.modal, Some(ModalState::Password(_))) {
                handle_password_modal_key(state, key, &mut effects);
                return effects;
            }
            if matches!(state.modal, Some(ModalState::DetailOverlay)) {
                handle_detail_overlay_key(state, key, &mut effects);
                return effects;
            }
            if matches!(state.modal, Some(ModalState::MissingSource(_))) {
                handle_missing_source_modal_key(state, key, &mut effects);
                return effects;
            }
            if matches!(state.modal, Some(ModalState::AurHelperPicker(_))) {
                handle_aur_helper_picker_key(state, key, &mut effects);
                return effects;
            }
            if matches!(state.modal, Some(ModalState::Settings(_))) {
                handle_settings_modal_key(state, key, &mut effects);
                return effects;
            }
            if matches!(state.modal, Some(ModalState::AddRepo(_))) {
                handle_add_repo_modal_key(state, key, &mut effects);
                return effects;
            }
            if matches!(state.modal, Some(ModalState::Pkgbuild(_))) {
                handle_pkgbuild_modal_key(state, key, &mut effects);
                return effects;
            }
            if matches!(state.modal, Some(ModalState::Status(_))) {
                handle_status_modal_key(state, key, &mut effects);
                return effects;
            }
            if matches!(state.modal, Some(ModalState::Clean(_))) {
                handle_clean_modal_key(state, key, &mut effects);
                return effects;
            }

            let in_search = state.focus == FocusPane::Search;
            let has_modal = state.modal.is_some();

            if let Some(action) = state.keymap.lookup_action(in_search, has_modal, &key) {
                apply_action(state, action, &mut effects);
            } else if in_search && !has_modal {
                handle_search_input(state, key, &mut effects);
            }
        }
    }
    effects
}

fn handle_paste_event(state: &mut AppState, text: &str, effects: &mut Vec<Effect>) {
    if text.is_empty() {
        return;
    }
    if let Some(modal) = &mut state.modal {
        match modal {
            ModalState::Exec(exec) if exec.running && exec.interactive => {
                let mut wrapped = Vec::with_capacity(text.len() + 12);
                wrapped.extend_from_slice(b"\x1b[200~");
                wrapped.extend_from_slice(text.as_bytes());
                wrapped.extend_from_slice(b"\x1b[201~");
                effects.push(Effect::TermWrite(wrapped));
            }
            ModalState::Confirm(confirm) if confirm.requires_confirm_word() => {
                // Never allow pasted CR/LF to auto-submit a protected removal confirmation.
                let mut changed = false;
                for ch in text.chars() {
                    if ch == '\r' || ch == '\n' || ch.is_control() {
                        continue;
                    }
                    if let Some(c) = confirm.confirm_input.handle(InputRequest::InsertChar(ch))
                        && (c.value || c.cursor)
                    {
                        changed = true;
                    }
                }
                if changed {
                    state.dirty = true;
                }
            }
            ModalState::Password(pw) => {
                let mut changed = false;
                for ch in text.chars() {
                    if ch == '\r' || ch == '\n' || ch.is_control() {
                        continue;
                    }
                    pw.input.insert_char(ch);
                    changed = true;
                }
                if changed {
                    state.dirty = true;
                }
            }
            ModalState::AddRepo(repo) => {
                let mut changed = false;
                for ch in text.chars() {
                    if ch == '\r' || ch == '\n' || ch.is_control() {
                        continue;
                    }
                    if let Some(c) = repo.input.handle(InputRequest::InsertChar(ch))
                        && (c.value || c.cursor)
                    {
                        changed = true;
                    }
                }
                if changed {
                    repo.preview = plan_add_repo(repo.input.value(), &state.repo_caps);
                    state.dirty = true;
                }
            }
            _ => {}
        }
        return;
    }

    if state.focus == FocusPane::Search {
        let mut changed = false;
        let mut prev_space = false;
        for ch in text.chars() {
            let mapped = if ch == '\r' || ch == '\n' || ch == '\t' {
                ' '
            } else if ch.is_control() {
                continue;
            } else {
                ch
            };
            if mapped == ' ' && prev_space {
                continue;
            }
            prev_space = mapped == ' ';
            if let Some(c) = state.search_input.handle(InputRequest::InsertChar(mapped))
                && (c.value || c.cursor)
            {
                changed = true;
            }
        }
        if changed {
            state.dirty = true;
            refresh_filtered_view(state, effects);
        }
    }
}

fn handle_mouse_event(state: &mut AppState, mouse: MouseEvent, effects: &mut Vec<Effect>) {
    match mouse.kind {
        MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
            let down = matches!(mouse.kind, MouseEventKind::ScrollDown);
            match &mut state.modal {
                Some(ModalState::Exec(exec)) => {
                    let max_scroll = exec.term_snapshot.as_ref().map_or(0, |s| s.scrollback_len);
                    let next = if down {
                        exec.scroll_offset.saturating_sub(3)
                    } else {
                        exec.scroll_offset.saturating_add(3).min(max_scroll)
                    };
                    if next != exec.scroll_offset {
                        exec.scroll_offset = next;
                        state.dirty = true;
                        effects.push(Effect::TermScroll(next));
                    }
                }
                Some(ModalState::DetailOverlay) => {
                    let delta = if down { 2 } else { -2 };
                    scroll_detail_by(state, delta);
                }
                Some(ModalState::Pkgbuild(_)) => {
                    let max_scroll = match &state.modal {
                        Some(ModalState::Pkgbuild(pb)) => pkgbuild_max_scroll(state, pb),
                        _ => 0,
                    };
                    if let Some(ModalState::Pkgbuild(pb)) = &mut state.modal {
                        let next = if down {
                            pb.scroll_offset.saturating_add(3).min(max_scroll)
                        } else {
                            pb.scroll_offset.saturating_sub(3)
                        };
                        if next != pb.scroll_offset {
                            pb.scroll_offset = next;
                            state.dirty = true;
                        }
                    }
                }
                Some(
                    ModalState::Help
                    | ModalState::Confirm(_)
                    | ModalState::Password(_)
                    | ModalState::MissingSource(_)
                    | ModalState::AurHelperPicker(_)
                    | ModalState::Settings(_)
                    | ModalState::AddRepo(_)
                    | ModalState::Status(_)
                    | ModalState::Clean(_),
                ) => {
                    // Never leak wheel events into the background list.
                }
                None => {
                    if point_in_detail_pane(state, mouse.column, mouse.row) {
                        let delta = if down { 2 } else { -2 };
                        scroll_detail_by(state, delta);
                    } else {
                        move_selection(state, if down { 1 } else { -1 }, effects);
                    }
                }
            }
        }
        MouseEventKind::Down(MouseButton::Left) => match hit_test(state, mouse.column, mouse.row) {
            HitTarget::Tab(tab) => switch_tab(state, tab, effects),
            HitTarget::Chip(idx) => {
                if let Some(chip) = state.available_chips.get(idx).cloned()
                    && state.active_chip != chip
                {
                    state.active_chip = chip;
                    sync_remove_filter_from_chip(state);
                    state.detail_scroll = 0;
                    refresh_filtered_view(state, effects);
                    maybe_trigger_lazy_catalog_load(state, effects);
                    state.dirty = true;
                }
            }
            HitTarget::Search => {
                state.focus = FocusPane::Search;
                state.dirty = true;
            }
            HitTarget::PackageRow(row_pos) => {
                state.focus = FocusPane::List;
                if state.selected_idx != Some(row_pos) && row_pos < state.filtered.len() {
                    state.selected_idx = Some(row_pos);
                    state.detail_scroll = 0;
                    state.dirty = true;
                    maybe_request_detail(state, effects);
                } else {
                    state.dirty = true;
                }
            }
            HitTarget::Detail | HitTarget::None => {}
        },
        MouseEventKind::Down(_) => {}
    }
}

fn sync_remove_filter_from_chip(state: &mut AppState) {
    if state.active_tab == Tab::Remove {
        state.remove_filter = match state.active_chip {
            ChipFilter::Explicit => RemoveFilter::Explicit,
            ChipFilter::Orphans => RemoveFilter::Orphans,
            ChipFilter::Foreign => RemoveFilter::Foreign,
            _ => RemoveFilter::All,
        };
    }
}

fn switch_tab(state: &mut AppState, tab: Tab, effects: &mut Vec<Effect>) {
    if state.active_tab != tab {
        state.active_tab = tab;
        state.active_chip = ChipFilter::All;
        state.remove_filter = RemoveFilter::All;
        state.marked.clear();
        state.selected_idx = None;
        state.detail_scroll = 0;
        state.recompute_chips();
        state.recompute_queue_size();
        refresh_filtered_view(state, effects);
        state.dirty = true;
    }
}

fn cycle_chip_filter(state: &mut AppState, delta: isize, effects: &mut Vec<Effect>) {
    if state.available_chips.len() <= 1 {
        return;
    }
    let len = state.available_chips.len() as isize;
    let cur = state
        .available_chips
        .iter()
        .position(|c| c == &state.active_chip)
        .unwrap_or(0) as isize;
    let next = (cur + delta).rem_euclid(len) as usize;
    state.active_chip = state.available_chips[next].clone();
    sync_remove_filter_from_chip(state);
    state.selected_idx = None;
    state.detail_scroll = 0;
    refresh_filtered_view(state, effects);
    maybe_trigger_lazy_catalog_load(state, effects);
    state.dirty = true;
}

fn maybe_trigger_lazy_catalog_load(state: &mut AppState, effects: &mut Vec<Effect>) {
    if state.active_tab != Tab::Install {
        return;
    }
    if state.active_chip == ChipFilter::Aur
        && state.has_aur_helper
        && matches!(state.aur_catalog_state, AurCatalogState::Idle)
    {
        state.aur_catalog_state = AurCatalogState::Loading {
            phase: "Checking AUR catalog cache...".to_owned(),
            bytes_done: None,
            bytes_total: None,
        };
        effects.push(Effect::LoadAurCatalog {
            force_refresh: false,
        });
    } else if state.active_chip == ChipFilter::Flatpak
        && state.has_flatpak
        && matches!(state.flatpak_catalog_state, FlatpakCatalogState::Idle)
    {
        state.flatpak_catalog_state = FlatpakCatalogState::Loading {
            phase: "Checking Flatpak catalog cache...".to_owned(),
        };
        effects.push(Effect::LoadFlatpakCatalog {
            force_refresh: false,
        });
    } else if state.active_chip == ChipFilter::Snap
        && state.has_snap
        && matches!(state.snap_catalog_state, SnapCatalogState::Idle)
    {
        state.snap_catalog_state = SnapCatalogState::Loading {
            phase: "Querying featured Snap Store packages...".to_owned(),
        };
        effects.push(Effect::LoadSnapCatalog {
            force_refresh: false,
        });
    }
}

fn refresh_filtered_view(state: &mut AppState, effects: &mut Vec<Effect>) {
    state.search_generation = state.search_generation.saturating_add(1);
    if state.parsed_query.free_text.is_empty() {
        state.filtered = filter_indices_with_chip(
            &state.catalog,
            state.active_tab,
            &state.active_chip,
            &state.parsed_query,
        );
        state.match_highlights.clear();
        state.search_running = false;
        clamp_selection_and_inspect(state, effects);
    } else {
        state.search_running = true;
        effects.push(Effect::QuerySearch {
            generation: state.search_generation,
            tab: state.active_tab,
            chip: state.active_chip.clone(),
            query: state.search_input.value().to_owned(),
        });
    }
}

fn clamp_selection_and_inspect(state: &mut AppState, effects: &mut Vec<Effect>) {
    if state.filtered.is_empty() {
        state.selected_idx = None;
        state.detail_loading = None;
        return;
    }
    let next = state
        .selected_idx
        .map_or(0, |idx| idx.min(state.filtered.len() - 1));
    state.selected_idx = Some(next);
    maybe_request_detail(state, effects);
}

fn maybe_request_detail(state: &mut AppState, effects: &mut Vec<Effect>) {
    let Some((_, pkg)) = state.selected_package() else {
        state.detail_loading = None;
        return;
    };
    let key = pkg.key.clone();
    if state.detail_cache.contains_key(&key) {
        state.detail_loading = None;
        return;
    }
    if state.detail_loading.as_ref() != Some(&key) {
        state.detail_loading = Some(key.clone());
        effects.push(Effect::InspectPackage(key));
    }
}

fn apply_typed_changes(catalog: &mut Arc<Catalog>, applied: &[AppliedChange]) -> Vec<PkgKey> {
    let has_match = applied
        .iter()
        .any(|c| catalog.packages.iter().any(|p| p.key == c.key));
    if !has_match {
        return Vec::new();
    }
    let mut changed = Vec::new();
    let cat = Arc::make_mut(catalog);
    for change in applied {
        if let Some(pkg) = cat.packages.iter_mut().find(|p| p.key == change.key) {
            match change.op {
                TxOp::Install | TxOp::Upgrade | TxOp::Downgrade | TxOp::Reinstall => {
                    pkg.installed = true;
                    pkg.has_update = false;
                    if let Some(ver) = &change.new_ver {
                        pkg.installed_version = Some(ver.clone());
                    }
                }
                TxOp::Remove | TxOp::Purge => {
                    pkg.installed = false;
                    pkg.installed_version = None;
                    pkg.explicit = false;
                    pkg.orphan = false;
                    pkg.has_update = false;
                    pkg.foreign = false;
                }
            }
            changed.push(change.key.clone());
        }
    }
    changed
}
