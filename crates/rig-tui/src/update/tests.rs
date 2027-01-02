use rig_core::{BackendId, ColorMode, IconMode, Package, PkgKey, PkgScope, ThemeId};

use super::*;
use crate::theme::{ColorDepth, detect_icon_mode, resolve_theme};

fn test_state() -> AppState {
    let theme = resolve_theme(&ThemeId::TokyoNight, ColorDepth::Truecolor);
    let icons = detect_icon_mode(
        IconMode::Unicode,
        Some("xterm-256color"),
        Some("C.UTF-8"),
        None,
    );
    let mut state = AppState::new(
        "cachyos",
        "0 backends",
        theme,
        ColorDepth::Truecolor,
        icons,
        false,
    );
    let _ = ColorMode::Auto;
    state.dirty = false;
    state
}

#[test]
fn esc_backs_out_innermost_layer_and_never_quits() {
    let mut state = test_state();
    update(&mut state, Msg::Key(KeyEvent::ch('?')));
    assert_eq!(state.modal, Some(ModalState::Help));

    update(&mut state, Msg::Key(KeyEvent::ch('/')));
    update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Esc)));
    assert_eq!(state.modal, None);
    assert!(!state.should_quit);

    update(&mut state, Msg::Key(KeyEvent::ch('/')));
    assert_eq!(state.focus, FocusPane::Search);
    update(&mut state, Msg::Key(KeyEvent::ch('r')));
    update(&mut state, Msg::Key(KeyEvent::ch('g')));
    assert_eq!(state.search_input.value(), "rg");

    update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Esc)));
    assert_eq!(state.focus, FocusPane::List);
    assert_eq!(state.search_input.value(), "rg");

    update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Esc)));
    assert_eq!(state.search_input.value(), "");

    let effects = update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Esc)));
    assert!(effects.is_empty());
    assert!(!state.should_quit);
}

#[test]
fn tabs_cycle_and_q_quits_only_from_top_level() {
    let mut state = test_state();
    assert_eq!(state.active_tab, Tab::Install);
    update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Tab)));
    assert_eq!(state.active_tab, Tab::Remove);
    update(&mut state, Msg::Key(KeyEvent::ch('3')));
    assert_eq!(state.active_tab, Tab::Updates);

    update(&mut state, Msg::Key(KeyEvent::ch('/')));
    update(&mut state, Msg::Key(KeyEvent::ch('q')));
    assert!(!state.should_quit);
    assert_eq!(state.search_input.value(), "q");

    update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Esc)));
    let effects = update(&mut state, Msg::Key(KeyEvent::ch('q')));
    assert!(state.should_quit);
    assert_eq!(effects, vec![Effect::Exit]);
}

#[test]
fn rt26_typed_applied_changes_reconcile_catalog_directly() {
    let mut state = test_state();
    let key = PkgKey::new(BackendId::Arch, "extra", PkgScope::System, "pkg-alpha");
    let cat = Catalog {
        distro_id: "cachyos".into(),
        packages: vec![Package {
            key: key.clone(),
            version: "2.0.0-1".into(),
            installed_version: None,
            desc: "test entry".into(),
            installed_size: None,
            download_size: None,
            installed: false,
            explicit: false,
            orphan: false,
            foreign: false,
            has_update: false,
        }],
        repo_counts: Vec::new(),
    };
    update(&mut state, Msg::CatalogLoaded(Box::new(Arc::new(cat))));
    update(
        &mut state,
        Msg::ExecStarted {
            command_label: "test-tx".into(),
            interactive: false,
        },
    );
    update(
        &mut state,
        Msg::ExecFinished {
            exit_code: Some(0),
            interrupted: false,
            success: true,
            tail_lines: Vec::new(),
            applied: vec![AppliedChange {
                op: TxOp::Install,
                key,
                old_ver: None,
                new_ver: Some("2.0.0-1".into()),
            }],
        },
    );
    assert!(state.catalog.packages[0].installed);
    assert_eq!(
        state.catalog.packages[0].installed_version.as_deref(),
        Some("2.0.0-1")
    );
}

#[test]
fn rt08_exec_tick_never_fabricates_determinate_progress() {
    let mut state = test_state();
    update(
        &mut state,
        Msg::ExecStarted {
            command_label: "stalled-cmd".into(),
            interactive: false,
        },
    );
    update(
        &mut state,
        Msg::ExecTick {
            elapsed: Duration::from_secs(60),
        },
    );
    let Some(ModalState::Exec(exec)) = &state.modal else {
        panic!("expected Exec modal");
    };
    assert_eq!(exec.progress.elapsed, Duration::from_secs(60));
    assert_eq!(exec.progress.finished_pkgs, 0);
    assert!(matches!(
        &exec.progress.phases[0].status,
        PhaseStatus::Active(rig_core::ProgressSignal::Indeterminate { .. })
    ));
}

#[test]
fn protected_package_removal_requires_exact_confirm_word() {
    let mut state = test_state();
    let linux_key = PkgKey::new(BackendId::Arch, "core", PkgScope::System, "linux");
    let plan = TxPlan {
        to_remove: vec![linux_key.clone()],
        ..TxPlan::default()
    };
    update(
        &mut state,
        Msg::TxPlanReady {
            request: TxRequest {
                install: Vec::new(),
                remove: vec![linux_key.clone()],
                upgrade: false,
            },
            plan: plan.clone(),
            protected_targets: vec![linux_key],
        },
    );
    // Pressing Enter before typing CONFIRM must NOT emit ExecutePlan!
    let effects = update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Enter)));
    assert!(effects.is_empty());

    for ch in "CONFIR".chars() {
        let eff = update(&mut state, Msg::Key(KeyEvent::ch(ch)));
        assert!(eff.is_empty());
    }
    let eff = update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Enter)));
    assert!(eff.is_empty());

    update(&mut state, Msg::Key(KeyEvent::ch('M')));
    let eff = update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Enter)));
    assert_eq!(
        eff,
        vec![Effect::ExecutePlan {
            plan,
            interactive: false,
        }]
    );
    assert!(state.modal.is_none());
}

#[test]
fn updates_refreshed_updates_target_version_and_counts() {
    let mut state = test_state();
    let key = PkgKey::new(BackendId::Arch, "core", PkgScope::System, "curl");
    let alt_key = PkgKey::new(BackendId::Apt, "main", PkgScope::System, "curl");
    let cat = Catalog {
        distro_id: "cachyos".into(),
        packages: vec![
            Package {
                key: key.clone(),
                version: "8.10.0-1".into(),
                installed_version: Some("8.10.0-1".into()),
                desc: "URL transfer tool".into(),
                installed_size: Some(rig_core::ByteSize(1_048_576)),
                download_size: None,
                installed: true,
                explicit: true,
                orphan: false,
                foreign: false,
                has_update: false,
            },
            Package {
                key: alt_key.clone(),
                version: "8.10.0-1".into(),
                installed_version: Some("8.10.0-1".into()),
                desc: "URL transfer tool (apt)".into(),
                installed_size: Some(rig_core::ByteSize(1_048_576)),
                download_size: None,
                installed: true,
                explicit: true,
                orphan: false,
                foreign: false,
                has_update: false,
            },
        ],
        repo_counts: Vec::new(),
    };
    update(&mut state, Msg::CatalogLoaded(Box::new(Arc::new(cat))));
    let id_after_load = state.catalog_id;
    assert_eq!(state.counts.updates, 0);

    state.detail_cache.insert(key.clone(), PkgDetail::default());
    let mut updates = BTreeMap::new();
    updates.insert(key.clone(), "8.11.0-1".to_owned());
    update(&mut state, Msg::UpdatesRefreshed(updates.clone()));

    assert_eq!(state.counts.updates, 1);
    assert!(state.catalog.packages[0].has_update);
    assert!(!state.catalog.packages[1].has_update); // canonical PkgKey isolation
    assert_eq!(
        state.catalog.packages[0].installed_version.as_deref(),
        Some("8.10.0-1")
    );
    assert_eq!(state.catalog.packages[0].version.as_str(), "8.11.0-1");
    assert!(!state.detail_cache.contains_key(&key)); // invalidated
    assert!(state.catalog_id > id_after_load);

    // Repeating identical updates is a no-op (no catalog_id bump or Arc::make_mut clone).
    let id_before_noop = state.catalog_id;
    let ptr_before = Arc::as_ptr(&state.catalog);
    update(&mut state, Msg::UpdatesRefreshed(updates));
    assert_eq!(state.catalog_id, id_before_noop);
    assert_eq!(Arc::as_ptr(&state.catalog), ptr_before);

    // Removing key from authoritative map resets stale has_update back to false.
    update(&mut state, Msg::UpdatesRefreshed(BTreeMap::new()));
    assert_eq!(state.counts.updates, 0);
    assert!(!state.catalog.packages[0].has_update);
    assert_eq!(state.catalog.packages[0].version.as_str(), "8.10.0-1");
}

#[test]
fn rt23_stale_sync_generation_is_ignored() {
    let mut state = test_state();
    let make_cat = |pkg_name: &str| {
        Arc::new(Catalog {
            distro_id: "cachyos".into(),
            packages: vec![Package {
                key: PkgKey::new(BackendId::Arch, "core", PkgScope::System, pkg_name),
                version: "1.0.0-1".into(),
                installed_version: None,
                desc: String::new().into(),
                installed_size: None,
                download_size: None,
                installed: false,
                explicit: false,
                orphan: false,
                foreign: false,
                has_update: false,
            }],
            repo_counts: Vec::new(),
        })
    };

    update(&mut state, Msg::SyncStarted(1));
    update(&mut state, Msg::SyncStarted(2));
    update(
        &mut state,
        Msg::CatalogLoadedGen {
            generation: 2,
            catalog: Box::new(make_cat("gen2-pkg")),
        },
    );
    update(
        &mut state,
        Msg::CatalogLoadedGen {
            generation: 1,
            catalog: Box::new(make_cat("stale-gen1-pkg")),
        },
    );
    assert_eq!(state.catalog.packages[0].key.name, "gen2-pkg");
}

#[test]
fn password_modal_clears_secret_buffer_on_submit_and_esc() {
    let mut state = test_state();
    let plan = TxPlan::default();
    update(
        &mut state,
        Msg::RequestSudoPassword {
            plan: plan.clone(),
            interactive: false,
            error: None,
        },
    );
    for ch in "hunter2".chars() {
        update(&mut state, Msg::Key(KeyEvent::ch(ch)));
    }
    let debug_str = format!("{:?}", state.modal);
    assert!(!debug_str.contains("hunter2"));

    let effects = update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Enter)));
    assert_eq!(
        effects,
        vec![Effect::SubmitSudoPassword {
            plan: plan.clone(),
            interactive: false,
            password: Zeroizing::new("hunter2".to_owned()),
        }]
    );
    let eff_dbg = format!("{effects:?}");
    assert!(!eff_dbg.contains("hunter2"));
    assert!(state.modal.is_none());

    // Also test Esc reset + cursor editing.
    update(
        &mut state,
        Msg::RequestSudoPassword {
            plan,
            interactive: false,
            error: None,
        },
    );
    for ch in "abcd".chars() {
        update(&mut state, Msg::Key(KeyEvent::ch(ch)));
    }
    update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Left)));
    update(&mut state, Msg::Key(KeyEvent::ch('X')));
    update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Backspace)));
    update(&mut state, Msg::Key(KeyEvent::key(KeyCode::End)));
    if let Some(ModalState::Password(pw)) = &state.modal {
        assert_eq!(pw.input.expose_for_test(), "abcd");
    } else {
        panic!("expected password modal");
    }
    let esc_eff = update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Esc)));
    assert!(esc_eff.is_empty());
    assert!(state.modal.is_none());
}

#[test]
fn detail_overlay_wide_guard_and_medium_scrolling() {
    let mut state = test_state();
    state.viewport = (120, 40);
    let detail = PkgDetail {
        depends: (0..40).map(|i| format!("dep-{i}").into()).collect(),
        optional_deps: (0..20)
            .map(|i| format!("opt-{i}: optional feature {i}").into())
            .collect(),
        ..Default::default()
    };
    let key = PkgKey::new(BackendId::Arch, "core", PkgScope::System, "bigpkg");
    let cat = Catalog {
        distro_id: "arch".into(),
        packages: vec![Package {
            key: key.clone(),
            version: "1.0.0-1".into(),
            installed_version: Some("1.0.0-1".into()),
            desc: "A package with lots of metadata and dependencies".into(),
            installed_size: Some(rig_core::ByteSize(1024)),
            download_size: Some(rig_core::ByteSize(512)),
            installed: true,
            explicit: true,
            orphan: false,
            foreign: false,
            has_update: false,
        }],
        repo_counts: Vec::new(),
    };
    update(&mut state, Msg::CatalogLoaded(Box::new(Arc::new(cat))));
    update(
        &mut state,
        Msg::DetailLoaded {
            key,
            detail: Box::new(detail),
        },
    );

    // Wide viewport: NEVER enter invisible blocking DetailOverlay!
    update(&mut state, Msg::Key(KeyEvent::ch('d')));
    assert_eq!(state.modal, None);
    assert!(
        state
            .status_notice
            .as_deref()
            .is_some_and(|n| n.contains("wide"))
    );

    // Medium viewport: opens DetailOverlay and j/k/J/K/PgDn/PgUp/g/G scroll it cleanly.
    update(&mut state, Msg::Resize(96, 26));
    update(&mut state, Msg::Key(KeyEvent::ch('d')));
    assert_eq!(state.modal, Some(ModalState::DetailOverlay));

    update(&mut state, Msg::Key(KeyEvent::ch('j')));
    assert_eq!(state.detail_scroll, 1);
    update(&mut state, Msg::Key(KeyEvent::ch('J')));
    assert_eq!(state.detail_scroll, 3);
    update(&mut state, Msg::Key(KeyEvent::ch('k')));
    assert_eq!(state.detail_scroll, 2);
    update(&mut state, Msg::Key(KeyEvent::ch('K')));
    assert_eq!(state.detail_scroll, 0);

    update(&mut state, Msg::Key(KeyEvent::key(KeyCode::PageDown)));
    let max_s = detail_max_scroll(&state);
    assert!(max_s > 0);
    assert!(state.detail_scroll <= max_s);
    update(&mut state, Msg::Key(KeyEvent::ch('G')));
    assert_eq!(state.detail_scroll, max_s);
    update(&mut state, Msg::Key(KeyEvent::ch('g')));
    assert_eq!(state.detail_scroll, 0);

    // Resizing to Wide automatically closes open DetailOverlay.
    update(&mut state, Msg::Resize(130, 40));
    assert_eq!(state.modal, None);
}

#[test]
fn mouse_wheel_routes_by_modal_and_clicks_hit_targets() {
    let mut state = test_state();
    state.viewport = (120, 40);
    let mut packages = Vec::new();
    for i in 0..10 {
        packages.push(Package {
            key: PkgKey::new(
                BackendId::Arch,
                if i < 5 { "core" } else { "extra" },
                PkgScope::System,
                format!("pkg-{i:02}"),
            ),
            version: "1.0-1".into(),
            installed_version: (i < 3).then(|| "1.0-1".into()),
            desc: "desc".into(),
            installed_size: Some(rig_core::ByteSize(1024)),
            download_size: Some(rig_core::ByteSize(512)),
            installed: i < 3,
            explicit: i < 3,
            orphan: false,
            foreign: false,
            has_update: false,
        });
    }
    let mut cat = Catalog {
        distro_id: "arch".into(),
        packages,
        repo_counts: Vec::new(),
    };
    cat.recompute_repo_counts();
    update(&mut state, Msg::CatalogLoaded(Box::new(Arc::new(cat))));
    assert_eq!(state.selected_idx, Some(0));

    // Left-click tab Remove.
    let layout =
        crate::view::LayoutRects::compute(&state, ratatui_core::layout::Rect::new(0, 0, 120, 40));
    let rem_tab = layout.tabs.iter().find(|t| t.tab == Tab::Remove).unwrap();
    update(
        &mut state,
        Msg::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: rem_tab.rect.x,
            row: rem_tab.rect.y,
        }),
    );
    assert_eq!(state.active_tab, Tab::Remove);

    // Switch back to Install by clicking tab.
    let ins_tab = layout.tabs.iter().find(|t| t.tab == Tab::Install).unwrap();
    update(
        &mut state,
        Msg::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: ins_tab.rect.x,
            row: ins_tab.rect.y,
        }),
    );
    assert_eq!(state.active_tab, Tab::Install);

    // Left-click row 2.
    let layout =
        crate::view::LayoutRects::compute(&state, ratatui_core::layout::Rect::new(0, 0, 120, 40));
    update(
        &mut state,
        Msg::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: layout.list_rows_area.x + 2,
            row: layout.list_rows_area.y + 2,
        }),
    );
    assert_eq!(state.selected_idx, Some(2));

    // Left-click Installed chip.
    let inst_chip_idx = state
        .available_chips
        .iter()
        .position(|c| *c == ChipFilter::Installed)
        .unwrap();
    let chip_hit = layout
        .chips
        .iter()
        .find(|c| c.index == inst_chip_idx)
        .unwrap();
    update(
        &mut state,
        Msg::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: chip_hit.rect.x,
            row: chip_hit.rect.y,
        }),
    );
    assert_eq!(state.active_chip, ChipFilter::Installed);
    assert_eq!(state.filtered.len(), 3);

    // Wheel events must NOT leak when Help/Confirm/Password is open.
    state.selected_idx = Some(0);
    update(&mut state, Msg::Key(KeyEvent::ch('?')));
    update(
        &mut state,
        Msg::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: layout.list_rows_area.x + 1,
            row: layout.list_rows_area.y + 1,
        }),
    );
    assert_eq!(state.selected_idx, Some(0));
    update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Esc)));

    // Exec modal routes wheel events to TermScroll.
    update(
        &mut state,
        Msg::ExecStarted {
            command_label: "test".into(),
            interactive: false,
        },
    );
    let mut snap = TermSnapshot::empty(80, 20);
    snap.scrollback_len = 25;
    update(&mut state, Msg::TermSnapshotReady(Arc::new(snap)));
    let eff = update(
        &mut state,
        Msg::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 10,
            row: 10,
        }),
    );
    assert_eq!(eff, vec![Effect::TermScroll(3)]);
    let eff = update(
        &mut state,
        Msg::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 10,
            row: 10,
        }),
    );
    assert_eq!(eff, vec![Effect::TermScroll(0)]);
}

#[test]
fn cycle_remove_filter_never_desyncs_with_hidden_chips() {
    let mut state = test_state();
    let cat = Catalog {
        distro_id: "debian".into(),
        packages: vec![Package {
            key: PkgKey::new(BackendId::Apt, "main", PkgScope::System, "curl"),
            version: "8.0".into(),
            installed_version: Some("8.0".into()),
            desc: "curl".into(),
            installed_size: Some(rig_core::ByteSize(1024)),
            download_size: None,
            installed: true,
            explicit: true,
            orphan: false,
            foreign: false,
            has_update: false,
        }],
        repo_counts: Vec::new(),
    };
    update(&mut state, Msg::CatalogLoaded(Box::new(Arc::new(cat))));
    // Only All and Explicit are visible (0 orphans, 0 foreign).
    update(&mut state, Msg::Key(KeyEvent::ch('f')));
    assert_eq!(state.remove_filter, RemoveFilter::Explicit);
    assert_eq!(state.active_chip, ChipFilter::Explicit);
    assert!(state.available_chips.contains(&state.active_chip));

    update(&mut state, Msg::Key(KeyEvent::ch('f')));
    assert_eq!(state.remove_filter, RemoveFilter::All);
    assert_eq!(state.active_chip, ChipFilter::All);
}

#[test]
fn exec_modal_keys_double_confirm_full_log_and_retry() {
    let mut state = test_state();
    let plan = TxPlan {
        to_install: vec![PkgKey::new(
            BackendId::Arch,
            "extra",
            PkgScope::System,
            "ripgrep",
        )],
        ..TxPlan::default()
    };
    state.last_exec_plan = Some(plan.clone());
    update(
        &mut state,
        Msg::ExecStarted {
            command_label: "pacman -S ripgrep".into(),
            interactive: false,
        },
    );
    let mut snap = TermSnapshot::empty(80, 20);
    snap.scrollback_len = 42;
    update(&mut state, Msg::TermSnapshotReady(Arc::new(snap)));

    // First `c` prompts inline confirmation instead of cancelling immediately.
    let eff = update(&mut state, Msg::Key(KeyEvent::ch('c')));
    assert!(eff.is_empty());
    assert!(matches!(&state.modal, Some(ModalState::Exec(e)) if e.confirm_cancel));

    // Any non-confirm key keeps running.
    let eff = update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Esc)));
    assert!(eff.is_empty());
    assert!(matches!(&state.modal, Some(ModalState::Exec(e)) if !e.confirm_cancel && e.running));

    // `c` then `y` confirms cancel.
    assert!(update(&mut state, Msg::Key(KeyEvent::ch('c'))).is_empty());
    let eff = update(&mut state, Msg::Key(KeyEvent::ch('y')));
    assert_eq!(eff, vec![Effect::CancelExec]);

    // Finish with failure; verify `l` jumps to scrollback top and toggles back to summary.
    update(
        &mut state,
        Msg::ExecFinished {
            exit_code: Some(1),
            interrupted: false,
            success: false,
            tail_lines: vec!["error: failed to commit".into()],
            applied: Vec::new(),
        },
    );
    let eff = update(&mut state, Msg::Key(KeyEvent::ch('l')));
    assert_eq!(eff, vec![Effect::TermScroll(42)]);
    assert!(matches!(
        &state.modal,
        Some(ModalState::Exec(e)) if e.full_log_view && e.term_expanded && e.scroll_offset == 42
    ));
    let eff = update(&mut state, Msg::Key(KeyEvent::ch('l')));
    assert_eq!(eff, vec![Effect::TermScroll(0)]);
    assert!(matches!(
        &state.modal,
        Some(ModalState::Exec(e)) if !e.full_log_view && !e.term_expanded
    ));

    // `r` retries interactively when origin_plan is present.
    let eff = update(&mut state, Msg::Key(KeyEvent::ch('r')));
    assert_eq!(
        eff,
        vec![Effect::ExecutePlan {
            plan,
            interactive: true,
        }]
    );

    // Without origin_plan, `r` is a no-op.
    state.last_exec_plan = None;
    update(
        &mut state,
        Msg::ExecStarted {
            command_label: "raw".into(),
            interactive: false,
        },
    );
    update(
        &mut state,
        Msg::ExecFinished {
            exit_code: Some(1),
            interrupted: false,
            success: false,
            tail_lines: Vec::new(),
            applied: Vec::new(),
        },
    );
    assert!(update(&mut state, Msg::Key(KeyEvent::ch('r'))).is_empty());
    // Default completion (scroll_offset == 0) auto-collapses to the Summary screen.
    assert!(matches!(
        &state.modal,
        Some(ModalState::Exec(e)) if !e.term_expanded && !e.full_log_view
    ));

    // When scrolled up reading history, ExecFinished keeps the output pane open.
    update(
        &mut state,
        Msg::ExecStarted {
            command_label: "raw-scrolled".into(),
            interactive: false,
        },
    );
    if let Some(ModalState::Exec(e)) = &mut state.modal {
        e.scroll_offset = 10;
        e.term_expanded = true;
    }
    update(
        &mut state,
        Msg::ExecFinished {
            exit_code: Some(0),
            interrupted: false,
            success: true,
            tail_lines: Vec::new(),
            applied: Vec::new(),
        },
    );
    assert!(matches!(
        &state.modal,
        Some(ModalState::Exec(e)) if e.term_expanded && e.scroll_offset == 10
    ));
}

#[test]
fn updates_tab_selective_for_apt_and_full_for_arch_preserving_warning() {
    let mut state = test_state();
    let apt_pkg = PkgKey::new(BackendId::Apt, "main", PkgScope::System, "curl");
    let arch_pkg = PkgKey::new(BackendId::Arch, "core", PkgScope::System, "bash");
    let cat = Catalog {
        distro_id: "multi".into(),
        packages: vec![
            Package {
                key: apt_pkg.clone(),
                version: "8.1".into(),
                installed_version: Some("8.0".into()),
                desc: "curl".into(),
                installed_size: None,
                download_size: None,
                installed: true,
                explicit: true,
                orphan: false,
                foreign: false,
                has_update: true,
            },
            Package {
                key: arch_pkg.clone(),
                version: "5.3".into(),
                installed_version: Some("5.2".into()),
                desc: "bash".into(),
                installed_size: None,
                download_size: None,
                installed: true,
                explicit: true,
                orphan: false,
                foreign: false,
                has_update: true,
            },
        ],
        repo_counts: Vec::new(),
    };
    update(&mut state, Msg::CatalogLoaded(Box::new(Arc::new(cat))));
    update(&mut state, Msg::SwitchTab(Tab::Updates));

    // Marking only APT package allows selective update.
    state.marked.insert(apt_pkg.clone());
    let eff = update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Enter)));
    assert_eq!(
        eff,
        vec![Effect::PlanTransaction(TxRequest {
            install: vec![apt_pkg],
            remove: Vec::new(),
            upgrade: false,
        })]
    );

    // Finish first dry-run before initiating second plan (concurrent plans are guarded).
    state.planning = false;
    // Adding an Arch package forces full upgrade AND preserves warning notice.
    state.marked.insert(arch_pkg);
    let eff = update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Enter)));
    assert_eq!(
        eff,
        vec![Effect::PlanTransaction(TxRequest {
            install: Vec::new(),
            remove: Vec::new(),
            upgrade: true,
        })]
    );
    assert!(
        state
            .status_notice
            .as_deref()
            .is_some_and(|n| n.contains("Arch prohibits partial upgrades"))
    );
}

#[test]
fn search_results_drop_stale_generation_and_apply_config_wires_fields() {
    let mut state = test_state();
    let mut cfg = rig_core::Config::default();
    cfg.general.show_terminal_pane = false;
    cfg.general.default_exec_mode = ExecMode::Interactive;
    cfg.general.remove_flags = vec!["--nosave".to_owned()];
    cfg.search.smart_case = false;
    cfg.keys.insert("quit".to_owned(), "Ctrl+q".to_owned());
    let warnings = state.apply_config(&cfg);
    assert!(warnings.is_empty());
    assert!(!state.show_terminal_pane);
    assert_eq!(state.default_exec_mode, ExecMode::Interactive);
    assert_eq!(state.remove_flags, vec!["--nosave"]);
    assert!(!state.search_config.smart_case);

    // ExecStarted honors show_terminal_pane: false for non-interactive exec.
    update(
        &mut state,
        Msg::ExecStarted {
            command_label: "test".into(),
            interactive: false,
        },
    );
    assert!(matches!(&state.modal, Some(ModalState::Exec(e)) if !e.term_expanded));
    state.modal = None;

    // TxPlanReady honors default_exec_mode: Interactive.
    let plan = TxPlan {
        to_install: vec![PkgKey::new(
            BackendId::Arch,
            "extra",
            PkgScope::System,
            "fd",
        )],
        ..TxPlan::default()
    };
    update(
        &mut state,
        Msg::TxPlanReady {
            request: TxRequest::default(),
            plan: plan.clone(),
            protected_targets: Vec::new(),
        },
    );
    let eff = update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Enter)));
    assert_eq!(
        eff,
        vec![Effect::ExecutePlan {
            plan,
            interactive: true,
        }]
    );

    // Overridden quit key works; old `q` does not.
    assert!(update(&mut state, Msg::Key(KeyEvent::ch('q'))).is_empty());
    assert!(!state.should_quit);
    let eff = update(&mut state, Msg::Key(KeyEvent::ctrl('q')));
    assert!(state.should_quit);
    assert_eq!(eff, vec![Effect::Exit]);

    // Stale search generation is ignored.
    state.search_generation = 5;
    state.filtered = vec![0];
    update(
        &mut state,
        Msg::SearchResults {
            generation: 4,
            indices: vec![],
            highlights: BTreeMap::new(),
            running: false,
        },
    );
    assert_eq!(state.filtered, vec![0]);
}

#[test]
fn interactive_exec_pgup_pgdn_scrolls_locally_and_ctrl_c_closes_modals() {
    let mut state = test_state();
    let plan = TxPlan {
        to_install: vec![PkgKey::new(
            BackendId::Apt,
            "main",
            PkgScope::System,
            "curl",
        )],
        ..TxPlan::default()
    };

    // Ctrl+c cancels Confirm modal.
    state.modal = Some(ModalState::Confirm(Box::new(ConfirmModalState {
        request: TxRequest::default(),
        plan: plan.clone(),
        protected_targets: Vec::new(),
        confirm_input: tui_input::Input::default(),
        scroll_offset: 0,
        default_interactive: false,
    })));
    update(&mut state, Msg::Key(KeyEvent::ctrl('c')));
    assert!(state.modal.is_none());

    // Ctrl+c resets secret, clears last_exec_plan, and closes Password modal.
    state.last_exec_plan = Some(plan.clone());
    update(
        &mut state,
        Msg::RequestSudoPassword {
            plan: plan.clone(),
            interactive: false,
            error: None,
        },
    );
    update(&mut state, Msg::Key(KeyEvent::ch('s')));
    update(&mut state, Msg::Key(KeyEvent::ctrl('c')));
    assert!(state.modal.is_none());
    assert!(state.last_exec_plan.is_none());

    // ExecStarted takes last_exec_plan so a subsequent unrelated Exec does not inherit it.
    state.last_exec_plan = Some(plan);
    update(
        &mut state,
        Msg::ExecStarted {
            command_label: "apt-get install curl".into(),
            interactive: true,
        },
    );
    assert!(state.last_exec_plan.is_none());
    let mut snap = TermSnapshot::empty(80, 20);
    snap.scrollback_len = 20;
    update(&mut state, Msg::TermSnapshotReady(Arc::new(snap)));
    assert_eq!(
        update(&mut state, Msg::Key(KeyEvent::key(KeyCode::PageUp))),
        vec![Effect::TermScroll(5)]
    );
    assert_eq!(
        update(&mut state, Msg::Key(KeyEvent::key(KeyCode::PageDown))),
        vec![Effect::TermScroll(0)]
    );

    // Finished Exec closes on Ctrl+c.
    update(
        &mut state,
        Msg::ExecFinished {
            exit_code: Some(0),
            interrupted: false,
            success: true,
            tail_lines: Vec::new(),
            applied: Vec::new(),
        },
    );
    update(&mut state, Msg::Key(KeyEvent::ctrl('c')));
    assert!(state.modal.is_none());
}

#[test]
fn remove_reconciliation_clears_update_foreign_and_refreshes_filtered_and_guards_planning() {
    let mut state = test_state();
    let key = PkgKey::new(BackendId::Arch, "extra", PkgScope::System, "pkg-rm");
    let cat = Catalog {
        distro_id: "arch".into(),
        packages: vec![Package {
            key: key.clone(),
            version: "2.0".into(),
            installed_version: Some("1.0".into()),
            desc: "removable".into(),
            installed_size: None,
            download_size: None,
            installed: true,
            explicit: true,
            orphan: false,
            foreign: true,
            has_update: true,
        }],
        repo_counts: Vec::new(),
    };
    update(&mut state, Msg::CatalogLoaded(Box::new(Arc::new(cat))));
    update(&mut state, Msg::SwitchTab(Tab::Updates));
    assert_eq!(state.filtered.len(), 1);

    // Guard concurrent PlanTransaction while planning == true.
    let eff1 = update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Enter)));
    assert_eq!(eff1.len(), 1);
    assert!(state.planning);
    let eff2 = update(&mut state, Msg::Key(KeyEvent::ch('u')));
    assert!(eff2.is_empty());
    let eff3 = update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Enter)));
    assert!(eff3.is_empty());

    // ExecFinished removing pkg clears has_update & foreign and refreshes filtered view.
    update(
        &mut state,
        Msg::ExecFinished {
            exit_code: Some(0),
            interrupted: false,
            success: true,
            tail_lines: Vec::new(),
            applied: vec![AppliedChange {
                op: TxOp::Remove,
                key,
                old_ver: Some("1.0".into()),
                new_ver: None,
            }],
        },
    );
    assert!(!state.catalog.packages[0].installed);
    assert!(!state.catalog.packages[0].has_update);
    assert!(!state.catalog.packages[0].foreign);
    assert!(state.filtered.is_empty());
}

#[test]
fn exec_progress_emits_term_resize_when_header_height_changes() {
    let mut state = test_state();
    state.viewport = (120, 40);
    update(
        &mut state,
        Msg::ExecStarted {
            command_label: "apt-get install curl".into(),
            interactive: false,
        },
    );
    let mut prog = rig_core::ProgressState::new(Some(2));
    prog.phases[1].status = PhaseStatus::Active(rig_core::ProgressSignal::Determinate {
        done: 1,
        total: 2,
        bytes_done: Some(500),
        bytes_total: Some(1000),
        speed_bps: Some(500),
        eta_secs: Some(1),
    });
    prog.push_speed_sample(500, Duration::from_secs(1));
    let eff = update(&mut state, Msg::ExecProgress(prog));
    assert!(matches!(eff.as_slice(), [Effect::TermResize { .. }]));
}

proptest::proptest! {
    #[test]
    fn prop_password_buffer_matches_reference_and_redacts_debug(
        ops in proptest::collection::vec(0u8..8, 0..64),
        chars in proptest::collection::vec(proptest::char::any(), 0..64),
    ) {
        let mut buf = PasswordBuffer::new();
        let mut model: Vec<char> = Vec::new();
        let mut cur = 0usize;
        for (op, ch) in ops.into_iter().zip(chars) {
            if ch == '\0' {
                continue;
            }
            match op {
                0..=3 => {
                    buf.insert_char(ch);
                    model.insert(cur, ch);
                    cur += 1;
                }
                4 => {
                    buf.delete_prev_char();
                    if cur > 0 {
                        cur -= 1;
                        model.remove(cur);
                    }
                }
                5 => {
                    buf.move_left();
                    cur = cur.saturating_sub(1);
                }
                6 => {
                    buf.move_right();
                    if cur < model.len() {
                        cur += 1;
                    }
                }
                _ => {
                    buf.delete_next_char();
                    if cur < model.len() {
                        model.remove(cur);
                    }
                }
            }
            let expected: String = model.iter().collect();
            proptest::prop_assert_eq!(buf.expose_for_test(), expected.as_str());
            proptest::prop_assert_eq!(buf.cursor(), cur);
            proptest::prop_assert_eq!(format!("{buf:?}"), "[REDACTED]");
        }
        let taken = buf.take();
        let expected: String = model.iter().collect();
        proptest::prop_assert_eq!(taken.as_str(), expected.as_str());
        proptest::prop_assert!(buf.is_empty());
        proptest::prop_assert_eq!(buf.cursor(), 0);
    }

    #[test]
    fn prop_detail_scroll_never_underflows_or_exceeds_max(
        deltas in proptest::collection::vec(-20isize..=20isize, 0..40),
    ) {
        let mut state = test_state();
        state.viewport = (96, 26);
        let detail = PkgDetail {
            depends: (0..30).map(|i| format!("dep-{i}").into()).collect(),
            ..Default::default()
        };
        let key = PkgKey::new(BackendId::Arch, "core", PkgScope::System, "pkg");
        let cat = Catalog {
            distro_id: "arch".into(),
            packages: vec![Package {
                key: key.clone(),
                version: "1.0".into(),
                installed_version: Some("1.0".into()),
                desc: "desc".into(),
                installed_size: None,
                download_size: None,
                installed: true,
                explicit: true,
                orphan: false,
                foreign: false,
                has_update: false,
            }],
            repo_counts: Vec::new(),
        };
        update(&mut state, Msg::CatalogLoaded(Box::new(Arc::new(cat))));
        update(&mut state, Msg::DetailLoaded { key, detail: Box::new(detail) });
        let max_s = detail_max_scroll(&state);
        for d in deltas {
            scroll_detail_by(&mut state, d);
            proptest::prop_assert!(state.detail_scroll <= max_s);
        }
    }
}

#[test]
fn paste_into_confirm_strips_newlines_and_never_auto_submits() {
    let mut state = test_state();
    let key = PkgKey::new(BackendId::Arch, "core", PkgScope::System, "systemd");
    state.modal = Some(ModalState::Confirm(Box::new(ConfirmModalState {
        request: TxRequest {
            install: Vec::new(),
            remove: vec![key.clone()],
            upgrade: false,
        },
        plan: TxPlan {
            to_remove: vec![key.clone()],
            ..Default::default()
        },
        protected_targets: vec![key],
        confirm_input: tui_input::Input::default(),
        scroll_offset: 0,
        default_interactive: false,
    })));
    let eff = update(&mut state, Msg::Paste("CONFIRM\r\n".to_owned()));
    assert!(eff.is_empty(), "paste must not auto-confirm removal");
    if let Some(ModalState::Confirm(c)) = &state.modal {
        assert_eq!(c.confirm_input.value(), "CONFIRM");
    } else {
        panic!("confirm modal should remain open");
    }
}

#[test]
fn encode_key_for_pty_handles_alt_nav_and_function_keys() {
    assert_eq!(
        encode_key_for_pty(&KeyEvent::new(KeyCode::Char('b'), KeyModifiers::ALT)),
        Some(b"\x1bb".to_vec())
    );
    assert_eq!(
        encode_key_for_pty(&KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT)),
        Some(b"\x1b[Z".to_vec())
    );
    assert_eq!(
        encode_key_for_pty(&KeyEvent::key(KeyCode::PageUp)),
        Some(b"\x1b[5~".to_vec())
    );
    assert_eq!(
        encode_key_for_pty(&KeyEvent::key(KeyCode::Insert)),
        Some(b"\x1b[2~".to_vec())
    );
    assert_eq!(
        encode_key_for_pty(&KeyEvent::key(KeyCode::F(1))),
        Some(b"\x1bOP".to_vec())
    );
    assert_eq!(
        encode_key_for_pty(&KeyEvent::key(KeyCode::F(12))),
        Some(b"\x1b[24~".to_vec())
    );
}

#[test]
fn missing_source_modal_install_no_ignore_and_helper_toggle() {
    let mut state = test_state();
    state.source_status = SourceStatus {
        populated: true,
        is_arch: true,
        has_paru: false,
        has_yay: false,
        aur_mode: AurHelperMode::Auto,
        active_aur_helper: None,
        has_flatpak: false,
        has_snap: false,
        ignore_missing_aur_helper: false,
        ignore_missing_flatpak: false,
    };
    assert_eq!(
        state.source_status.aur_badge(),
        Some(("aur:missing".into(), true))
    );
    assert_eq!(
        state.source_status.flatpak_badge(),
        Some(("flatpak:missing".into(), true))
    );

    // Open prompt for both missing sources; toggle paru -> yay; press y -> InstallMissingSource(Yay).
    update(
        &mut state,
        Msg::OpenMissingSourcePrompt {
            kind: MissingSourceKind::AurHelper,
            aur_in_repo: true,
            remaining: vec![MissingSourceKind::Flatpak],
        },
    );
    update(&mut state, Msg::Key(KeyEvent::ch('l')));
    let eff = update(&mut state, Msg::Key(KeyEvent::ch('y')));
    assert!(matches!(
        eff.as_slice(),
        [Effect::InstallMissingSource {
            kind: MissingSourceKind::AurHelper,
            aur_mode: AurHelperMode::Yay,
        }]
    ));

    // Re-open with Flatpak remaining; ignore saves flag and advances.
    update(
        &mut state,
        Msg::OpenMissingSourcePrompt {
            kind: MissingSourceKind::AurHelper,
            aur_in_repo: false,
            remaining: vec![MissingSourceKind::Flatpak],
        },
    );
    let eff_ignore = update(&mut state, Msg::Key(KeyEvent::ch('i')));
    assert!(state.source_status.ignore_missing_aur_helper);
    assert!(matches!(
        eff_ignore.as_slice(),
        [Effect::IgnoreMissingSource(MissingSourceKind::AurHelper)]
    ));
    assert!(matches!(
        state.modal,
        Some(ModalState::MissingSource(MissingSourceModalState {
            kind: MissingSourceKind::Flatpak,
            ..
        }))
    ));
    // "n" dismisses without ignoring.
    let eff_no = update(&mut state, Msg::Key(KeyEvent::ch('n')));
    assert!(eff_no.is_empty());
    assert!(!state.source_status.ignore_missing_flatpak);
    assert!(state.modal.is_none());
}

#[test]
fn aur_helper_picker_selects_and_persists_or_rejects_off_arch() {
    let mut non_arch = test_state();
    non_arch.source_status = SourceStatus {
        populated: true,
        is_arch: false,
        ..Default::default()
    };
    update(&mut non_arch, Msg::Key(KeyEvent::ch('A')));
    assert!(non_arch.modal.is_none());
    assert!(
        non_arch
            .status_notice
            .as_deref()
            .is_some_and(|s| s.contains("Arch-based"))
    );

    let mut arch = test_state();
    arch.source_status = SourceStatus {
        populated: true,
        is_arch: true,
        has_paru: true,
        has_yay: true,
        aur_mode: AurHelperMode::Auto,
        active_aur_helper: Some("paru".into()),
        has_flatpak: true,
        has_snap: false,
        ignore_missing_aur_helper: false,
        ignore_missing_flatpak: false,
    };
    update(&mut arch, Msg::Key(KeyEvent::ch('A')));
    assert!(matches!(arch.modal, Some(ModalState::AurHelperPicker(_))));
    // Auto (0) -> Paru (1) -> Yay (2)
    update(&mut arch, Msg::Key(KeyEvent::ch('j')));
    update(&mut arch, Msg::Key(KeyEvent::ch('j')));
    let eff = update(&mut arch, Msg::Key(KeyEvent::key(KeyCode::Enter)));
    assert!(matches!(
        eff.as_slice(),
        [Effect::SetAurHelper(AurHelperMode::Yay)]
    ));
    assert_eq!(arch.source_status.aur_mode, AurHelperMode::Yay);
    assert!(arch.modal.is_none());
}

#[test]
fn pkgbuild_review_disabled_by_default_and_skips_confirm_gate() {
    let mut state = test_state();
    assert!(!state.pkgbuild_review);
    state.has_aur_helper = true;
    let aur_key = PkgKey::new(BackendId::Aur, "aur", PkgScope::System, "demo-git");
    let plan = TxPlan {
        explicit_targets: vec![aur_key.clone()],
        to_install: vec![aur_key.clone()],
        ..TxPlan::default()
    };
    let req = TxRequest {
        install: vec![aur_key],
        remove: Vec::new(),
        upgrade: false,
    };
    state.modal = Some(ModalState::Confirm(Box::new(ConfirmModalState {
        request: req,
        plan: plan.clone(),
        protected_targets: Vec::new(),
        confirm_input: tui_input::Input::default(),
        scroll_offset: 0,
        default_interactive: false,
    })));

    // `v` does not open the PKGBUILD modal when disabled in config.
    let eff_v = update(&mut state, Msg::Key(KeyEvent::ch('v')));
    assert!(eff_v.is_empty());
    assert!(matches!(state.modal, Some(ModalState::Confirm(_))));
    assert!(
        state
            .status_notice
            .as_deref()
            .is_some_and(|s| s.contains("pkgbuild_review = true"))
    );

    // `Enter` proceeds directly to ExecutePlan without requiring PKGBUILD review.
    let eff_enter = update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Enter)));
    assert!(matches!(
        eff_enter.as_slice(),
        [Effect::ExecutePlan { plan: p, interactive: false }] if p == &plan
    ));
    assert!(state.modal.is_none());
}

#[test]
fn pkgbuild_review_opt_in_gates_confirm_until_all_aur_targets_approved() {
    let mut state = test_state();
    state.pkgbuild_review = true;
    state.has_aur_helper = true;
    let a = PkgKey::new(BackendId::Aur, "aur", PkgScope::System, "alpha-git");
    let b = PkgKey::new(BackendId::Aur, "aur", PkgScope::System, "beta-git");
    let plan = TxPlan {
        explicit_targets: vec![a.clone(), b.clone()],
        to_install: vec![a.clone(), b.clone()],
        ..TxPlan::default()
    };
    let req = TxRequest {
        install: vec![a, b],
        remove: Vec::new(),
        upgrade: false,
    };
    state.modal = Some(ModalState::Confirm(Box::new(ConfirmModalState {
        request: req,
        plan: plan.clone(),
        protected_targets: Vec::new(),
        confirm_input: tui_input::Input::default(),
        scroll_offset: 0,
        default_interactive: false,
    })));

    let eff = update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Enter)));
    assert!(matches!(
        eff.as_slice(),
        [Effect::FetchPkgbuild { name, force_refresh: false }] if name == "alpha-git"
    ));
    assert!(matches!(
        &state.modal,
        Some(ModalState::Pkgbuild(pb)) if pb.pending_exec_interactive == Some(false)
    ));

    update(
        &mut state,
        Msg::PkgbuildLoaded {
            name: "alpha-git".to_owned(),
            content: "pkgname=alpha-git\npkgver=1\n".to_owned(),
            previous: None,
        },
    );
    let eff_next = update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Enter)));
    assert!(matches!(
        eff_next.as_slice(),
        [
            Effect::SavePkgbuildBaseline { name: n1, .. },
            Effect::FetchPkgbuild { name: n2, force_refresh: false }
        ] if n1 == "alpha-git" && n2 == "beta-git"
    ));

    update(
        &mut state,
        Msg::PkgbuildLoaded {
            name: "beta-git".to_owned(),
            content: "pkgname=beta-git\npkgver=1\n".to_owned(),
            previous: None,
        },
    );
    let eff_go = update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Enter)));
    assert!(matches!(
        eff_go.as_slice(),
        [
            Effect::SavePkgbuildBaseline { name, .. },
            Effect::ExecutePlan { plan: p, interactive: false }
        ] if name == "beta-git" && p == &plan
    ));
    assert!(state.modal.is_none());
}

#[test]
fn pkgbuild_modal_opens_from_confirm_toggles_diff_saves_baseline_and_restores_confirm() {
    let mut state = test_state();
    state.pkgbuild_review = true;
    state.has_aur_helper = true;
    let aur_key = PkgKey::new(BackendId::Aur, "aur", PkgScope::System, "demo-git");
    let plan = TxPlan {
        explicit_targets: vec![aur_key.clone()],
        to_install: vec![aur_key.clone()],
        ..TxPlan::default()
    };
    let req = TxRequest {
        install: vec![aur_key],
        remove: Vec::new(),
        upgrade: false,
    };
    state.modal = Some(ModalState::Confirm(Box::new(ConfirmModalState {
        request: req.clone(),
        plan: plan.clone(),
        protected_targets: Vec::new(),
        confirm_input: tui_input::Input::default(),
        scroll_offset: 0,
        default_interactive: false,
    })));

    let eff = update(&mut state, Msg::Key(KeyEvent::ch('v')));
    assert!(matches!(
        eff.as_slice(),
        [Effect::FetchPkgbuild { name, force_refresh: false }] if name == "demo-git"
    ));
    assert!(matches!(
        &state.modal,
        Some(ModalState::Pkgbuild(pb)) if pb.loading && pb.return_confirm.is_some()
    ));

    update(
        &mut state,
        Msg::PkgbuildLoaded {
            name: "demo-git".to_owned(),
            content: "pkgname=demo-git\npkgver=2.0\n".to_owned(),
            previous: Some("pkgname=demo-git\npkgver=1.0\n".to_owned()),
        },
    );
    update(&mut state, Msg::Key(KeyEvent::ch('d')));
    assert!(matches!(
        &state.modal,
        Some(ModalState::Pkgbuild(pb)) if pb.show_diff
    ));

    let eff_save = update(&mut state, Msg::Key(KeyEvent::ch('a')));
    assert!(matches!(
        eff_save.as_slice(),
        [Effect::SavePkgbuildBaseline { name, content }]
            if name == "demo-git" && content.contains("pkgver=2.0")
    ));
    assert!(matches!(
        &state.modal,
        Some(ModalState::Pkgbuild(pb)) if pb.baseline_saved
    ));

    // Closing PKGBUILD returns cleanly to the preserved Confirm modal.
    update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Esc)));
    assert!(matches!(
        &state.modal,
        Some(ModalState::Confirm(c)) if c.plan == plan && c.request == req
    ));
}

#[test]
fn snap_chip_shows_only_when_installed_and_dedups_repo_chip() {
    let mut state = test_state();
    state.repo_counts = vec![rig_core::RepoSummary {
        backend: BackendId::Snap,
        repo: "snap".into(),
        count: 2,
    }];
    state.has_snap = true;
    state.recompute_chips();
    assert!(state.available_chips.contains(&ChipFilter::Snap));
    assert!(
        !state
            .available_chips
            .contains(&ChipFilter::Repo("snap".into()))
    );
    state.source_status = SourceStatus {
        populated: true,
        has_snap: true,
        ..Default::default()
    };
    assert_eq!(
        state.source_status.snap_badge(),
        Some(("snap".into(), false))
    );
}

#[test]
fn switch_tab_clears_marked_queue_and_cycle_chip_resets_selected_idx() {
    use ratatui_core::backend::TestBackend;
    use ratatui_core::terminal::Terminal;

    let mut state = test_state();
    let k1 = PkgKey::new(BackendId::Arch, "extra", PkgScope::System, "7zip");
    let k2 = PkgKey::new(BackendId::Arch, "extra", PkgScope::System, "bash");
    let k3 = PkgKey::new(BackendId::Arch, "core", PkgScope::System, "curl");
    let cat = Catalog {
        distro_id: "cachyos".into(),
        packages: vec![
            Package {
                key: k1.clone(),
                version: "24.09-2".into(),
                installed_version: Some("24.09-1".into()),
                desc: "File archiver".into(),
                installed_size: Some(rig_core::ByteSize(10_485_760)),
                download_size: None,
                installed: true,
                explicit: true,
                orphan: false,
                foreign: false,
                has_update: true,
            },
            Package {
                key: k2,
                version: "5.3-1".into(),
                installed_version: Some("5.2-1".into()),
                desc: "Shell".into(),
                installed_size: Some(rig_core::ByteSize(2_097_152)),
                download_size: None,
                installed: true,
                explicit: true,
                orphan: false,
                foreign: false,
                has_update: true,
            },
            Package {
                key: k3,
                version: "8.11-1".into(),
                installed_version: Some("8.10-1".into()),
                desc: "URL tool".into(),
                installed_size: Some(rig_core::ByteSize(1_048_576)),
                download_size: None,
                installed: true,
                explicit: true,
                orphan: false,
                foreign: false,
                has_update: true,
            },
        ],
        repo_counts: Vec::new(),
    };
    update(&mut state, Msg::CatalogLoaded(Box::new(Arc::new(cat))));

    // Mark 7zip on Remove tab and verify queue size is tracked.
    update(&mut state, Msg::SwitchTab(Tab::Remove));
    update(&mut state, Msg::Key(KeyEvent::ch(' ')));
    assert!(state.marked.contains(&k1));
    assert!(state.queue_size_cache.is_some());

    // Move selection away from index 0, then cycle chip -> must reset to Some(0).
    state.selected_idx = Some(2);
    update(&mut state, Msg::Key(KeyEvent::ch('l')));
    assert_eq!(state.selected_idx, Some(0));

    // Switch to Updates tab: marked queue must NOT leak as "Selected to Upgrade".
    update(&mut state, Msg::SwitchTab(Tab::Updates));
    assert!(state.marked.is_empty());
    assert!(state.queue_size_cache.is_none());
    assert_eq!(state.selected_idx, Some(0));

    let mut term = Terminal::new(TestBackend::new(120, 36)).unwrap();
    term.draw(|f| crate::view::view(&state, f)).unwrap();
    let rendered = term.backend().to_string();
    assert!(
        !rendered.contains("Selected to Upgrade"),
        "got:\n{rendered}"
    );
    assert!(!rendered.contains("Selected to Remove"), "got:\n{rendered}");

    // Mark on Updates, switch to Install -> also cleared.
    update(&mut state, Msg::Key(KeyEvent::ch(' ')));
    assert_eq!(state.marked.len(), 1);
    update(&mut state, Msg::SwitchTab(Tab::Install));
    assert!(state.marked.is_empty());
    assert!(state.queue_size_cache.is_none());
}

#[test]
fn snap_chip_auto_queries_featured_and_refreshes_on_r() {
    let mut state = test_state();
    state.has_snap = true;
    state.recompute_chips();

    let effects = update(&mut state, Msg::Key(KeyEvent::ch('l')));
    assert_eq!(state.active_chip, ChipFilter::Snap);
    assert!(effects.contains(&Effect::LoadSnapCatalog {
        force_refresh: false
    }));
    assert!(matches!(
        state.snap_catalog_state,
        SnapCatalogState::Loading { .. }
    ));

    update(&mut state, Msg::SnapCatalogLoaded { count: 12 });
    assert_eq!(
        state.snap_catalog_state,
        SnapCatalogState::Ready { count: 12 }
    );

    let refresh_effects = update(&mut state, Msg::Key(KeyEvent::ch('r')));
    assert!(refresh_effects.contains(&Effect::LoadSnapCatalog {
        force_refresh: true
    }));
}

#[test]
fn settings_modal_opens_steps_both_ways_and_emits_save_effects() {
    let mut state = test_state();
    state.source_status.is_arch = false;

    // `,` opens Settings modal and hides Arch-only AUR settings.
    update(&mut state, Msg::Key(KeyEvent::ch(',')));
    assert!(matches!(
        state.modal,
        Some(ModalState::Settings(SettingsModalState { selected: 0 }))
    ));
    let non_arch_items = SettingId::visible_for(false);
    assert!(!non_arch_items.contains(&SettingId::AurHelper));
    assert!(!non_arch_items.contains(&SettingId::PkgbuildReview));

    // Stepping Theme backward from index 0 wraps cleanly without overflow.
    state.theme_index = 0;
    let eff = update(&mut state, Msg::Key(KeyEvent::ch('h')));
    assert!(matches!(eff.as_slice(), [Effect::SaveTheme(_)]));
    assert_eq!(state.theme_index, crate::theme::BUILTIN_THEMES.len() - 1);

    // Move down to Color -> step forward -> emits SaveSetting(Color(..)).
    update(&mut state, Msg::Key(KeyEvent::ch('j')));
    let eff = update(&mut state, Msg::Key(KeyEvent::ch('l')));
    assert!(matches!(
        eff.as_slice(),
        [Effect::SaveSetting(SettingChange::Color(_))]
    ));

    // Move down to Icons -> step forward -> emits SaveSetting(Icons(..)).
    update(&mut state, Msg::Key(KeyEvent::ch('j')));
    let eff = update(&mut state, Msg::Key(KeyEvent::ch('l')));
    assert!(matches!(
        eff.as_slice(),
        [Effect::SaveSetting(SettingChange::Icons(_))]
    ));

    // Move down to ReducedMotion -> toggle with Space.
    update(&mut state, Msg::Key(KeyEvent::ch('j')));
    let prev = state.reduced_motion;
    let eff = update(&mut state, Msg::Key(KeyEvent::ch(' ')));
    assert_eq!(state.reduced_motion, !prev);
    assert_eq!(
        eff,
        vec![Effect::SaveSetting(SettingChange::ReducedMotion(!prev))]
    );

    // Arch hosts expose AurHelper and PkgbuildReview; closing with `,` works.
    let arch_items = SettingId::visible_for(true);
    assert!(arch_items.contains(&SettingId::AurHelper));
    assert!(arch_items.contains(&SettingId::PkgbuildReview));
    assert!(arch_items.contains(&SettingId::AurFetchPolicy));
    assert!(arch_items.contains(&SettingId::AurEagerPreload));
    assert!(arch_items.contains(&SettingId::CacheTtlHours));
    assert!(!arch_items.contains(&SettingId::FlatpakFetchPolicy));
    assert!(!arch_items.contains(&SettingId::SnapFetchPolicy));

    // Full populated status exposes Flatpak, Snap, and missing-source un-ignore toggles.
    let full = SourceStatus {
        populated: true,
        is_arch: true,
        has_paru: false,
        has_yay: false,
        aur_mode: AurHelperMode::Auto,
        active_aur_helper: None,
        has_flatpak: true,
        has_snap: true,
        ignore_missing_aur_helper: true,
        ignore_missing_flatpak: true,
    };
    let full_items = SettingId::visible_for_status(&full);
    assert!(full_items.contains(&SettingId::FlatpakFetchPolicy));
    assert!(full_items.contains(&SettingId::FlatpakDefaultScope));
    assert!(full_items.contains(&SettingId::SnapFetchPolicy));
    assert!(full_items.contains(&SettingId::IgnoreMissingAurHelper));
    assert!(full_items.contains(&SettingId::IgnoreMissingFlatpak));

    // Toggle Color -> Always -> Never updates color_depth live and emits SettingChange::Color.
    state.color_mode = rig_core::ColorMode::Auto;
    state.detected_color_depth = crate::theme::ColorDepth::Truecolor;
    state.modal = Some(ModalState::Settings(SettingsModalState { selected: 1 }));
    let eff = update(&mut state, Msg::Key(KeyEvent::ch('l')));
    assert_eq!(
        eff,
        vec![Effect::SaveSetting(SettingChange::Color(
            rig_core::ColorMode::Always
        ))]
    );
    let eff = update(&mut state, Msg::Key(KeyEvent::ch('l')));
    assert_eq!(
        eff,
        vec![Effect::SaveSetting(SettingChange::Color(
            rig_core::ColorMode::Never
        ))]
    );
    assert_eq!(state.color_depth, crate::theme::ColorDepth::Monochrome);

    // Move to SudoLoop and toggle it.
    let sudo_loop_idx = non_arch_items
        .iter()
        .position(|&i| i == SettingId::SudoLoop)
        .expect("sudo loop visible");
    state.modal = Some(ModalState::Settings(SettingsModalState {
        selected: sudo_loop_idx,
    }));
    let eff = update(&mut state, Msg::Key(KeyEvent::ch(' ')));
    assert_eq!(
        eff,
        vec![Effect::SaveSetting(SettingChange::SudoLoop(true))]
    );

    // Move to UpdateSchedule and cycle Off -> Weekly.
    let sched_idx = non_arch_items
        .iter()
        .position(|&i| i == SettingId::UpdateSchedule)
        .expect("update schedule visible");
    state.modal = Some(ModalState::Settings(SettingsModalState {
        selected: sched_idx,
    }));
    let eff = update(&mut state, Msg::Key(KeyEvent::ch('l')));
    assert_eq!(
        eff,
        vec![Effect::SaveSetting(SettingChange::UpdateSchedule(
            rig_core::UpdateSchedule::Weekly
        ))]
    );

    update(&mut state, Msg::Key(KeyEvent::ch(',')));
    assert!(state.modal.is_none());
}

#[test]
fn add_repo_modal_pastes_safely_previews_and_dispatches_effect() {
    let mut state = test_state();
    state.repo_caps = rig_core::HostRepoCaps {
        primary: Some(BackendId::Dnf),
        is_dnf5: true,
        has_flatpak: true,
    };

    update(&mut state, Msg::Key(KeyEvent::ch('a')));
    assert!(matches!(state.modal, Some(ModalState::AddRepo(_))));

    // Pasting with trailing newline must NOT auto-submit.
    let eff = update(&mut state, Msg::Paste("copr:atim/starship\n".to_owned()));
    assert!(eff.is_empty());
    assert!(matches!(
        &state.modal,
        Some(ModalState::AddRepo(r)) if r.input.value() == "copr:atim/starship" && r.preview.is_ok()
    ));

    // Pressing Enter dispatches AddCustomRepo and closes modal.
    let eff = update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Enter)));
    assert!(state.modal.is_none());
    assert!(matches!(
        eff.as_slice(),
        [Effect::AddCustomRepo(cmd)] if cmd.program == "dnf5" && cmd.args == vec!["copr", "enable", "-y", "atim/starship"]
    ));

    // Invalid input does not submit on Enter.
    update(&mut state, Msg::Key(KeyEvent::ch('a')));
    update(
        &mut state,
        Msg::Paste("http://bad.example/foo.repo".to_owned()),
    );
    let eff = update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Enter)));
    assert!(eff.is_empty());
    assert!(matches!(state.modal, Some(ModalState::AddRepo(_))));
    update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Esc)));
    assert!(state.modal.is_none());
}

#[test]
fn status_modal_opens_loads_refreshes_and_closes() {
    let mut state = test_state();
    let eff = update(&mut state, Msg::Key(KeyEvent::ch('S')));
    assert_eq!(eff, vec![Effect::LoadSystemStatus]);
    assert!(matches!(
        &state.modal,
        Some(ModalState::Status(s)) if s.loading && s.snapshot.is_none()
    ));

    let snap = SystemStatusSnapshot {
        distro: "cachyos".to_owned(),
        kernel: Some("7.4.0".to_owned()),
        backend_label: "pacman".to_owned(),
        network_summary: "online".to_owned(),
        native_total: 100,
        official: 95,
        foreign: 5,
        is_arch: true,
        explicit: 20,
        deps: 80,
        orphans: 1,
        updates_checked: true,
        updates_native: Some(2),
        locks_summary: "all unlocked (pacman)".to_owned(),
        ..SystemStatusSnapshot::default()
    };
    update(&mut state, Msg::StatusLoaded(Box::new(snap.clone())));
    assert!(matches!(
        &state.modal,
        Some(ModalState::Status(s)) if !s.loading && s.snapshot.as_deref() == Some(&snap)
    ));

    let eff = update(&mut state, Msg::Key(KeyEvent::ch('r')));
    assert_eq!(eff, vec![Effect::LoadSystemStatus]);
    assert!(matches!(
        &state.modal,
        Some(ModalState::Status(s)) if s.loading && s.snapshot.is_some()
    ));

    update(&mut state, Msg::Key(KeyEvent::ch('S')));
    assert!(state.modal.is_none());
}

#[test]
fn clean_modal_opens_from_status_toggles_and_dispatches_selected_categories() {
    let mut state = test_state();
    update(&mut state, Msg::Key(KeyEvent::ch('S')));
    let eff = update(&mut state, Msg::Key(KeyEvent::ch('c')));
    assert_eq!(eff, vec![Effect::LoadCleanReport]);
    assert!(matches!(
        &state.modal,
        Some(ModalState::Clean(c)) if c.loading && c.report.is_none()
    ));

    let rep = crate::state::CleanReportSnapshot {
        keep: 3,
        items: vec![
            crate::state::CleanItemSummary {
                id: crate::state::CleanCategoryId::NativeCache,
                label: "Pacman cache".to_owned(),
                available: false,
                reclaimable_bytes: Some(0),
                exact_reclaimable: true,
                item_count: Some(0),
                needs_root: true,
                note: None,
            },
            crate::state::CleanItemSummary {
                id: crate::state::CleanCategoryId::UninstalledCache,
                label: "Uninstalled pacman cache".to_owned(),
                available: true,
                reclaimable_bytes: Some(4_162_846),
                exact_reclaimable: true,
                item_count: Some(6),
                needs_root: true,
                note: None,
            },
            crate::state::CleanItemSummary {
                id: crate::state::CleanCategoryId::RigCache,
                label: "rig cache".to_owned(),
                available: true,
                reclaimable_bytes: Some(2_048),
                exact_reclaimable: true,
                item_count: Some(2),
                needs_root: false,
                note: None,
            },
        ],
        snap_note: None,
    };
    update(&mut state, Msg::CleanReportLoaded(Box::new(rep)));
    // Unavailable row 0 cannot be toggled.
    update(&mut state, Msg::Key(KeyEvent::ch(' ')));
    assert!(matches!(
        &state.modal,
        Some(ModalState::Clean(c)) if c.checked.is_empty()
    ));
    // Toggle all checks only available categories.
    update(&mut state, Msg::Key(KeyEvent::ch('a')));
    let eff = update(
        &mut state,
        Msg::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
    );
    assert_eq!(
        eff,
        vec![Effect::RunCleanup(vec![
            crate::state::CleanCategoryId::UninstalledCache,
            crate::state::CleanCategoryId::RigCache,
        ])]
    );
    assert!(state.modal.is_none());
}

#[test]
fn clean_modal_navigation_refresh_empty_enter_error_and_close_paths() {
    let mut state = test_state();
    update(&mut state, Msg::Key(KeyEvent::ch('S')));
    update(&mut state, Msg::Key(KeyEvent::ch('c')));
    update(
        &mut state,
        Msg::CleanReportFailed("disk read error".to_owned()),
    );
    assert!(matches!(
        &state.modal,
        Some(ModalState::Clean(c)) if !c.loading && c.error.as_deref() == Some("disk read error")
    ));
    let eff = update(&mut state, Msg::Key(KeyEvent::ch('r')));
    assert_eq!(eff, vec![Effect::LoadCleanReport]);

    let rep = crate::state::CleanReportSnapshot {
        keep: 3,
        items: vec![
            crate::state::CleanItemSummary {
                id: crate::state::CleanCategoryId::AurCache,
                label: "AUR cache".to_owned(),
                available: true,
                reclaimable_bytes: Some(1024),
                exact_reclaimable: true,
                item_count: Some(1),
                needs_root: false,
                note: None,
            },
            crate::state::CleanItemSummary {
                id: crate::state::CleanCategoryId::RigCache,
                label: "rig cache".to_owned(),
                available: true,
                reclaimable_bytes: Some(2048),
                exact_reclaimable: true,
                item_count: Some(2),
                needs_root: false,
                note: None,
            },
        ],
        snap_note: None,
    };
    update(&mut state, Msg::CleanReportLoaded(Box::new(rep)));

    // Enter with nothing checked does nothing and keeps modal open.
    let eff = update(
        &mut state,
        Msg::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
    );
    assert!(eff.is_empty());
    assert!(matches!(&state.modal, Some(ModalState::Clean(_))));

    // j / k navigation wraps cleanly and Space toggles on/off.
    update(&mut state, Msg::Key(KeyEvent::ch('k')));
    assert!(matches!(&state.modal, Some(ModalState::Clean(c)) if c.selected == 1));
    update(&mut state, Msg::Key(KeyEvent::ch(' ')));
    assert!(matches!(
        &state.modal,
        Some(ModalState::Clean(c)) if c.checked.contains(&crate::state::CleanCategoryId::RigCache)
    ));
    update(&mut state, Msg::Key(KeyEvent::ch(' ')));
    assert!(matches!(&state.modal, Some(ModalState::Clean(c)) if c.checked.is_empty()));
    update(&mut state, Msg::Key(KeyEvent::ch('j')));
    assert!(matches!(&state.modal, Some(ModalState::Clean(c)) if c.selected == 0));

    // `a` toggles all on then toggles all off.
    update(&mut state, Msg::Key(KeyEvent::ch('a')));
    assert!(matches!(&state.modal, Some(ModalState::Clean(c)) if c.checked.len() == 2));
    update(&mut state, Msg::Key(KeyEvent::ch('a')));
    assert!(matches!(&state.modal, Some(ModalState::Clean(c)) if c.checked.is_empty()));

    // Ctrl+C closes modal cleanly.
    update(
        &mut state,
        Msg::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CTRL)),
    );
    assert!(state.modal.is_none());

    // Status error & q/Ctrl+C close.
    update(&mut state, Msg::Key(KeyEvent::ch('S')));
    update(&mut state, Msg::StatusFailed("boom".to_owned()));
    assert!(matches!(
        &state.modal,
        Some(ModalState::Status(s)) if !s.loading && s.error.as_deref() == Some("boom")
    ));
    update(&mut state, Msg::Key(KeyEvent::ch('q')));
    assert!(state.modal.is_none());
}

#[test]
fn list_actions_navigation_copy_guards_theme_and_refresh_work_cleanly() {
    let mut state = test_state();
    // Seed 15 packages so GoTop / GoBottom / HalfPageUp / HalfPageDown exercise movement.
    let mut pkgs = Vec::new();
    for i in 0..15 {
        pkgs.push(Package {
            key: PkgKey::new(
                BackendId::Arch,
                "extra",
                PkgScope::System,
                format!("pkg-{i:02}"),
            ),
            version: "1.0.0".into(),
            installed_version: None,
            desc: format!("desc {i}").into(),
            installed_size: None,
            download_size: None,
            installed: false,
            explicit: false,
            orphan: false,
            foreign: false,
            has_update: false,
        });
    }
    let cat = Arc::new(Catalog {
        distro_id: "cachyos".into(),
        packages: pkgs,
        repo_counts: Vec::new(),
    });
    update(&mut state, Msg::CatalogLoaded(Box::new(cat)));

    update(&mut state, Msg::Key(KeyEvent::ch('G')));
    assert_eq!(state.selected_idx, Some(14));
    update(&mut state, Msg::Key(KeyEvent::ch('g')));
    update(&mut state, Msg::Key(KeyEvent::ch('g')));
    assert_eq!(state.selected_idx, Some(0));

    update(
        &mut state,
        Msg::Key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE)),
    );
    assert_eq!(state.selected_idx, Some(10));
    update(
        &mut state,
        Msg::Key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE)),
    );
    assert_eq!(state.selected_idx, Some(0));

    // Toggle reduced motion twice.
    let before_rm = state.reduced_motion;
    update(&mut state, Msg::Key(KeyEvent::ch('m')));
    assert_ne!(state.reduced_motion, before_rm);
    update(&mut state, Msg::Key(KeyEvent::ch('m')));
    assert_eq!(state.reduced_motion, before_rm);

    // Theme cycle emits SaveTheme.
    let eff = update(&mut state, Msg::Key(KeyEvent::ch('t')));
    assert!(matches!(eff.as_slice(), [Effect::SaveTheme(_)]));

    // Copy name & install command when enabled vs disabled.
    state.terminal_osc52 = true;
    let eff = update(&mut state, Msg::Key(KeyEvent::ch('y')));
    assert!(matches!(eff.as_slice(), [Effect::CopyToClipboard { .. }]));
    let eff = update(&mut state, Msg::Key(KeyEvent::ch('Y')));
    assert!(matches!(eff.as_slice(), [Effect::CopyToClipboard { .. }]));
    state.terminal_osc52 = false;
    assert!(update(&mut state, Msg::Key(KeyEvent::ch('y'))).is_empty());
    assert!(update(&mut state, Msg::Key(KeyEvent::ch('Y'))).is_empty());

    // ViewPkgbuild guards when disabled or on non-AUR package.
    state.pkgbuild_review = false;
    assert!(update(&mut state, Msg::Key(KeyEvent::ch('V'))).is_empty());
    state.pkgbuild_review = true;
    assert!(update(&mut state, Msg::Key(KeyEvent::ch('V'))).is_empty());

    // Detail toggle on wide screen shows notice rather than opening overlay.
    state.viewport = (140, 40);
    update(&mut state, Msg::Key(KeyEvent::ch('d')));
    assert!(state.modal.is_none());

    // RefreshCatalog emits RefreshCatalog on Install/All.
    let eff = update(&mut state, Msg::Key(KeyEvent::ch('r')));
    assert_eq!(eff, vec![Effect::RefreshCatalog]);

    // ClearMarks clears queued selection.
    update(&mut state, Msg::Key(KeyEvent::ch(' ')));
    assert_eq!(state.marked.len(), 1);
    update(&mut state, Msg::Key(KeyEvent::ch('c')));
    assert!(state.marked.is_empty());
}

#[test]
fn settings_modal_cycles_every_visible_setting_row_and_reload_and_close() {
    let mut state = test_state();
    state.source_status = SourceStatus {
        populated: true,
        is_arch: true,
        has_paru: true,
        has_yay: false,
        aur_mode: AurHelperMode::Auto,
        active_aur_helper: Some("paru".into()),
        has_flatpak: true,
        has_snap: true,
        ignore_missing_aur_helper: false,
        ignore_missing_flatpak: false,
    };
    let items = SettingId::visible_for_status(&state.source_status);
    assert!(items.len() >= 18);

    // Step forward and backward on every single visible setting row.
    for (idx, item) in items.iter().enumerate() {
        state.modal = Some(ModalState::Settings(SettingsModalState { selected: idx }));
        let fwd = update(&mut state, Msg::Key(KeyEvent::ch('l')));
        assert!(!fwd.is_empty(), "expected save effect for {item:?}");
        let bwd = update(&mut state, Msg::Key(KeyEvent::ch('h')));
        assert!(!bwd.is_empty(), "expected save effect for {item:?}");
    }

    // `R` emits ReloadConfig, `Ctrl+C` closes cleanly.
    let eff = update(&mut state, Msg::Key(KeyEvent::ch('R')));
    assert_eq!(eff, vec![Effect::ReloadConfig]);
    update(
        &mut state,
        Msg::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CTRL)),
    );
    assert!(state.modal.is_none());

    // AddRepo modal: invalid input Enter keeps modal open, Ctrl+C closes.
    state.repo_caps = rig_core::HostRepoCaps {
        primary: Some(BackendId::Apt),
        is_dnf5: false,
        has_flatpak: true,
    };
    update(&mut state, Msg::Key(KeyEvent::ch('a')));
    let eff = update(
        &mut state,
        Msg::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
    );
    assert!(eff.is_empty());
    assert!(matches!(&state.modal, Some(ModalState::AddRepo(_))));
    update(
        &mut state,
        Msg::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CTRL)),
    );
    assert!(state.modal.is_none());

    // MissingSource advances through remaining queue on `n` and closes on last item.
    update(
        &mut state,
        Msg::OpenMissingSourcePrompt {
            kind: rig_core::MissingSourceKind::AurHelper,
            aur_in_repo: true,
            remaining: vec![rig_core::MissingSourceKind::Flatpak],
        },
    );
    update(&mut state, Msg::Key(KeyEvent::ch('n')));
    assert!(matches!(
        &state.modal,
        Some(ModalState::MissingSource(m)) if m.kind == rig_core::MissingSourceKind::Flatpak
    ));
    update(&mut state, Msg::Key(KeyEvent::ch('i')));
    assert!(state.source_status.ignore_missing_flatpak);
    assert!(state.modal.is_none());
}

#[test]
fn pkgbuild_password_exec_confirm_and_aur_picker_modals_cover_all_variations() {
    let mut state = test_state();
    state.terminal_osc52 = false;

    // 1. AurHelperPicker: wrap down/up, Enter selects, Esc/q/Ctrl+C close.
    state.modal = Some(ModalState::AurHelperPicker(AurHelperPickerState {
        selected: 0,
    }));
    update(&mut state, Msg::Key(KeyEvent::ch('k')));
    assert!(matches!(
        &state.modal,
        Some(ModalState::AurHelperPicker(p)) if p.selected == AurHelperMode::ALL.len() - 1
    ));
    update(&mut state, Msg::Key(KeyEvent::ch('j')));
    assert!(matches!(
        &state.modal,
        Some(ModalState::AurHelperPicker(p)) if p.selected == 0
    ));
    let eff = update(
        &mut state,
        Msg::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
    );
    assert!(matches!(eff.as_slice(), [Effect::SetAurHelper(_)]));
    assert!(state.modal.is_none());

    state.modal = Some(ModalState::AurHelperPicker(AurHelperPickerState {
        selected: 0,
    }));
    update(&mut state, Msg::Key(KeyEvent::ch('q')));
    assert!(state.modal.is_none());

    // 2. ConfirmModal: scroll keys, conflict block, `v` disabled notice, `i` interactive.
    let mut long_plan = TxPlan::default();
    for i in 0..40 {
        long_plan.to_install.push(PkgKey::new(
            BackendId::Aur,
            "aur",
            PkgScope::System,
            format!("aur-pkg-{i:02}"),
        ));
    }
    state.viewport = (80, 24);
    state.pkgbuild_review = false;
    state.modal = Some(ModalState::Confirm(Box::new(ConfirmModalState {
        request: TxRequest::default(),
        plan: long_plan.clone(),
        protected_targets: Vec::new(),
        confirm_input: tui_input::Input::default(),
        scroll_offset: 0,
        default_interactive: false,
    })));
    update(&mut state, Msg::Key(KeyEvent::ch('j')));
    update(
        &mut state,
        Msg::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
    );
    update(
        &mut state,
        Msg::Key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE)),
    );
    assert!(matches!(
        &state.modal,
        Some(ModalState::Confirm(c)) if c.scroll_offset > 0
    ));
    update(&mut state, Msg::Key(KeyEvent::ch('g')));
    assert!(matches!(
        &state.modal,
        Some(ModalState::Confirm(c)) if c.scroll_offset == 0
    ));
    update(&mut state, Msg::Key(KeyEvent::ch('G')));
    assert!(matches!(
        &state.modal,
        Some(ModalState::Confirm(c)) if c.scroll_offset > 0
    ));
    // `v` when pkgbuild_review=false shows notice and stays open.
    let eff = update(&mut state, Msg::Key(KeyEvent::ch('v')));
    assert!(eff.is_empty());
    assert!(
        state
            .status_notice
            .as_deref()
            .is_some_and(|s| s.contains("disabled"))
    );
    // `i` executes interactively when pkgbuild_review=false.
    let eff = update(&mut state, Msg::Key(KeyEvent::ch('i')));
    assert!(matches!(
        eff.as_slice(),
        [Effect::ExecutePlan {
            interactive: true,
            ..
        }]
    ));

    // Conflict blocks Enter.
    let mut conflict_plan = TxPlan::default();
    conflict_plan.conflicts.push("foo conflicts bar".to_owned());
    state.modal = Some(ModalState::Confirm(Box::new(ConfirmModalState {
        request: TxRequest::default(),
        plan: conflict_plan,
        protected_targets: Vec::new(),
        confirm_input: tui_input::Input::default(),
        scroll_offset: 0,
        default_interactive: false,
    })));
    let eff = update(
        &mut state,
        Msg::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
    );
    assert!(eff.is_empty());
    assert!(
        state
            .status_notice
            .as_deref()
            .is_some_and(|s| s.contains("conflict"))
    );

    // 3. PkgbuildModal: multi-target tab/[/], scroll, diff, baseline, refresh, copy disabled/enabled, error Enter.
    let multi_content = (0..60)
        .map(|i| format!("line-{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    state.modal = Some(ModalState::Pkgbuild(Box::new(PkgbuildModalState {
        pkg_name: "pkg-a".to_owned(),
        aur_targets: vec!["pkg-a".to_owned(), "pkg-b".to_owned()],
        target_idx: 0,
        loading: false,
        error: Some("network error".to_owned()),
        content: Some(multi_content.clone()),
        previous: Some("old\n".to_owned()),
        show_diff: false,
        scroll_offset: 0,
        return_confirm: Some(Box::new(ConfirmModalState {
            request: TxRequest::default(),
            plan: TxPlan::default(),
            protected_targets: Vec::new(),
            confirm_input: tui_input::Input::default(),
            scroll_offset: 0,
            default_interactive: false,
        })),
        pending_exec_interactive: Some(false),
        baseline_saved: false,
    })));
    // Enter while error is set blocks and prints notice.
    let eff = update(
        &mut state,
        Msg::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
    );
    assert!(eff.is_empty());
    assert!(
        state
            .status_notice
            .as_deref()
            .is_some_and(|s| s.contains("Fetch the PKGBUILD"))
    );
    // Copy while OSC52 disabled.
    assert!(update(&mut state, Msg::Key(KeyEvent::ch('y'))).is_empty());
    // Copy while OSC52 enabled.
    state.terminal_osc52 = true;
    let eff = update(&mut state, Msg::Key(KeyEvent::ch('y')));
    assert!(matches!(eff.as_slice(), [Effect::CopyToClipboard { .. }]));
    // Scroll / diff / baseline / refresh.
    update(&mut state, Msg::Key(KeyEvent::ch('j')));
    update(
        &mut state,
        Msg::Key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CTRL)),
    );
    update(
        &mut state,
        Msg::Key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CTRL)),
    );
    update(&mut state, Msg::Key(KeyEvent::ch('G')));
    update(&mut state, Msg::Key(KeyEvent::ch('g')));
    update(&mut state, Msg::Key(KeyEvent::ch('d')));
    assert!(matches!(&state.modal, Some(ModalState::Pkgbuild(pb)) if pb.show_diff));
    let eff = update(&mut state, Msg::Key(KeyEvent::ch('a')));
    assert!(matches!(
        eff.as_slice(),
        [Effect::SavePkgbuildBaseline { .. }]
    ));
    let eff = update(&mut state, Msg::Key(KeyEvent::ch('r')));
    assert!(matches!(
        eff.as_slice(),
        [Effect::FetchPkgbuild {
            force_refresh: true,
            ..
        }]
    ));

    // Multi-target browse mode (pending_exec_interactive = None).
    state.modal = Some(ModalState::Pkgbuild(Box::new(PkgbuildModalState {
        pkg_name: "pkg-a".to_owned(),
        aur_targets: vec!["pkg-a".to_owned(), "pkg-b".to_owned()],
        target_idx: 0,
        loading: false,
        error: None,
        content: Some(multi_content),
        previous: None,
        show_diff: false,
        scroll_offset: 0,
        return_confirm: None,
        pending_exec_interactive: None,
        baseline_saved: false,
    })));
    let eff = update(&mut state, Msg::Key(KeyEvent::ch(']')));
    assert!(matches!(
        eff.as_slice(),
        [Effect::FetchPkgbuild { name, force_refresh: false }] if name == "pkg-b"
    ));
    let eff = update(&mut state, Msg::Key(KeyEvent::ch('[')));
    assert!(matches!(
        eff.as_slice(),
        [Effect::FetchPkgbuild { name, force_refresh: false }] if name == "pkg-a"
    ));
    update(&mut state, Msg::Key(KeyEvent::ch('q')));
    assert!(state.modal.is_none());

    // 4. PasswordModal: full editing key coverage + Ctrl+C clears secret.
    state.modal = Some(ModalState::Password(Box::new(PasswordModalState {
        prompt_title: "sudo:".to_owned(),
        input: crate::state::PasswordBuffer::new(),
        error_banner: None,
        pending_plan: TxPlan::default(),
        pending_interactive: false,
    })));
    for ch in ['a', 'b', 'c', ' ', 'd', 'e'] {
        update(&mut state, Msg::Key(KeyEvent::ch(ch)));
    }
    update(
        &mut state,
        Msg::Key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE)),
    );
    update(
        &mut state,
        Msg::Key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE)),
    );
    update(
        &mut state,
        Msg::Key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE)),
    );
    update(
        &mut state,
        Msg::Key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE)),
    );
    update(
        &mut state,
        Msg::Key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE)),
    );
    update(
        &mut state,
        Msg::Key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE)),
    );
    update(
        &mut state,
        Msg::Key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CTRL)),
    );
    update(
        &mut state,
        Msg::Key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CTRL)),
    );
    update(
        &mut state,
        Msg::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CTRL)),
    );
    assert!(state.modal.is_none());

    // 5. ExecModal: interactive Ctrl+] exits interactive, typing sends TermWrite, PgUp/PgDn scroll.
    let mut exec = ExecModalState::new("pacman -S foo".to_owned(), true);
    let mut snap = rig_core::TermSnapshot::empty(80, 24);
    snap.scrollback_len = 20;
    exec.term_snapshot = Some(Arc::new(snap));
    state.modal = Some(ModalState::Exec(Box::new(exec)));
    let eff = update(&mut state, Msg::Key(KeyEvent::ch('x')));
    assert!(matches!(eff.as_slice(), [Effect::TermWrite(b)] if b == b"x"));
    let eff = update(
        &mut state,
        Msg::Key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE)),
    );
    assert!(matches!(eff.as_slice(), [Effect::TermScroll(5)]));
    let eff = update(
        &mut state,
        Msg::Key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE)),
    );
    assert!(matches!(eff.as_slice(), [Effect::TermScroll(0)]));
    update(
        &mut state,
        Msg::Key(KeyEvent::new(KeyCode::Char(']'), KeyModifiers::CTRL)),
    );
    assert!(matches!(
        &state.modal,
        Some(ModalState::Exec(e)) if !e.interactive
    ));
    // Abort double-confirm cancel (`c` then `n`), then confirm (`c` then `y`).
    update(&mut state, Msg::Key(KeyEvent::ch('c')));
    assert!(update(&mut state, Msg::Key(KeyEvent::ch('n'))).is_empty());
    update(&mut state, Msg::Key(KeyEvent::ch('c')));
    let eff = update(&mut state, Msg::Key(KeyEvent::ch('y')));
    assert_eq!(eff, vec![Effect::CancelExec]);
    let eff = update(&mut state, Msg::Key(KeyEvent::ch('t')));
    assert!(eff.is_empty());

    // 6. DetailOverlay: hardware nav keys, help, theme cycle, Ctrl+C quit.
    state.viewport = (100, 30);
    let dk = PkgKey::new(BackendId::Arch, "extra", PkgScope::System, "ripgrep");
    let cat = Arc::new(Catalog {
        distro_id: "arch".into(),
        packages: vec![Package {
            key: dk.clone(),
            version: "14.1".into(),
            installed_version: None,
            desc: "fast grep".into(),
            installed_size: None,
            download_size: None,
            installed: false,
            explicit: false,
            orphan: false,
            foreign: false,
            has_update: false,
        }],
        repo_counts: Vec::new(),
    });
    update(&mut state, Msg::CatalogLoaded(Box::new(cat)));
    state.insert_detail_cache(
        dk,
        rig_core::PkgDetail {
            description: Some("line\n".repeat(40).into()),
            ..rig_core::PkgDetail::default()
        },
    );
    state.modal = Some(ModalState::DetailOverlay);
    update(
        &mut state,
        Msg::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
    );
    update(
        &mut state,
        Msg::Key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE)),
    );
    update(
        &mut state,
        Msg::Key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE)),
    );
    update(
        &mut state,
        Msg::Key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE)),
    );
    update(
        &mut state,
        Msg::Key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE)),
    );
    update(
        &mut state,
        Msg::Key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE)),
    );
    let eff = update(&mut state, Msg::Key(KeyEvent::ch('t')));
    assert!(matches!(eff.as_slice(), [Effect::SaveTheme(_)]));
    update(&mut state, Msg::Key(KeyEvent::ch('?')));
    assert!(matches!(state.modal, Some(ModalState::Help)));
    state.modal = Some(ModalState::DetailOverlay);
    update(
        &mut state,
        Msg::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CTRL)),
    );
    assert!(state.should_quit);
}
