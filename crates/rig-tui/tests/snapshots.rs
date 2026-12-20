use std::sync::Arc;
use std::time::Duration;

use insta::assert_snapshot;
use ratatui_core::backend::TestBackend;
use ratatui_core::style::Color;
use ratatui_core::terminal::Terminal;
use rig_core::{
    BackendId, ByteSize, Catalog, IconMode, KeyCode, KeyEvent, Package, PkgDetail, PkgKey,
    PkgScope, TermCell, TermSnapshot, ThemeId, TxPlan, TxRequest,
};
use rig_tui::{
    AppState, ColorDepth, KEYBINDINGS, Msg, detect_icon_mode, resolve_theme, update, view,
};

fn render_to_string(state: &AppState, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| view(state, frame)).unwrap();
    terminal.backend().to_string()
}

fn make_state(theme_id: ThemeId, depth: ColorDepth) -> AppState {
    let theme = resolve_theme(&theme_id, depth);
    let icons = detect_icon_mode(
        IconMode::Unicode,
        Some("xterm-256color"),
        Some("en_US.UTF-8"),
        None,
    );
    AppState::new(
        "cachyos",
        "0 backends (M0 shell)",
        theme,
        depth,
        icons,
        false,
    )
}

#[test]
fn snapshot_tokyo_night_three_breakpoints() {
    let state = make_state(ThemeId::TokyoNight, ColorDepth::Truecolor);
    assert_snapshot!("tokyo_night_80x24", render_to_string(&state, 80, 24));
    assert_snapshot!("tokyo_night_120x40", render_to_string(&state, 120, 40));
    assert_snapshot!("tokyo_night_200x60", render_to_string(&state, 200, 60));
}

#[test]
fn snapshot_terminal_ansi_three_breakpoints() {
    let state = make_state(ThemeId::Terminal, ColorDepth::Ansi16);
    assert_snapshot!("terminal_ansi_80x24", render_to_string(&state, 80, 24));
    assert_snapshot!("terminal_ansi_120x40", render_to_string(&state, 120, 40));
    assert_snapshot!("terminal_ansi_200x60", render_to_string(&state, 200, 60));
}

#[test]
fn snapshot_help_and_detail_overlays() {
    let mut state = make_state(ThemeId::TokyoNight, ColorDepth::Truecolor);
    update(&mut state, Msg::Key(KeyEvent::ch('?')));
    let help_rendered = render_to_string(&state, 120, 40);
    assert_snapshot!("tokyo_night_help_120x40", help_rendered);

    // RT-30: Every keybinding in the single registry appears in the ? help modal.
    for binding in KEYBINDINGS {
        assert!(
            help_rendered.contains(binding.keys_label),
            "Help modal omitted keybinding '{}'",
            binding.keys_label
        );
    }

    update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Esc)));
    update(&mut state, Msg::Key(KeyEvent::ch('d')));
    assert_snapshot!(
        "tokyo_night_detail_overlay_100x30",
        render_to_string(&state, 100, 30)
    );
}

#[test]
fn snapshot_narrow_64x20() {
    let state = make_state(ThemeId::TokyoNight, ColorDepth::Truecolor);
    assert_snapshot!("tokyo_night_narrow_64x20", render_to_string(&state, 64, 20));
}

#[test]
fn snapshot_exec_modal_indeterminate_and_finished() {
    let mut state = make_state(ThemeId::TokyoNight, ColorDepth::Truecolor);
    update(
        &mut state,
        Msg::ExecStarted {
            command_label: "sh -c echo-check".into(),
            interactive: false,
        },
    );
    let mut snap = TermSnapshot::empty(96, 20);
    for (i, ch) in "line 1: working in real PTY...".chars().enumerate() {
        snap.cells[i] = TermCell {
            ch,
            width: 1,
            ..Default::default()
        };
    }
    update(&mut state, Msg::TermSnapshotReady(Arc::new(snap)));
    update(
        &mut state,
        Msg::ExecTick {
            elapsed: Duration::from_secs(4),
        },
    );
    assert_snapshot!(
        "exec_modal_running_120x40",
        render_to_string(&state, 120, 40)
    );

    update(
        &mut state,
        Msg::ExecFinished {
            exit_code: Some(0),
            interrupted: false,
            success: true,
            tail_lines: vec!["line 1: working in real PTY...".into()],
            applied: Vec::new(),
        },
    );
    assert_snapshot!("exec_modal_done_120x40", render_to_string(&state, 120, 40));
}

#[test]
fn buffer_styles_match_truecolor_vs_ansi_vs_monochrome() {
    let tn = make_state(ThemeId::TokyoNight, ColorDepth::Truecolor);
    let mut term_tn = Terminal::new(TestBackend::new(120, 40)).unwrap();
    term_tn.draw(|f| view(&tn, f)).unwrap();
    assert_eq!(
        term_tn.backend().buffer()[(5, 10)].bg,
        Color::Rgb(0x1a, 0x1b, 0x26)
    );

    let ansi = make_state(ThemeId::Terminal, ColorDepth::Ansi16);
    let mut term_ansi = Terminal::new(TestBackend::new(120, 40)).unwrap();
    term_ansi.draw(|f| view(&ansi, f)).unwrap();
    assert_eq!(term_ansi.backend().buffer()[(5, 10)].bg, Color::Reset);

    let mono = make_state(ThemeId::TokyoNight, ColorDepth::Monochrome);
    let mut term_mono = Terminal::new(TestBackend::new(120, 40)).unwrap();
    term_mono.draw(|f| view(&mono, f)).unwrap();
    assert_eq!(term_mono.backend().buffer()[(5, 10)].bg, Color::Reset);
}

#[test]
fn snapshot_populated_catalog_and_protected_confirm_modal() {
    let mut state = make_state(ThemeId::TokyoNight, ColorDepth::Truecolor);
    let bash_key = PkgKey::new(BackendId::Arch, "cachyos-v3", PkgScope::System, "bash");
    let rg_key = PkgKey::new(BackendId::Arch, "extra", PkgScope::System, "ripgrep");
    let linux_key = PkgKey::new(BackendId::Arch, "core", PkgScope::System, "linux-cachyos");

    let mut cat = Catalog {
        distro_id: "cachyos".into(),
        packages: vec![
            Package {
                key: bash_key.clone(),
                version: "5.3.20-3".into(),
                installed_version: Some("5.3.20-3".into()),
                desc: "The GNU Bourne Again shell".into(),
                installed_size: Some(ByteSize(10_231_908)),
                download_size: Some(ByteSize(2_110_089)),
                installed: true,
                explicit: false,
                orphan: false,
                foreign: false,
                has_update: false,
            },
            Package {
                key: rg_key.clone(),
                version: "16.0.0-1".into(),
                installed_version: None,
                desc: "Fast regex line search tool".into(),
                installed_size: Some(ByteSize(4_387_381)),
                download_size: Some(ByteSize(1_466_985)),
                installed: false,
                explicit: false,
                orphan: false,
                foreign: false,
                has_update: false,
            },
            Package {
                key: linux_key.clone(),
                version: "6.14.2-1".into(),
                installed_version: Some("6.14.1-1".into()),
                desc: "The Linux kernel and modules".into(),
                installed_size: Some(ByteSize(140_000_000)),
                download_size: Some(ByteSize(92_000_000)),
                installed: true,
                explicit: true,
                orphan: false,
                foreign: false,
                has_update: true,
            },
        ],
        repo_counts: Vec::new(),
    };
    cat.recompute_repo_counts();

    update(&mut state, Msg::CatalogLoaded(Box::new(Arc::new(cat))));
    update(
        &mut state,
        Msg::DetailLoaded {
            key: bash_key,
            detail: Box::new(PkgDetail {
                maintainer: Some("CachyOS <admin@cachyos.org>".into()),
                license: Some("GPL-3.0-or-later".into()),
                url: Some("https://www.gnu.org/software/bash/bash.html".into()),
                depends: vec!["readline".into(), "glibc".into(), "ncurses".into()],
                required_by: vec![],
                conflicts: vec![],
                installed_size: Some(ByteSize(10_231_908)),
                download_size: Some(ByteSize(2_110_089)),
            }),
        },
    );
    assert_snapshot!(
        "populated_catalog_120x40",
        render_to_string(&state, 120, 40)
    );

    update(
        &mut state,
        Msg::TxPlanReady {
            request: TxRequest {
                install: vec![],
                remove: vec![linux_key.clone()],
                upgrade: false,
            },
            plan: TxPlan {
                to_remove: vec![linux_key.clone()],
                download_size: Some(ByteSize(0)),
                ..TxPlan::default()
            },
            protected_targets: vec![linux_key],
        },
    );
    assert_snapshot!(
        "protected_confirm_modal_120x40",
        render_to_string(&state, 120, 40)
    );
}

#[test]
fn rt30_scroll_column_offsets_stay_stable_and_remove_chips_render() {
    let mut state = make_state(ThemeId::TokyoNight, ColorDepth::Truecolor);
    let mut packages = Vec::new();
    for i in 0..45 {
        let repo = if i < 20 { "core" } else { "cachyos-extra-v3" };
        packages.push(Package {
            key: PkgKey::new(
                BackendId::Arch,
                repo,
                PkgScope::System,
                format!("pkg-{i:02}"),
            ),
            version: format!("1.{i}.0-1").into(),
            installed_version: Some(format!("1.{i}.0-1").into()),
            desc: "scroll stability check".into(),
            installed_size: Some(ByteSize((i as u64 + 1) * 1024 * 1024)),
            download_size: None,
            installed: true,
            explicit: i % 2 == 0,
            orphan: i % 7 == 0,
            foreign: i % 11 == 0,
            has_update: false,
        });
    }
    let mut cat = Catalog {
        distro_id: "cachyos".into(),
        packages,
        repo_counts: Vec::new(),
    };
    cat.recompute_repo_counts();
    update(&mut state, Msg::CatalogLoaded(Box::new(Arc::new(cat))));

    let top = render_to_string(&state, 120, 40);
    let top_ver_col = top
        .lines()
        .find(|l| l.contains("ST PACKAGE"))
        .and_then(|l| l.find("VERSION"))
        .expect("VERSION header");
    let top_repo_col = top
        .lines()
        .find(|l| l.contains("ST PACKAGE"))
        .and_then(|l| l.find("REPO"))
        .expect("REPO header");

    for _ in 0..40 {
        update(&mut state, Msg::Key(KeyEvent::ch('j')));
    }
    let scrolled = render_to_string(&state, 120, 40);
    let scrolled_ver_col = scrolled
        .lines()
        .find(|l| l.contains("ST PACKAGE"))
        .and_then(|l| l.find("VERSION"))
        .expect("VERSION header after scroll");
    let scrolled_repo_col = scrolled
        .lines()
        .find(|l| l.contains("ST PACKAGE"))
        .and_then(|l| l.find("REPO"))
        .expect("REPO header after scroll");
    assert_eq!(top_ver_col, scrolled_ver_col);
    assert_eq!(top_repo_col, scrolled_repo_col);

    // Switch to Remove tab and cycle filter chip via `f`.
    update(&mut state, Msg::Key(KeyEvent::ch('2')));
    let remove_all = render_to_string(&state, 120, 40);
    assert!(remove_all.contains("Explicit"));
    assert!(remove_all.contains("Orphans"));
    assert!(remove_all.contains("Foreign"));
    assert_eq!(state.filtered.len(), 45);

    update(&mut state, Msg::Key(KeyEvent::ch('f'))); // Explicit
    assert_eq!(state.filtered.len(), 23);
    update(&mut state, Msg::Key(KeyEvent::ch('f'))); // Orphans
    assert_eq!(state.filtered.len(), 7);
    update(&mut state, Msg::Key(KeyEvent::ch('f'))); // Foreign
    assert_eq!(state.filtered.len(), 5);
}
