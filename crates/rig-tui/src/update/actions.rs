use super::*;

pub(super) fn apply_action(state: &mut AppState, action: Action, effects: &mut Vec<Effect>) {
    match action {
        Action::MoveDown => move_selection(state, 1, effects),
        Action::MoveUp => move_selection(state, -1, effects),
        Action::PrevFilter => cycle_chip_filter(state, -1, effects),
        Action::NextFilter => cycle_chip_filter(state, 1, effects),
        Action::ScrollDetailDown => {
            scroll_detail_by(state, 2);
        }
        Action::ScrollDetailUp => {
            scroll_detail_by(state, -2);
        }
        Action::HalfPageDown => move_selection(state, 10, effects),
        Action::HalfPageUp => move_selection(state, -10, effects),
        Action::GoTop => {
            if !state.filtered.is_empty() && state.selected_idx != Some(0) {
                state.selected_idx = Some(0);
                state.detail_scroll = 0;
                state.dirty = true;
                maybe_request_detail(state, effects);
            }
        }
        Action::GoBottom => {
            if let Some(last) = state.filtered.len().checked_sub(1)
                && state.selected_idx != Some(last)
            {
                state.selected_idx = Some(last);
                state.detail_scroll = 0;
                state.dirty = true;
                maybe_request_detail(state, effects);
            }
        }
        Action::NextTab => switch_tab(state, state.active_tab.next(), effects),
        Action::PrevTab => switch_tab(state, state.active_tab.prev(), effects),
        Action::SwitchTab(tab) => switch_tab(state, tab, effects),
        Action::FocusSearch => {
            state.focus = FocusPane::Search;
            state.dirty = true;
        }
        Action::ToggleDetail => {
            if LayoutBreakpoint::from_width(state.viewport.0) == LayoutBreakpoint::Wide {
                if matches!(state.modal, Some(ModalState::DetailOverlay)) {
                    state.modal = None;
                } else {
                    state.status_notice =
                        Some("Package Info pane is already visible on wide screens.".to_owned());
                }
                state.dirty = true;
                return;
            }
            state.modal = match state.modal {
                Some(ModalState::DetailOverlay) => None,
                _ => Some(ModalState::DetailOverlay),
            };
            state.dirty = true;
        }
        Action::ToggleHelp => {
            state.modal = match state.modal {
                Some(ModalState::Help) => None,
                _ => Some(ModalState::Help),
            };
            state.dirty = true;
        }
        Action::CycleTheme => {
            state.cycle_theme();
            state.status_notice = Some(format!("Theme: {}", state.theme.display_name));
            state.dirty = true;
            effects.push(Effect::SaveTheme(ThemeId::parse(&state.theme.id)));
        }
        Action::ToggleReducedMotion => {
            state.reduced_motion = !state.reduced_motion;
            state.status_notice = Some(if state.reduced_motion {
                "Reduced motion enabled".to_owned()
            } else {
                "Reduced motion disabled".to_owned()
            });
            state.dirty = true;
        }
        Action::ToggleMark => {
            if let Some((_, pkg)) = state.selected_package() {
                let key = pkg.key.clone();
                if !state.marked.remove(&key) {
                    state.marked.insert(key);
                }
                state.recompute_queue_size();
                state.dirty = true;
            }
        }
        Action::ClearMarks => {
            if !state.marked.is_empty() {
                let count = state.marked.len();
                state.marked.clear();
                state.recompute_queue_size();
                let noun = if count == 1 { "package" } else { "packages" };
                state.status_notice = Some(format!("Cleared {count} selected {noun}."));
                state.dirty = true;
            }
        }
        Action::RefreshCatalog => {
            if state.active_tab == Tab::Install
                && state.active_chip == ChipFilter::Aur
                && state.has_aur_helper
            {
                state.aur_catalog_state = AurCatalogState::Loading {
                    phase: "Refreshing AUR catalog from aur.archlinux.org...".to_owned(),
                    bytes_done: None,
                    bytes_total: None,
                };
                state.status_notice = Some("Refreshing AUR catalog...".to_owned());
                state.dirty = true;
                effects.push(Effect::LoadAurCatalog {
                    force_refresh: true,
                });
            } else if state.active_tab == Tab::Install
                && state.active_chip == ChipFilter::Flatpak
                && state.has_flatpak
            {
                state.flatpak_catalog_state = FlatpakCatalogState::Loading {
                    phase: "Fetching Flatpak apps from remotes...".to_owned(),
                };
                state.status_notice = Some("Refreshing Flatpak catalog...".to_owned());
                state.dirty = true;
                effects.push(Effect::LoadFlatpakCatalog {
                    force_refresh: true,
                });
            } else if state.active_tab == Tab::Install
                && state.active_chip == ChipFilter::Snap
                && state.has_snap
            {
                state.snap_catalog_state = SnapCatalogState::Loading {
                    phase: "Querying featured Snap Store packages...".to_owned(),
                };
                state.status_notice = Some("Refreshing Snap catalog...".to_owned());
                state.dirty = true;
                effects.push(Effect::LoadSnapCatalog {
                    force_refresh: true,
                });
            } else {
                state.catalog_loading = true;
                state.status_notice = Some("Refreshing package catalog...".to_owned());
                state.dirty = true;
                effects.push(Effect::RefreshCatalog);
            }
        }
        Action::ReloadConfig => {
            state.dirty = true;
            effects.push(Effect::ReloadConfig);
        }
        Action::OpenSettings => {
            state.modal = Some(ModalState::Settings(SettingsModalState { selected: 0 }));
            state.dirty = true;
        }
        Action::OpenStatus => {
            state.modal = Some(ModalState::Status(StatusModalState {
                loading: true,
                snapshot: None,
                error: None,
            }));
            state.dirty = true;
            effects.push(Effect::LoadSystemStatus);
        }
        Action::OpenAddRepo => {
            let input = tui_input::Input::default();
            let preview = plan_add_repo(input.value(), &state.repo_caps);
            state.modal = Some(ModalState::AddRepo(AddRepoModalState { input, preview }));
            state.dirty = true;
        }
        Action::OpenAurHelperPicker => {
            if state.source_status.populated && !state.source_status.is_arch {
                state.status_notice =
                    Some("AUR is only available on Arch-based Linux distributions.".to_owned());
                state.dirty = true;
                return;
            }
            let selected = AurHelperMode::ALL
                .iter()
                .position(|&m| m == state.source_status.aur_mode)
                .unwrap_or(0);
            state.modal = Some(ModalState::AurHelperPicker(AurHelperPickerState {
                selected,
            }));
            state.dirty = true;
        }
        Action::ViewPkgbuild => {
            if !state.pkgbuild_review {
                state.status_notice = Some(
                    "PKGBUILD review is disabled (set pkgbuild_review = true under [general] in config.toml and press R to reload)."
                        .to_owned(),
                );
                state.dirty = true;
                return;
            }
            let Some((_, pkg)) = state.selected_package() else {
                state.status_notice =
                    Some("Select an AUR package to view its PKGBUILD.".to_owned());
                state.dirty = true;
                return;
            };
            if pkg.key.backend != BackendId::Aur {
                state.status_notice =
                    Some("PKGBUILD review is available for AUR packages.".to_owned());
                state.dirty = true;
                return;
            }
            if !state.has_aur_helper {
                state.status_notice =
                    Some("No AUR helper (paru/yay) available to fetch PKGBUILD.".to_owned());
                state.dirty = true;
                return;
            }
            let name = pkg.key.name.to_string();
            state.modal = Some(ModalState::Pkgbuild(Box::new(PkgbuildModalState {
                pkg_name: name.clone(),
                aur_targets: vec![name.clone()],
                target_idx: 0,
                loading: true,
                error: None,
                content: None,
                previous: None,
                show_diff: false,
                scroll_offset: 0,
                return_confirm: None,
                pending_exec_interactive: None,
                baseline_saved: false,
            })));
            state.dirty = true;
            effects.push(Effect::FetchPkgbuild {
                name,
                force_refresh: false,
            });
        }
        Action::CopyPackageName => {
            if !state.terminal_osc52 {
                state.status_notice = Some("Clipboard copy disabled in config.".to_owned());
                state.dirty = true;
                return;
            }
            if let Some((_, pkg)) = state.selected_package() {
                let text = pkg.key.name.to_string();
                let label = text.clone();
                state.status_notice = Some(format!("Copied package name: {label}"));
                state.dirty = true;
                effects.push(Effect::CopyToClipboard { label, text });
            }
        }
        Action::CopyInstallCommand => {
            if !state.terminal_osc52 {
                state.status_notice = Some("Clipboard copy disabled in config.".to_owned());
                state.dirty = true;
                return;
            }
            if let Some((_, pkg)) = state.selected_package() {
                let target = match pkg.key.backend {
                    BackendId::Aur => format!("aur/{}", pkg.key.name),
                    BackendId::Flatpak => pkg.key.name.to_string(),
                    _ if pkg.key.repo.is_empty() => pkg.key.name.to_string(),
                    _ => format!("{}/{}", pkg.key.repo, pkg.key.name),
                };
                let cmd = format!("rig install {target}");
                state.status_notice = Some(format!("Copied: {cmd}"));
                state.dirty = true;
                effects.push(Effect::CopyToClipboard {
                    label: cmd.clone(),
                    text: cmd,
                });
            }
        }
        Action::CycleRemoveFilter => {
            if state.active_tab != Tab::Remove {
                state.active_tab = Tab::Remove;
                state.active_chip = ChipFilter::All;
                state.remove_filter = RemoveFilter::All;
                state.recompute_chips();
                state.recompute_queue_size();
            }
            // Cycle strictly through visible state chips so `active_chip` and chip bar never desync.
            let visible_filters: Vec<RemoveFilter> = RemoveFilter::ALL
                .into_iter()
                .filter(|rf| {
                    let chip = match rf {
                        RemoveFilter::All => ChipFilter::All,
                        RemoveFilter::Explicit => ChipFilter::Explicit,
                        RemoveFilter::Orphans => ChipFilter::Orphans,
                        RemoveFilter::Foreign => ChipFilter::Foreign,
                    };
                    state.available_chips.contains(&chip)
                })
                .collect();
            let cur_pos = visible_filters
                .iter()
                .position(|&rf| rf == state.remove_filter)
                .unwrap_or(0);
            let next_filter = if visible_filters.is_empty() {
                RemoveFilter::All
            } else {
                visible_filters[(cur_pos + 1) % visible_filters.len()]
            };
            state.remove_filter = next_filter;
            state.active_chip = match state.remove_filter {
                RemoveFilter::All => ChipFilter::All,
                RemoveFilter::Explicit => ChipFilter::Explicit,
                RemoveFilter::Orphans => ChipFilter::Orphans,
                RemoveFilter::Foreign => ChipFilter::Foreign,
            };
            state.detail_scroll = 0;
            state.status_notice = Some(format!("Remove filter: {}", state.remove_filter.label()));
            refresh_filtered_view(state, effects);
            state.dirty = true;
        }
        Action::SystemUpgrade => {
            if state.planning {
                state.status_notice = Some("Already computing a transaction plan...".to_owned());
                state.dirty = true;
                return;
            }
            if state.catalog.packages.is_empty() {
                state.status_notice =
                    Some("No packages loaded yet — wait for sync or press r.".to_owned());
                state.dirty = true;
                return;
            }
            state.planning = true;
            state.status_notice = Some("Planning full system upgrade...".to_owned());
            state.dirty = true;
            effects.push(Effect::PlanTransaction(TxRequest {
                install: Vec::new(),
                remove: Vec::new(),
                upgrade: true,
            }));
        }
        Action::PrimaryAction => {
            if state.planning {
                state.status_notice = Some("Already computing a transaction plan...".to_owned());
                state.dirty = true;
                return;
            }
            if state.catalog.packages.is_empty() {
                state.status_notice =
                    Some("No packages loaded yet — wait for sync or press r.".to_owned());
                state.dirty = true;
                return;
            }
            let targets: Vec<PkgKey> = if !state.marked.is_empty() {
                state.marked.iter().cloned().collect()
            } else if let Some((_, pkg)) = state.selected_package() {
                vec![pkg.key.clone()]
            } else {
                Vec::new()
            };

            let mut keep_notice = false;
            let req = match state.active_tab {
                Tab::Install => {
                    if targets.is_empty() {
                        state.status_notice = Some("No package selected.".to_owned());
                        state.dirty = true;
                        return;
                    }
                    TxRequest {
                        install: targets,
                        remove: Vec::new(),
                        upgrade: false,
                    }
                }
                Tab::Remove => {
                    if targets.is_empty() {
                        state.status_notice = Some("No installed package selected.".to_owned());
                        state.dirty = true;
                        return;
                    }
                    TxRequest {
                        install: Vec::new(),
                        remove: targets,
                        upgrade: false,
                    }
                }
                Tab::Updates => {
                    if state.marked.is_empty() {
                        TxRequest {
                            install: Vec::new(),
                            remove: Vec::new(),
                            upgrade: true,
                        }
                    } else if state.marked.iter().any(|k| k.backend == BackendId::Arch) {
                        state.status_notice = Some(
                            "Arch prohibits partial upgrades — planning full system upgrade (-Syu)."
                                .to_owned(),
                        );
                        keep_notice = true;
                        TxRequest {
                            install: Vec::new(),
                            remove: Vec::new(),
                            upgrade: true,
                        }
                    } else {
                        // APT/DNF (and other backends allowing selective upgrades) update the marked set.
                        TxRequest {
                            install: targets,
                            remove: Vec::new(),
                            upgrade: false,
                        }
                    }
                }
            };

            state.planning = true;
            if !keep_notice {
                state.status_notice = Some("Computing dry-run transaction plan...".to_owned());
            }
            state.dirty = true;
            effects.push(Effect::PlanTransaction(req));
        }
        Action::BackOut => {
            if state.modal.is_some() {
                state.modal = None;
                state.dirty = true;
            } else if state.focus == FocusPane::Search {
                state.focus = FocusPane::List;
                state.dirty = true;
            } else if !state.search_input.value().is_empty() {
                state.search_input.reset();
                state.parsed_query = QueryAst::default();
                refresh_filtered_view(state, effects);
                state.dirty = true;
            } else if !state.marked.is_empty() {
                state.marked.clear();
                state.recompute_queue_size();
                state.dirty = true;
            }
        }
        Action::Quit => {
            state.should_quit = true;
            state.dirty = true;
            effects.push(Effect::Exit);
        }
    }
}

pub(super) fn move_selection(state: &mut AppState, delta: isize, effects: &mut Vec<Effect>) {
    let len = state.filtered.len();
    if len == 0 {
        return;
    }
    let current = state.selected_idx.unwrap_or(0) as isize;
    let next = (current + delta).clamp(0, (len - 1) as isize) as usize;
    if state.selected_idx != Some(next) {
        state.selected_idx = Some(next);
        state.detail_scroll = 0;
        state.dirty = true;
        maybe_request_detail(state, effects);
    }
}

pub(super) fn handle_search_input(state: &mut AppState, key: KeyEvent, effects: &mut Vec<Effect>) {
    if let Some(req) = map_text_input_request(&key)
        && let Some(changed) = state.search_input.handle(req)
    {
        if changed.value {
            state.parsed_query = parse_query(state.search_input.value());
            refresh_filtered_view(state, effects);
        }
        if changed.value || changed.cursor {
            state.dirty = true;
        }
    }
}

pub(super) fn map_text_input_request(key: &KeyEvent) -> Option<InputRequest> {
    match (key.code, key.modifiers) {
        (KeyCode::Char(c), KeyModifiers::NONE | KeyModifiers::SHIFT) => {
            Some(InputRequest::InsertChar(c))
        }
        (KeyCode::Backspace, KeyModifiers::NONE) => Some(InputRequest::DeletePrevChar),
        (KeyCode::Delete, KeyModifiers::NONE) => Some(InputRequest::DeleteNextChar),
        (KeyCode::Left, KeyModifiers::NONE) => Some(InputRequest::GoToPrevChar),
        (KeyCode::Right, KeyModifiers::NONE) => Some(InputRequest::GoToNextChar),
        (KeyCode::Home, KeyModifiers::NONE) | (KeyCode::Char('a'), KeyModifiers::CTRL) => {
            Some(InputRequest::GoToStart)
        }
        (KeyCode::End, KeyModifiers::NONE) | (KeyCode::Char('e'), KeyModifiers::CTRL) => {
            Some(InputRequest::GoToEnd)
        }
        (KeyCode::Char('w'), KeyModifiers::CTRL) | (KeyCode::Backspace, KeyModifiers::CTRL) => {
            Some(InputRequest::DeletePrevWord)
        }
        (KeyCode::Char('u'), KeyModifiers::CTRL) => Some(InputRequest::DeleteFromStart),
        _ => None,
    }
}
