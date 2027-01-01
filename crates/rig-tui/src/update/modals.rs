use super::*;

pub(super) fn scroll_detail_by(state: &mut AppState, delta: isize) {
    let max_scroll = detail_max_scroll(state);
    let next = if delta >= 0 {
        state
            .detail_scroll
            .saturating_add(delta as usize)
            .min(max_scroll)
    } else {
        state.detail_scroll.saturating_sub(delta.unsigned_abs())
    };
    if next != state.detail_scroll {
        state.detail_scroll = next;
        state.dirty = true;
    }
}

pub(super) fn handle_missing_source_modal_key(
    state: &mut AppState,
    key: KeyEvent,
    effects: &mut Vec<Effect>,
) {
    let Some(ModalState::MissingSource(prompt)) = state.modal.clone() else {
        return;
    };
    let advance =
        |state: &mut AppState, mut remaining: Vec<MissingSourceKind>, aur_in_repo: bool| {
            if !remaining.is_empty() {
                let next = remaining.remove(0);
                state.modal = Some(ModalState::MissingSource(MissingSourceModalState {
                    kind: next,
                    selected_helper: 0,
                    aur_in_repo,
                    remaining,
                }));
            } else {
                state.modal = None;
            }
            state.dirty = true;
        };

    match (key.code, key.modifiers) {
        (KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::Char('h' | 'l'), _)
            if prompt.kind == MissingSourceKind::AurHelper =>
        {
            if let Some(ModalState::MissingSource(m)) = &mut state.modal {
                m.selected_helper = 1 - m.selected_helper;
                state.dirty = true;
            }
        }
        (KeyCode::Char('y' | 'Y') | KeyCode::Enter, KeyModifiers::NONE) => {
            state.modal = None;
            state.dirty = true;
            effects.push(Effect::InstallMissingSource {
                kind: prompt.kind,
                aur_mode: prompt.chosen_aur_mode(),
            });
        }
        (KeyCode::Char('i' | 'I'), KeyModifiers::NONE) => {
            match prompt.kind {
                MissingSourceKind::AurHelper => {
                    state.source_status.ignore_missing_aur_helper = true;
                }
                MissingSourceKind::Flatpak => {
                    state.source_status.ignore_missing_flatpak = true;
                }
            }
            state.status_notice = Some(format!(
                "{} prompt silenced (saved to config).",
                prompt.kind.display_name()
            ));
            effects.push(Effect::IgnoreMissingSource(prompt.kind));
            advance(state, prompt.remaining, prompt.aur_in_repo);
        }
        (KeyCode::Char('n' | 'N') | KeyCode::Esc, _) => {
            state.status_notice = Some(format!(
                "{} is not installed (status shown at top).",
                prompt.kind.display_name()
            ));
            advance(state, prompt.remaining, prompt.aur_in_repo);
        }
        (KeyCode::Char('c'), m) if m.ctrl => {
            state.modal = None;
            state.dirty = true;
        }
        _ => {}
    }
}

pub(super) fn handle_add_repo_modal_key(
    state: &mut AppState,
    key: KeyEvent,
    effects: &mut Vec<Effect>,
) {
    let Some(ModalState::AddRepo(mut repo)) = state.modal.clone() else {
        return;
    };
    match (key.code, key.modifiers) {
        (KeyCode::Esc, _) => {
            state.modal = None;
            state.dirty = true;
            return;
        }
        (KeyCode::Char('c'), m) if m.ctrl => {
            state.modal = None;
            state.dirty = true;
            return;
        }
        (KeyCode::Enter, KeyModifiers::NONE) => {
            if let Ok(planned) = repo.preview.clone() {
                state.modal = None;
                state.dirty = true;
                effects.push(Effect::AddCustomRepo(planned));
            } else {
                state.dirty = true;
            }
            return;
        }
        _ => {}
    }
    if let Some(req) = map_text_input_request(&key)
        && repo.input.handle(req).is_some()
    {
        repo.preview = plan_add_repo(repo.input.value(), &state.repo_caps);
        state.dirty = true;
    }
    state.modal = Some(ModalState::AddRepo(repo));
}

pub(super) fn handle_settings_modal_key(
    state: &mut AppState,
    key: KeyEvent,
    effects: &mut Vec<Effect>,
) {
    let Some(ModalState::Settings(mut settings)) = state.modal.clone() else {
        return;
    };
    let items = SettingId::visible_for_status(&state.source_status);
    if items.is_empty() {
        state.modal = None;
        state.dirty = true;
        return;
    }
    let len = items.len();
    settings.selected = settings.selected.min(len - 1);

    let step = match (key.code, key.modifiers) {
        (KeyCode::Down | KeyCode::Char('j'), KeyModifiers::NONE) => {
            settings.selected = (settings.selected + 1) % len;
            state.modal = Some(ModalState::Settings(settings));
            state.dirty = true;
            return;
        }
        (KeyCode::Up | KeyCode::Char('k'), KeyModifiers::NONE) => {
            settings.selected = (settings.selected + len - 1) % len;
            state.modal = Some(ModalState::Settings(settings));
            state.dirty = true;
            return;
        }
        (KeyCode::Enter | KeyCode::Char(' ' | 'l') | KeyCode::Right, KeyModifiers::NONE) => 1isize,
        (KeyCode::Char('h') | KeyCode::Left, KeyModifiers::NONE) => -1isize,
        (KeyCode::Char('R'), _) => {
            state.dirty = true;
            effects.push(Effect::ReloadConfig);
            return;
        }
        (KeyCode::Esc | KeyCode::Char(',' | 'q'), _) => {
            state.modal = None;
            state.dirty = true;
            return;
        }
        (KeyCode::Char('c'), m) if m.ctrl => {
            state.modal = None;
            state.dirty = true;
            return;
        }
        _ => return,
    };

    let item = items[settings.selected];
    match item {
        SettingId::Theme => {
            let total = crate::theme::BUILTIN_THEMES.len();
            state.theme_index = (state.theme_index + if step > 0 { 1 } else { total - 1 }) % total;
            let next_id = ThemeId::parse(crate::theme::BUILTIN_THEMES[state.theme_index]);
            state.theme = crate::theme::resolve_theme(&next_id, state.color_depth);
            state.status_notice = Some(format!("Theme: {}", state.theme.display_name));
            effects.push(Effect::SaveTheme(next_id));
        }
        SettingId::Color => {
            const MODES: [ColorMode; 3] = [ColorMode::Auto, ColorMode::Always, ColorMode::Never];
            let cur = MODES
                .iter()
                .position(|&m| m == state.color_mode)
                .unwrap_or(0);
            let next = MODES[(cur + if step > 0 { 1 } else { MODES.len() - 1 }) % MODES.len()];
            state.color_mode = next;
            state.color_depth = match next {
                ColorMode::Never => crate::theme::ColorDepth::Monochrome,
                ColorMode::Auto => state.detected_color_depth,
                ColorMode::Always => {
                    if state.detected_color_depth == crate::theme::ColorDepth::Monochrome {
                        crate::theme::ColorDepth::Truecolor
                    } else {
                        state.detected_color_depth
                    }
                }
            };
            let cur_id = ThemeId::parse(&state.theme.id);
            state.theme = crate::theme::resolve_theme(&cur_id, state.color_depth);
            effects.push(Effect::SaveSetting(SettingChange::Color(next)));
        }
        SettingId::Icons => {
            const MODES: [rig_core::IconMode; 4] = [
                rig_core::IconMode::Auto,
                rig_core::IconMode::Unicode,
                rig_core::IconMode::Ascii,
                rig_core::IconMode::Nerd,
            ];
            let cur = MODES
                .iter()
                .position(|&m| m == state.icon_mode)
                .unwrap_or(0);
            let next = MODES
                [(cur + MODES.len() + if step > 0 { 1 } else { MODES.len() - 1 }) % MODES.len()];
            state.icon_mode = next;
            effects.push(Effect::SaveSetting(SettingChange::Icons(next)));
        }
        SettingId::ReducedMotion => {
            state.reduced_motion = !state.reduced_motion;
            effects.push(Effect::SaveSetting(SettingChange::ReducedMotion(
                state.reduced_motion,
            )));
        }
        SettingId::ShowTerminalPane => {
            state.show_terminal_pane = !state.show_terminal_pane;
            effects.push(Effect::SaveSetting(SettingChange::ShowTerminalPane(
                state.show_terminal_pane,
            )));
        }
        SettingId::DefaultExecMode => {
            state.default_exec_mode = match state.default_exec_mode {
                ExecMode::NonInteractive => ExecMode::Interactive,
                ExecMode::Interactive => ExecMode::NonInteractive,
            };
            effects.push(Effect::SaveSetting(SettingChange::DefaultExecMode(
                state.default_exec_mode,
            )));
        }
        SettingId::PrivilegeEscalator => {
            const MODES: [EscalatorMode; 3] = [
                EscalatorMode::Auto,
                EscalatorMode::Sudo,
                EscalatorMode::Doas,
            ];
            let cur = MODES
                .iter()
                .position(|&m| m == state.privilege_escalator)
                .unwrap_or(0);
            let next = MODES[(cur + if step > 0 { 1 } else { MODES.len() - 1 }) % MODES.len()];
            state.privilege_escalator = next;
            effects.push(Effect::SaveSetting(SettingChange::PrivilegeEscalator(next)));
        }
        SettingId::SudoAskpassMode => {
            let next = match state.sudo_askpass_mode {
                AskpassMode::Pty => AskpassMode::Socket,
                AskpassMode::Socket => AskpassMode::Pty,
            };
            state.sudo_askpass_mode = next;
            effects.push(Effect::SaveSetting(SettingChange::SudoAskpassMode(next)));
        }
        SettingId::SudoLoop => {
            state.sudo_loop = !state.sudo_loop;
            effects.push(Effect::SaveSetting(SettingChange::SudoLoop(
                state.sudo_loop,
            )));
        }
        SettingId::AurHelper => {
            let cur = AurHelperMode::ALL
                .iter()
                .position(|&m| m == state.source_status.aur_mode)
                .unwrap_or(0);
            let next = AurHelperMode::ALL[(cur
                + if step > 0 {
                    1
                } else {
                    AurHelperMode::ALL.len() - 1
                })
                % AurHelperMode::ALL.len()];
            state.source_status.aur_mode = next;
            effects.push(Effect::SetAurHelper(next));
        }
        SettingId::AurFetchPolicy => {
            let next = match state.aur_fetch_policy {
                FetchPolicy::Cached => FetchPolicy::Live,
                FetchPolicy::Live => FetchPolicy::Cached,
            };
            state.aur_fetch_policy = next;
            effects.push(Effect::SaveSetting(SettingChange::AurFetchPolicy(next)));
        }
        SettingId::AurEagerPreload => {
            state.aur_eager_preload = !state.aur_eager_preload;
            effects.push(Effect::SaveSetting(SettingChange::AurEagerPreload(
                state.aur_eager_preload,
            )));
        }
        SettingId::PkgbuildReview => {
            state.pkgbuild_review = !state.pkgbuild_review;
            effects.push(Effect::SaveSetting(SettingChange::PkgbuildReview(
                state.pkgbuild_review,
            )));
        }
        SettingId::IgnoreMissingAurHelper => {
            let next = !state.source_status.ignore_missing_aur_helper;
            state.source_status.ignore_missing_aur_helper = next;
            effects.push(Effect::SaveSetting(SettingChange::IgnoreMissingAurHelper(
                next,
            )));
        }
        SettingId::FlatpakFetchPolicy => {
            let next = match state.flatpak_fetch_policy {
                FetchPolicy::Cached => FetchPolicy::Live,
                FetchPolicy::Live => FetchPolicy::Cached,
            };
            state.flatpak_fetch_policy = next;
            effects.push(Effect::SaveSetting(SettingChange::FlatpakFetchPolicy(next)));
        }
        SettingId::FlatpakDefaultScope => {
            let next = match state.flatpak_default_scope {
                FlatpakDefaultScope::User => FlatpakDefaultScope::System,
                FlatpakDefaultScope::System => FlatpakDefaultScope::User,
            };
            state.flatpak_default_scope = next;
            effects.push(Effect::SaveSetting(SettingChange::FlatpakDefaultScope(
                next,
            )));
        }
        SettingId::IgnoreMissingFlatpak => {
            let next = !state.source_status.ignore_missing_flatpak;
            state.source_status.ignore_missing_flatpak = next;
            effects.push(Effect::SaveSetting(SettingChange::IgnoreMissingFlatpak(
                next,
            )));
        }
        SettingId::SnapFetchPolicy => {
            let next = match state.snap_fetch_policy {
                FetchPolicy::Cached => FetchPolicy::Live,
                FetchPolicy::Live => FetchPolicy::Cached,
            };
            state.snap_fetch_policy = next;
            effects.push(Effect::SaveSetting(SettingChange::SnapFetchPolicy(next)));
        }
        SettingId::CacheTtlHours => {
            let presets = SettingId::CACHE_TTL_PRESETS;
            let cur = presets
                .iter()
                .position(|&v| v == state.cache_ttl_hours)
                .unwrap_or(1);
            let next =
                presets[(cur + if step > 0 { 1 } else { presets.len() - 1 }) % presets.len()];
            state.cache_ttl_hours = next;
            effects.push(Effect::SaveSetting(SettingChange::CacheTtlHours(next)));
        }
        SettingId::UpdateSchedule => {
            let presets = UpdateSchedule::PRESETS;
            let cur = presets
                .iter()
                .position(|p| p == &state.update_schedule)
                .unwrap_or(0);
            let next = presets
                [(cur + if step > 0 { 1 } else { presets.len() - 1 }) % presets.len()]
            .clone();
            state.update_schedule = next.clone();
            effects.push(Effect::SaveSetting(SettingChange::UpdateSchedule(next)));
        }
        SettingId::UpdateGuidedChecklist => {
            state.update_guided_checklist = !state.update_guided_checklist;
            effects.push(Effect::SaveSetting(SettingChange::UpdateGuidedChecklist(
                state.update_guided_checklist,
            )));
        }
        SettingId::UpdateBackgroundWarmup => {
            state.update_background_warmup = !state.update_background_warmup;
            effects.push(Effect::SaveSetting(SettingChange::UpdateBackgroundWarmup(
                state.update_background_warmup,
            )));
        }
        SettingId::TerminalProgress => {
            state.terminal_progress = !state.terminal_progress;
            effects.push(Effect::SaveSetting(SettingChange::TerminalProgress(
                state.terminal_progress,
            )));
        }
        SettingId::TerminalOsc52 => {
            state.terminal_osc52 = !state.terminal_osc52;
            effects.push(Effect::SaveSetting(SettingChange::TerminalOsc52(
                state.terminal_osc52,
            )));
        }
        SettingId::ScrollbackRows => {
            let presets = SettingId::SCROLLBACK_PRESETS;
            let cur = presets
                .iter()
                .position(|&v| v == state.scrollback_rows)
                .unwrap_or(2);
            let next =
                presets[(cur + if step > 0 { 1 } else { presets.len() - 1 }) % presets.len()];
            state.scrollback_rows = next;
            effects.push(Effect::SaveSetting(SettingChange::ScrollbackRows(next)));
        }
        SettingId::SearchSmartCase => {
            state.search_config.smart_case = !state.search_config.smart_case;
            effects.push(Effect::SaveSetting(SettingChange::SearchSmartCase(
                state.search_config.smart_case,
            )));
        }
        SettingId::SearchNormalizeLatin => {
            state.search_config.normalize_latin = !state.search_config.normalize_latin;
            effects.push(Effect::SaveSetting(SettingChange::SearchNormalizeLatin(
                state.search_config.normalize_latin,
            )));
        }
    }
    state.dirty = true;
}

pub(super) fn handle_aur_helper_picker_key(
    state: &mut AppState,
    key: KeyEvent,
    effects: &mut Vec<Effect>,
) {
    let Some(ModalState::AurHelperPicker(mut picker)) = state.modal.clone() else {
        return;
    };
    let len = AurHelperMode::ALL.len();
    match (key.code, key.modifiers) {
        (KeyCode::Down | KeyCode::Char('j'), KeyModifiers::NONE) => {
            picker.selected = (picker.selected + 1) % len;
            state.modal = Some(ModalState::AurHelperPicker(picker));
            state.dirty = true;
        }
        (KeyCode::Up | KeyCode::Char('k'), KeyModifiers::NONE) => {
            picker.selected = (picker.selected + len - 1) % len;
            state.modal = Some(ModalState::AurHelperPicker(picker));
            state.dirty = true;
        }
        (KeyCode::Enter, KeyModifiers::NONE) => {
            let mode = AurHelperMode::ALL[picker.selected];
            state.source_status.aur_mode = mode;
            state.modal = None;
            state.status_notice = Some(format!("AUR helper preference set to: {}", mode.as_str()));
            state.dirty = true;
            effects.push(Effect::SetAurHelper(mode));
        }
        (KeyCode::Esc | KeyCode::Char('q'), _) => {
            state.modal = None;
            state.dirty = true;
        }
        (KeyCode::Char('c'), m) if m.ctrl => {
            state.modal = None;
            state.dirty = true;
        }
        _ => {}
    }
}

pub(super) fn handle_detail_overlay_key(
    state: &mut AppState,
    key: KeyEvent,
    effects: &mut Vec<Effect>,
) {
    if key.modifiers.ctrl && matches!(key.code, KeyCode::Char('c')) {
        apply_action(state, Action::Quit, effects);
        return;
    }
    if let Some(action) = state.keymap.lookup_list_action(&key) {
        match action {
            Action::BackOut | Action::ToggleDetail => {
                state.modal = None;
                state.dirty = true;
                return;
            }
            Action::ToggleHelp => {
                state.modal = Some(ModalState::Help);
                state.dirty = true;
                return;
            }
            Action::CycleTheme => {
                apply_action(state, Action::CycleTheme, effects);
                return;
            }
            Action::MoveDown => {
                scroll_detail_by(state, 1);
                return;
            }
            Action::MoveUp => {
                scroll_detail_by(state, -1);
                return;
            }
            Action::ScrollDetailDown => {
                scroll_detail_by(state, 2);
                return;
            }
            Action::ScrollDetailUp => {
                scroll_detail_by(state, -2);
                return;
            }
            Action::HalfPageDown => {
                scroll_detail_by(state, 10);
                return;
            }
            Action::HalfPageUp => {
                scroll_detail_by(state, -10);
                return;
            }
            Action::GoTop => {
                if state.detail_scroll != 0 {
                    state.detail_scroll = 0;
                    state.dirty = true;
                }
                return;
            }
            Action::GoBottom => {
                let max_scroll = detail_max_scroll(state);
                if state.detail_scroll != max_scroll {
                    state.detail_scroll = max_scroll;
                    state.dirty = true;
                }
                return;
            }
            _ => {}
        }
    }

    // Always support hardware navigation keys even if the user remapped vim keys.
    match (key.code, key.modifiers) {
        (KeyCode::Esc, _) => {
            state.modal = None;
            state.dirty = true;
        }
        (KeyCode::Down, KeyModifiers::NONE) => scroll_detail_by(state, 1),
        (KeyCode::Up, KeyModifiers::NONE) => scroll_detail_by(state, -1),
        (KeyCode::PageDown, _) => scroll_detail_by(state, 10),
        (KeyCode::PageUp, _) => scroll_detail_by(state, -10),
        (KeyCode::Home, KeyModifiers::NONE) => {
            if state.detail_scroll != 0 {
                state.detail_scroll = 0;
                state.dirty = true;
            }
        }
        (KeyCode::End, KeyModifiers::NONE) => {
            let max_scroll = detail_max_scroll(state);
            if state.detail_scroll != max_scroll {
                state.detail_scroll = max_scroll;
                state.dirty = true;
            }
        }
        _ => {}
    }
}

fn aur_plan_targets(plan: &TxPlan) -> Vec<String> {
    let mut aur_targets: Vec<String> = Vec::new();
    for k in plan
        .to_install
        .iter()
        .chain(plan.to_upgrade.iter())
        .chain(plan.explicit_targets.iter())
    {
        if k.backend == BackendId::Aur {
            let s = k.name.to_string();
            if !aur_targets.contains(&s) {
                aur_targets.push(s);
            }
        }
    }
    aur_targets
}

pub(super) fn handle_confirm_modal_key(
    state: &mut AppState,
    key: KeyEvent,
    effects: &mut Vec<Effect>,
) {
    let max_scroll = match &state.modal {
        Some(ModalState::Confirm(confirm)) => confirm_max_scroll(state, confirm),
        _ => return,
    };
    let Some(ModalState::Confirm(confirm)) = &mut state.modal else {
        return;
    };

    if key.code == KeyCode::Esc || (key.modifiers.ctrl && matches!(key.code, KeyCode::Char('c'))) {
        state.modal = None;
        state.dirty = true;
        return;
    }

    if key.code == KeyCode::Enter && key.modifiers == KeyModifiers::NONE {
        if confirm.can_confirm() {
            let aur_targets = if state.pkgbuild_review {
                aur_plan_targets(&confirm.plan)
            } else {
                Vec::new()
            };
            if !aur_targets.is_empty() {
                let first = aur_targets[0].clone();
                let interactive = confirm.default_interactive;
                let saved = confirm.clone();
                state.modal = Some(ModalState::Pkgbuild(Box::new(PkgbuildModalState {
                    pkg_name: first.clone(),
                    aur_targets,
                    target_idx: 0,
                    loading: true,
                    error: None,
                    content: None,
                    previous: None,
                    show_diff: false,
                    scroll_offset: 0,
                    return_confirm: Some(saved),
                    pending_exec_interactive: Some(interactive),
                    baseline_saved: false,
                })));
                state.dirty = true;
                effects.push(Effect::FetchPkgbuild {
                    name: first,
                    force_refresh: false,
                });
                return;
            }
            let plan = confirm.plan.clone();
            let interactive = confirm.default_interactive;
            state.last_exec_plan = Some(plan.clone());
            state.modal = None;
            state.dirty = true;
            effects.push(Effect::ExecutePlan { plan, interactive });
        } else {
            state.status_notice = Some(if !confirm.plan.conflicts.is_empty() {
                "Cannot confirm while unresolved conflicts exist.".to_owned()
            } else {
                "Type exact CONFIRM in uppercase to authorize protected package removal.".to_owned()
            });
            state.dirty = true;
        }
        return;
    }

    if key.code == KeyCode::Char('i')
        && key.modifiers == KeyModifiers::NONE
        && confirm.can_confirm()
    {
        let aur_targets = if state.pkgbuild_review {
            aur_plan_targets(&confirm.plan)
        } else {
            Vec::new()
        };
        if !aur_targets.is_empty() {
            let first = aur_targets[0].clone();
            let saved = confirm.clone();
            state.modal = Some(ModalState::Pkgbuild(Box::new(PkgbuildModalState {
                pkg_name: first.clone(),
                aur_targets,
                target_idx: 0,
                loading: true,
                error: None,
                content: None,
                previous: None,
                show_diff: false,
                scroll_offset: 0,
                return_confirm: Some(saved),
                pending_exec_interactive: Some(true),
                baseline_saved: false,
            })));
            state.dirty = true;
            effects.push(Effect::FetchPkgbuild {
                name: first,
                force_refresh: false,
            });
            return;
        }
        let plan = confirm.plan.clone();
        state.last_exec_plan = Some(plan.clone());
        state.modal = None;
        state.dirty = true;
        effects.push(Effect::ExecutePlan {
            plan,
            interactive: true,
        });
        return;
    }

    if key.code == KeyCode::Char('v')
        && key.modifiers == KeyModifiers::NONE
        && !confirm.requires_confirm_word()
    {
        let aur_targets = aur_plan_targets(&confirm.plan);
        if !aur_targets.is_empty() {
            if !state.pkgbuild_review {
                state.status_notice = Some(
                    "PKGBUILD review is disabled (set pkgbuild_review = true under [general] in config.toml and press R to reload)."
                        .to_owned(),
                );
                state.dirty = true;
                return;
            }
            let first = aur_targets[0].clone();
            let saved = confirm.clone();
            state.modal = Some(ModalState::Pkgbuild(Box::new(PkgbuildModalState {
                pkg_name: first.clone(),
                aur_targets,
                target_idx: 0,
                loading: true,
                error: None,
                content: None,
                previous: None,
                show_diff: false,
                scroll_offset: 0,
                return_confirm: Some(saved),
                pending_exec_interactive: None,
                baseline_saved: false,
            })));
            state.dirty = true;
            effects.push(Effect::FetchPkgbuild {
                name: first,
                force_refresh: false,
            });
            return;
        }
    }

    let scroll_delta: Option<isize> = match (key.code, key.modifiers) {
        (KeyCode::Down, KeyModifiers::NONE) => Some(1),
        (KeyCode::Up, KeyModifiers::NONE) => Some(-1),
        (KeyCode::PageDown, _) => Some(8),
        (KeyCode::PageUp, _) => Some(-8),
        (KeyCode::Char('j'), KeyModifiers::NONE) if !confirm.requires_confirm_word() => Some(1),
        (KeyCode::Char('k'), KeyModifiers::NONE) if !confirm.requires_confirm_word() => Some(-1),
        (KeyCode::Char('g'), KeyModifiers::NONE) if !confirm.requires_confirm_word() => {
            if confirm.scroll_offset != 0 {
                confirm.scroll_offset = 0;
                state.dirty = true;
            }
            return;
        }
        (KeyCode::Char('G'), _) if !confirm.requires_confirm_word() => {
            if confirm.scroll_offset != max_scroll {
                confirm.scroll_offset = max_scroll;
                state.dirty = true;
            }
            return;
        }
        _ => None,
    };
    if let Some(delta) = scroll_delta {
        let next = if delta >= 0 {
            confirm
                .scroll_offset
                .saturating_add(delta as usize)
                .min(max_scroll)
        } else {
            confirm.scroll_offset.saturating_sub(delta.unsigned_abs())
        };
        if next != confirm.scroll_offset {
            confirm.scroll_offset = next;
            state.dirty = true;
        }
        return;
    }

    if confirm.requires_confirm_word()
        && let Some(req) = map_text_input_request(&key)
        && let Some(changed) = confirm.confirm_input.handle(req)
        && (changed.value || changed.cursor)
    {
        state.dirty = true;
    }
}

pub(super) fn handle_pkgbuild_modal_key(
    state: &mut AppState,
    key: KeyEvent,
    effects: &mut Vec<Effect>,
) {
    let max_scroll = match &state.modal {
        Some(ModalState::Pkgbuild(pb)) => pkgbuild_max_scroll(state, pb),
        _ => return,
    };
    let Some(ModalState::Pkgbuild(pb)) = &mut state.modal else {
        return;
    };

    if matches!(key.code, KeyCode::Esc | KeyCode::Char('q'))
        || (key.modifiers.ctrl && matches!(key.code, KeyCode::Char('c')))
    {
        state.modal = pb.return_confirm.take().map(ModalState::Confirm);
        state.dirty = true;
        return;
    }

    match (key.code, key.modifiers) {
        (KeyCode::Enter, KeyModifiers::NONE) => {
            let Some(interactive) = pb.pending_exec_interactive else {
                return;
            };
            if pb.loading {
                return;
            }
            if pb.error.is_some() {
                state.status_notice =
                    Some("Fetch the PKGBUILD (r) or cancel (Esc) before proceeding.".to_owned());
                state.dirty = true;
                return;
            }
            let Some(content) = pb.content.clone() else {
                return;
            };
            effects.push(Effect::SavePkgbuildBaseline {
                name: pb.pkg_name.clone(),
                content,
            });
            if pb.target_idx + 1 < pb.aur_targets.len() {
                pb.target_idx += 1;
                let name = pb.aur_targets[pb.target_idx].clone();
                pb.pkg_name = name.clone();
                pb.loading = true;
                pb.error = None;
                pb.content = None;
                pb.previous = None;
                pb.baseline_saved = false;
                pb.scroll_offset = 0;
                state.dirty = true;
                effects.push(Effect::FetchPkgbuild {
                    name,
                    force_refresh: false,
                });
            } else if let Some(confirm) = pb.return_confirm.take() {
                let plan = confirm.plan;
                state.last_exec_plan = Some(plan.clone());
                state.modal = None;
                state.dirty = true;
                effects.push(Effect::ExecutePlan { plan, interactive });
            }
        }
        (KeyCode::Char('j') | KeyCode::Down, KeyModifiers::NONE) => {
            let next = pb.scroll_offset.saturating_add(1).min(max_scroll);
            if next != pb.scroll_offset {
                pb.scroll_offset = next;
                state.dirty = true;
            }
        }
        (KeyCode::Char('k') | KeyCode::Up, KeyModifiers::NONE) => {
            let next = pb.scroll_offset.saturating_sub(1);
            if next != pb.scroll_offset {
                pb.scroll_offset = next;
                state.dirty = true;
            }
        }
        (KeyCode::Char('d'), KeyModifiers::CTRL) | (KeyCode::PageDown, _) => {
            let next = pb.scroll_offset.saturating_add(12).min(max_scroll);
            if next != pb.scroll_offset {
                pb.scroll_offset = next;
                state.dirty = true;
            }
        }
        (KeyCode::Char('u'), KeyModifiers::CTRL) | (KeyCode::PageUp, _) => {
            let next = pb.scroll_offset.saturating_sub(12);
            if next != pb.scroll_offset {
                pb.scroll_offset = next;
                state.dirty = true;
            }
        }
        (KeyCode::Char('g') | KeyCode::Home, KeyModifiers::NONE) => {
            if pb.scroll_offset != 0 {
                pb.scroll_offset = 0;
                state.dirty = true;
            }
        }
        (KeyCode::Char('G'), _) | (KeyCode::End, _) => {
            if pb.scroll_offset != max_scroll {
                pb.scroll_offset = max_scroll;
                state.dirty = true;
            }
        }
        (KeyCode::Char('d'), KeyModifiers::NONE) => {
            pb.show_diff = !pb.show_diff;
            pb.scroll_offset = 0;
            state.dirty = true;
        }
        (KeyCode::Char('a'), KeyModifiers::NONE) => {
            if let Some(content) = pb.content.clone() {
                let name = pb.pkg_name.clone();
                pb.previous = Some(content.clone());
                pb.baseline_saved = true;
                state.status_notice = Some(format!("Saved PKGBUILD baseline for '{name}'."));
                state.dirty = true;
                effects.push(Effect::SavePkgbuildBaseline { name, content });
            }
        }
        (KeyCode::Char('r'), KeyModifiers::NONE) => {
            let name = pb.pkg_name.clone();
            pb.loading = true;
            pb.error = None;
            pb.scroll_offset = 0;
            state.dirty = true;
            effects.push(Effect::FetchPkgbuild {
                name,
                force_refresh: true,
            });
        }
        (KeyCode::Char('y'), KeyModifiers::NONE) => {
            if !state.terminal_osc52 {
                state.status_notice = Some("Clipboard copy disabled in config.".to_owned());
                state.dirty = true;
            } else if let Some(content) = pb.content.clone() {
                let label = format!("PKGBUILD ({})", pb.pkg_name);
                state.status_notice = Some(format!("Copied {label}"));
                state.dirty = true;
                effects.push(Effect::CopyToClipboard {
                    label,
                    text: content,
                });
            }
        }
        (KeyCode::Tab | KeyCode::Char(']'), KeyModifiers::NONE)
            if pb.aur_targets.len() > 1 && pb.pending_exec_interactive.is_none() =>
        {
            pb.target_idx = (pb.target_idx + 1) % pb.aur_targets.len();
            let name = pb.aur_targets[pb.target_idx].clone();
            pb.pkg_name = name.clone();
            pb.loading = true;
            pb.error = None;
            pb.content = None;
            pb.previous = None;
            pb.baseline_saved = false;
            pb.scroll_offset = 0;
            state.dirty = true;
            effects.push(Effect::FetchPkgbuild {
                name,
                force_refresh: false,
            });
        }
        (KeyCode::BackTab, _) | (KeyCode::Char('['), KeyModifiers::NONE)
            if pb.aur_targets.len() > 1 && pb.pending_exec_interactive.is_none() =>
        {
            let len = pb.aur_targets.len();
            pb.target_idx = (pb.target_idx + len - 1) % len;
            let name = pb.aur_targets[pb.target_idx].clone();
            pb.pkg_name = name.clone();
            pb.loading = true;
            pb.error = None;
            pb.content = None;
            pb.previous = None;
            pb.baseline_saved = false;
            pb.scroll_offset = 0;
            state.dirty = true;
            effects.push(Effect::FetchPkgbuild {
                name,
                force_refresh: false,
            });
        }
        _ => {}
    }
}

pub(super) fn handle_password_modal_key(
    state: &mut AppState,
    key: KeyEvent,
    effects: &mut Vec<Effect>,
) {
    let Some(ModalState::Password(pw)) = &mut state.modal else {
        return;
    };

    if key.code == KeyCode::Esc || (key.modifiers.ctrl && matches!(key.code, KeyCode::Char('c'))) {
        pw.input.reset();
        state.last_exec_plan = None;
        state.modal = None;
        state.status_notice = Some("Authentication cancelled.".to_owned());
        state.dirty = true;
        return;
    }

    if key.code == KeyCode::Enter && key.modifiers == KeyModifiers::NONE {
        let password = pw.input.take();
        let plan = pw.pending_plan.clone();
        let interactive = pw.pending_interactive;
        state.modal = None;
        state.dirty = true;
        effects.push(Effect::SubmitSudoPassword {
            plan,
            interactive,
            password,
        });
        return;
    }

    if let Some(req) = map_text_input_request(&key) {
        let prev_len = pw.input.char_count();
        let prev_cur = pw.input.cursor();
        match req {
            InputRequest::InsertChar(c) => pw.input.insert_char(c),
            InputRequest::DeletePrevChar => pw.input.delete_prev_char(),
            InputRequest::DeleteNextChar => pw.input.delete_next_char(),
            InputRequest::GoToPrevChar => pw.input.move_left(),
            InputRequest::GoToNextChar => pw.input.move_right(),
            InputRequest::GoToStart => pw.input.move_start(),
            InputRequest::GoToEnd => pw.input.move_end(),
            InputRequest::DeletePrevWord => pw.input.delete_prev_word(),
            InputRequest::DeleteFromStart => pw.input.delete_from_start(),
            _ => {}
        }
        if pw.input.char_count() != prev_len || pw.input.cursor() != prev_cur {
            state.dirty = true;
        }
    }
}

pub(super) fn handle_exec_modal_key(
    state: &mut AppState,
    key: KeyEvent,
    effects: &mut Vec<Effect>,
) {
    let Some(ModalState::Exec(exec)) = &mut state.modal else {
        return;
    };

    if exec.running && exec.interactive {
        if key.modifiers == KeyModifiers::CTRL && matches!(key.code, KeyCode::Char(']')) {
            exec.interactive = false;
            state.dirty = true;
            return;
        }
        match key.code {
            KeyCode::PageUp => {
                let max_scroll = exec.term_snapshot.as_ref().map_or(0, |s| s.scrollback_len);
                let next = exec.scroll_offset.saturating_add(5).min(max_scroll);
                if next != exec.scroll_offset {
                    exec.scroll_offset = next;
                    state.dirty = true;
                    effects.push(Effect::TermScroll(next));
                }
                return;
            }
            KeyCode::PageDown => {
                let next = exec.scroll_offset.saturating_sub(5);
                if next != exec.scroll_offset {
                    exec.scroll_offset = next;
                    state.dirty = true;
                    effects.push(Effect::TermScroll(next));
                }
                return;
            }
            _ => {}
        }
        if let Some(bytes) = encode_key_for_pty(&key) {
            effects.push(Effect::TermWrite(bytes));
        }
        return;
    }

    // Inline double-confirm guard for cancelling an active transaction via `c`.
    if exec.running && exec.confirm_cancel {
        exec.confirm_cancel = false;
        state.dirty = true;
        if matches!(
            (key.code, key.modifiers),
            (KeyCode::Char('y' | 'Y' | 'c'), KeyModifiers::NONE)
                | (KeyCode::Char('c'), KeyModifiers::CTRL)
        ) {
            effects.push(Effect::CancelExec);
        }
        return;
    }

    match (key.code, key.modifiers) {
        (KeyCode::Char('t'), KeyModifiers::NONE) => {
            exec.term_expanded = !exec.term_expanded;
            exec.full_log_view = false;
            state.dirty = true;
        }
        (KeyCode::Char('l'), KeyModifiers::NONE) if !exec.running => {
            if exec.full_log_view && exec.term_expanded {
                exec.full_log_view = false;
                exec.term_expanded = false;
                exec.scroll_offset = 0;
                state.dirty = true;
                effects.push(Effect::TermScroll(0));
            } else {
                let top = exec.term_snapshot.as_ref().map_or(0, |s| s.scrollback_len);
                exec.full_log_view = true;
                exec.term_expanded = true;
                exec.scroll_offset = top;
                state.dirty = true;
                effects.push(Effect::TermScroll(top));
            }
        }
        (KeyCode::Char('i'), KeyModifiers::NONE) if exec.running => {
            exec.interactive = true;
            exec.term_expanded = true;
            state.dirty = true;
        }
        (KeyCode::Char('r'), KeyModifiers::NONE)
            if !exec.running && exec.completion.as_ref().is_some_and(|c| !c.success) =>
        {
            if let Some(plan) = exec.origin_plan.clone() {
                state.last_exec_plan = Some(plan.clone());
                state.modal = None;
                state.dirty = true;
                effects.push(Effect::ExecutePlan {
                    plan,
                    interactive: true,
                });
            }
        }
        (KeyCode::PageUp, _) => {
            let max_scroll = exec.term_snapshot.as_ref().map_or(0, |s| s.scrollback_len);
            let next = exec.scroll_offset.saturating_add(5).min(max_scroll);
            if next != exec.scroll_offset {
                exec.scroll_offset = next;
                state.dirty = true;
                effects.push(Effect::TermScroll(next));
            }
        }
        (KeyCode::PageDown, _) => {
            let next = exec.scroll_offset.saturating_sub(5);
            if next != exec.scroll_offset {
                exec.scroll_offset = next;
                state.dirty = true;
                effects.push(Effect::TermScroll(next));
            }
        }
        (KeyCode::Char('c'), KeyModifiers::NONE) if exec.running => {
            exec.confirm_cancel = true;
            state.dirty = true;
        }
        (KeyCode::Char('c'), m) if m.ctrl && exec.running => {
            effects.push(Effect::CancelExec);
        }
        (KeyCode::Char('c'), m) if m.ctrl && !exec.running => {
            state.modal = None;
            state.dirty = true;
        }
        (KeyCode::Esc | KeyCode::Enter, KeyModifiers::NONE) if !exec.running => {
            state.modal = None;
            state.dirty = true;
        }
        _ => {}
    }
}

pub(super) fn handle_status_modal_key(
    state: &mut AppState,
    key: KeyEvent,
    effects: &mut Vec<Effect>,
) {
    match (key.code, key.modifiers) {
        (KeyCode::Esc | KeyCode::Char('q' | 'S'), _) => {
            state.modal = None;
            state.dirty = true;
        }
        (KeyCode::Char('c'), m) if m.ctrl => {
            state.modal = None;
            state.dirty = true;
        }
        (KeyCode::Char('r'), KeyModifiers::NONE) => {
            if let Some(ModalState::Status(st)) = &mut state.modal {
                st.loading = true;
                st.error = None;
                state.dirty = true;
                effects.push(Effect::LoadSystemStatus);
            }
        }
        (KeyCode::Char('c'), KeyModifiers::NONE) => {
            state.modal = Some(ModalState::Clean(CleanModalState {
                loading: true,
                report: None,
                selected: 0,
                checked: std::collections::BTreeSet::new(),
                error: None,
            }));
            state.dirty = true;
            effects.push(Effect::LoadCleanReport);
        }
        _ => {}
    }
}

pub(super) fn handle_clean_modal_key(
    state: &mut AppState,
    key: KeyEvent,
    effects: &mut Vec<Effect>,
) {
    let Some(ModalState::Clean(cm)) = &mut state.modal else {
        return;
    };
    match (key.code, key.modifiers) {
        (KeyCode::Esc | KeyCode::Char('q'), _) => {
            state.modal = None;
            state.dirty = true;
        }
        (KeyCode::Char('c'), m) if m.ctrl => {
            state.modal = None;
            state.dirty = true;
        }
        (KeyCode::Char('r'), KeyModifiers::NONE) => {
            cm.loading = true;
            cm.error = None;
            state.dirty = true;
            effects.push(Effect::LoadCleanReport);
        }
        (KeyCode::Down | KeyCode::Char('j'), KeyModifiers::NONE) => {
            if let Some(ref rep) = cm.report
                && !rep.items.is_empty()
            {
                cm.selected = (cm.selected + 1) % rep.items.len();
                state.dirty = true;
            }
        }
        (KeyCode::Up | KeyCode::Char('k'), KeyModifiers::NONE) => {
            if let Some(ref rep) = cm.report
                && !rep.items.is_empty()
            {
                cm.selected = (cm.selected + rep.items.len() - 1) % rep.items.len();
                state.dirty = true;
            }
        }
        (KeyCode::Char(' '), KeyModifiers::NONE) => {
            if let Some(ref rep) = cm.report
                && let Some(item) = rep.items.get(cm.selected)
                && item.available
            {
                if !cm.checked.insert(item.id) {
                    cm.checked.remove(&item.id);
                }
                state.dirty = true;
            }
        }
        (KeyCode::Char('a'), KeyModifiers::NONE) => {
            if let Some(ref rep) = cm.report {
                let avail: Vec<_> = rep
                    .items
                    .iter()
                    .filter(|i| i.available)
                    .map(|i| i.id)
                    .collect();
                let all_checked =
                    !avail.is_empty() && avail.iter().all(|id| cm.checked.contains(id));
                cm.checked.clear();
                if !all_checked {
                    for id in avail {
                        cm.checked.insert(id);
                    }
                }
                state.dirty = true;
            }
        }
        (KeyCode::Enter, KeyModifiers::NONE) => {
            let selected: Vec<_> = cm.checked.iter().copied().collect();
            if selected.is_empty() {
                return;
            }
            state.modal = None;
            state.dirty = true;
            effects.push(Effect::RunCleanup(selected));
        }
        _ => {}
    }
}

pub(super) fn encode_key_for_pty(key: &KeyEvent) -> Option<Vec<u8>> {
    let mut bytes = if key.modifiers.ctrl
        && let KeyCode::Char(c) = key.code
    {
        vec![(c.to_ascii_lowercase() as u8) & 0x1f]
    } else {
        match key.code {
            KeyCode::Char(c) => {
                let mut buf = [0u8; 4];
                c.encode_utf8(&mut buf).as_bytes().to_vec()
            }
            KeyCode::Enter => b"\r".to_vec(),
            KeyCode::Backspace => b"\x7f".to_vec(),
            KeyCode::Tab => {
                if key.modifiers.shift {
                    return Some(b"\x1b[Z".to_vec());
                }
                b"\t".to_vec()
            }
            KeyCode::BackTab => return Some(b"\x1b[Z".to_vec()),
            KeyCode::Esc => return Some(b"\x1b".to_vec()),
            KeyCode::Up => b"\x1b[A".to_vec(),
            KeyCode::Down => b"\x1b[B".to_vec(),
            KeyCode::Right => b"\x1b[C".to_vec(),
            KeyCode::Left => b"\x1b[D".to_vec(),
            KeyCode::Home => b"\x1b[H".to_vec(),
            KeyCode::End => b"\x1b[F".to_vec(),
            KeyCode::Insert => b"\x1b[2~".to_vec(),
            KeyCode::Delete => b"\x1b[3~".to_vec(),
            KeyCode::PageUp => b"\x1b[5~".to_vec(),
            KeyCode::PageDown => b"\x1b[6~".to_vec(),
            KeyCode::F(n) => match n {
                1 => b"\x1bOP".to_vec(),
                2 => b"\x1bOQ".to_vec(),
                3 => b"\x1bOR".to_vec(),
                4 => b"\x1bOS".to_vec(),
                5 => b"\x1b[15~".to_vec(),
                6 => b"\x1b[17~".to_vec(),
                7 => b"\x1b[18~".to_vec(),
                8 => b"\x1b[19~".to_vec(),
                9 => b"\x1b[20~".to_vec(),
                10 => b"\x1b[21~".to_vec(),
                11 => b"\x1b[23~".to_vec(),
                12 => b"\x1b[24~".to_vec(),
                _ => return None,
            },
        }
    };
    if key.modifiers.alt && !bytes.starts_with(b"\x1b") {
        let mut out = Vec::with_capacity(bytes.len() + 1);
        out.push(0x1b);
        out.append(&mut bytes);
        return Some(out);
    }
    Some(bytes)
}
