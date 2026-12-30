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
    update(&mut state, Msg::Resize(100, 30));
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

    // Expanding output after completion must show finished chrome and hide the cursor.
    update(&mut state, Msg::Key(KeyEvent::ch('t')));
    let expanded_done = render_to_string(&state, 120, 40);
    assert!(expanded_done.contains("finished"));
    assert!(!expanded_done.contains("Live Terminal"));
    assert_snapshot!("exec_modal_done_output_120x40", expanded_done);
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

    // Default config inherits terminal colors + transparency (`Color::Reset` bg everywhere).
    let cfg = rig_core::Config::default();
    assert_eq!(cfg.general.theme, ThemeId::Terminal);
    assert_eq!(term_ansi.backend().buffer()[(0, 0)].bg, Color::Reset);
    assert_eq!(term_ansi.backend().buffer()[(0, 39)].bg, Color::Reset);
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
                architecture: Some("x86_64_v3".into()),
                validated_by: Some("SHA-256 Sum  Signature".into()),
                depends: vec!["readline".into(), "glibc".into(), "ncurses".into()],
                required_by: vec!["base".into(), "coreutils".into()],
                optional_deps: vec!["bash-completion: for tab completion".into()],
                provides: vec!["sh".into()],
                conflicts: vec![],
                installed_size: Some(ByteSize(10_231_908)),
                download_size: Some(ByteSize(2_110_089)),
                ..PkgDetail::default()
            }),
        },
    );
    assert_snapshot!(
        "populated_catalog_120x40",
        render_to_string(&state, 120, 40)
    );
    assert_snapshot!(
        "populated_stacked_detail_90x42",
        render_to_string(&state, 90, 42)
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
        .find(|l| l.contains("REPO") && l.contains("PACKAGE"))
        .and_then(|l| l.find("VERSION"))
        .expect("VERSION header");
    let top_repo_col = top
        .lines()
        .find(|l| l.contains("REPO") && l.contains("PACKAGE"))
        .and_then(|l| l.find("REPO"))
        .expect("REPO header");

    for _ in 0..40 {
        update(&mut state, Msg::Key(KeyEvent::ch('j')));
    }
    let scrolled = render_to_string(&state, 120, 40);
    let scrolled_ver_col = scrolled
        .lines()
        .find(|l| l.contains("REPO") && l.contains("PACKAGE"))
        .and_then(|l| l.find("VERSION"))
        .expect("VERSION header after scroll");
    let scrolled_repo_col = scrolled
        .lines()
        .find(|l| l.contains("REPO") && l.contains("PACKAGE"))
        .and_then(|l| l.find("REPO"))
        .expect("REPO header after scroll");
    assert_eq!(top_ver_col, scrolled_ver_col);
    assert_eq!(top_repo_col, scrolled_repo_col);

    // Switch to Remove tab and cycle filter chip via `f` and `h`/`l`.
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

    // Navigate chips with `h`/`l` across repos and back.
    update(&mut state, Msg::Key(KeyEvent::ch('l'))); // cachyos-extra-v3
    assert_eq!(state.filtered.len(), 25);
    update(&mut state, Msg::Key(KeyEvent::ch('l'))); // core
    assert_eq!(state.filtered.len(), 20);
    update(&mut state, Msg::Key(KeyEvent::ch('h'))); // back to cachyos-extra-v3
    assert_eq!(state.filtered.len(), 25);

    // Verify `J`/`K` clamp to real content (0 when content fits, scrolls when content overflows).
    update(&mut state, Msg::Key(KeyEvent::ch('J')));
    assert_eq!(state.detail_scroll, 0);
    if let Some((_, pkg)) = state.selected_package() {
        let sel_key = pkg.key.clone();
        update(
            &mut state,
            Msg::DetailLoaded {
                key: sel_key,
                detail: Box::new(PkgDetail {
                    depends: (0..40).map(|i| format!("dep-{i}").into()).collect(),
                    required_by: (0..25).map(|i| format!("req-{i}").into()).collect(),
                    optional_deps: (0..12)
                        .map(|i| format!("opt-{i}: extra feature {i}").into())
                        .collect(),
                    ..PkgDetail::default()
                }),
            },
        );
    }
    update(&mut state, Msg::Key(KeyEvent::ch('J')));
    assert_eq!(state.detail_scroll, 2);
    update(&mut state, Msg::Key(KeyEvent::ch('K')));
    assert_eq!(state.detail_scroll, 0);
}

#[test]
fn install_hl_chips_sort_alphabetically_and_show_honest_aur_note() {
    let mut state = make_state(ThemeId::Terminal, ColorDepth::Ansi16);
    state.has_aur_helper = true;
    let mut cat = Catalog {
        distro_id: "cachyos".into(),
        packages: vec![
            Package {
                key: PkgKey::new(BackendId::Arch, "cachyos-v3", PkgScope::System, "zlib"),
                version: "1.3-1".into(),
                installed_version: Some("1.3-1".into()),
                desc: "Compression library".into(),
                installed_size: Some(ByteSize(500_000)),
                download_size: None,
                installed: true,
                explicit: false,
                orphan: false,
                foreign: false,
                has_update: false,
            },
            Package {
                key: PkgKey::new(BackendId::Arch, "extra", PkgScope::System, "0ad"),
                version: "0.28.0-5".into(),
                installed_version: None,
                desc: "Cross-platform RTS game".into(),
                installed_size: Some(ByteSize(1_400_000_000)),
                download_size: Some(ByteSize(18_000_000)),
                installed: false,
                explicit: false,
                orphan: false,
                foreign: false,
                has_update: false,
            },
        ],
        repo_counts: Vec::new(),
    };
    cat.recompute_repo_counts();
    update(&mut state, Msg::CatalogLoaded(Box::new(Arc::new(cat))));

    // Sorted alphabetically across repos: `0ad` (extra) before `zlib` (cachyos-v3).
    assert_eq!(state.catalog.packages[state.filtered[0]].key.name, "0ad");
    assert_eq!(state.catalog.packages[state.filtered[1]].key.name, "zlib");

    // Exact chip order when updates == 0: All, AUR, Installed, Not Installed, then repos.
    // (Updates is auto-hidden when 0 updates exist; Flatpak is disabled on `state` in this test.)
    let labels: Vec<String> = state
        .available_chips
        .iter()
        .map(|c| c.label().to_string())
        .collect();
    assert_eq!(
        labels,
        vec![
            "All",
            "AUR",
            "Installed",
            "Not Installed",
            "cachyos-v3",
            "extra"
        ]
    );

    // `l` cycles All -> AUR -> Installed -> Not Installed -> cachyos-v3 -> extra.
    update(&mut state, Msg::Key(KeyEvent::ch('l'))); // AUR
    assert_eq!(state.active_chip, rig_tui::ChipFilter::Aur);
    let aur_rendered = render_to_string(&state, 120, 40);
    assert!(
        aur_rendered.contains("Checking AUR catalog cache..."),
        "expected lazy AUR loading message:\n{aur_rendered}"
    );

    // Offline failure renders honest message + retry hint.
    update(
        &mut state,
        Msg::AurCatalogFailed {
            reason: "No internet connection — could not reach aur.archlinux.org".into(),
        },
    );
    let aur_failed = render_to_string(&state, 120, 40);
    assert!(
        aur_failed.contains("No internet connection"),
        "expected offline banner:\n{aur_failed}"
    );
    assert!(
        aur_failed.contains("press r to retry"),
        "got:\n{aur_failed}"
    );

    // Stale cached fallback renders cached count + offline reason.
    update(
        &mut state,
        Msg::AurCatalogLoaded {
            count: 130_833,
            from_stale_cache: true,
            offline_reason: Some("Connection lost after 3.4 MiB".into()),
        },
    );
    let aur_stale = render_to_string(&state, 120, 40);
    assert!(
        aur_stale.contains("Cached AUR (130,833 pkgs)"),
        "got:\n{aur_stale}"
    );
    assert!(
        aur_stale.contains("Connection lost after 3.4 MiB"),
        "got:\n{aur_stale}"
    );

    update(&mut state, Msg::Key(KeyEvent::ch('l'))); // Installed
    assert_eq!(state.filtered.len(), 1);
    assert_eq!(state.catalog.packages[state.filtered[0]].key.name, "zlib");

    update(&mut state, Msg::Key(KeyEvent::ch('l'))); // Not Installed
    assert_eq!(state.filtered.len(), 1);
    assert_eq!(state.catalog.packages[state.filtered[0]].key.name, "0ad");

    update(&mut state, Msg::Key(KeyEvent::ch('l'))); // cachyos-v3
    update(&mut state, Msg::Key(KeyEvent::ch('l'))); // extra
    assert_eq!(state.filtered.len(), 1);
    assert_eq!(state.catalog.packages[state.filtered[0]].key.repo, "extra");

    // Without an AUR helper (e.g., Fedora/Debian), AUR chip is automatically removed.
    state.has_aur_helper = false;
    state.recompute_chips();
    assert!(!state.available_chips.contains(&rig_tui::ChipFilter::Aur));
}

#[test]
fn flatpak_chip_lazy_loads_and_dedups_backend_repo_chips() {
    let mut state = make_state(ThemeId::Terminal, ColorDepth::Ansi16);
    state.has_aur_helper = true;
    state.has_flatpak = true;
    let mut cat = Catalog {
        distro_id: "cachyos".into(),
        packages: vec![
            Package {
                key: PkgKey::new(BackendId::Aur, "aur", PkgScope::System, "yay-bin"),
                version: "13.1.0-1".into(),
                installed_version: Some("13.1.0-1".into()),
                desc: "AUR helper".into(),
                installed_size: None,
                download_size: None,
                installed: true,
                explicit: true,
                orphan: false,
                foreign: true,
                has_update: false,
            },
            Package {
                key: PkgKey::new(
                    BackendId::Flatpak,
                    "flathub",
                    PkgScope::User,
                    "com.github.tchx84.Flatseal",
                ),
                version: "2.4.1".into(),
                installed_version: Some("2.4.1".into()),
                desc: "Manage Flatpak permissions".into(),
                installed_size: None,
                download_size: None,
                installed: true,
                explicit: true,
                orphan: false,
                foreign: false,
                has_update: false,
            },
            Package {
                key: PkgKey::new(BackendId::Flatpak, "flatpak", PkgScope::System, "dup"),
                version: "1.0".into(),
                installed_version: None,
                desc: "Sample Flatpak app".into(),
                installed_size: None,
                download_size: None,
                installed: false,
                explicit: false,
                orphan: false,
                foreign: false,
                has_update: false,
            },
        ],
        repo_counts: Vec::new(),
    };
    cat.recompute_repo_counts();
    update(&mut state, Msg::CatalogLoaded(Box::new(Arc::new(cat))));

    let labels: Vec<String> = state
        .available_chips
        .iter()
        .map(|c| c.label().to_string())
        .collect();
    assert_eq!(
        labels,
        vec![
            "All",
            "AUR",
            "Flatpak",
            "Installed",
            "Not Installed",
            "flathub"
        ]
    );

    // Entering Flatpak chip triggers lazy load effect once.
    update(&mut state, Msg::Key(KeyEvent::ch('l'))); // AUR
    let effects = update(&mut state, Msg::Key(KeyEvent::ch('l'))); // Flatpak
    assert_eq!(state.active_chip, rig_tui::ChipFilter::Flatpak);
    assert!(effects.contains(&rig_tui::Effect::LoadFlatpakCatalog {
        force_refresh: false
    }));
    let loading = render_to_string(&state, 120, 40);
    assert!(
        loading.contains("Checking Flatpak catalog cache..."),
        "got:\n{loading}"
    );

    update(
        &mut state,
        Msg::FlatpakCatalogFailed {
            reason: "No internet connection — could not reach Flatpak remote".into(),
        },
    );
    let failed = render_to_string(&state, 120, 40);
    assert!(failed.contains("No internet connection"), "got:\n{failed}");
    assert!(
        failed.contains("Showing installed Flatpak apps below"),
        "got:\n{failed}"
    );

    update(
        &mut state,
        Msg::FlatpakCatalogLoaded {
            count: 7_197,
            from_stale_cache: true,
            offline_reason: Some("Connection timed out".into()),
        },
    );
    let stale = render_to_string(&state, 120, 40);
    assert!(
        stale.contains("Cached Flatpak (7,197 apps)"),
        "got:\n{stale}"
    );
    assert!(stale.contains("Connection timed out"), "got:\n{stale}");

    // `r` on Flatpak chip refreshes Flatpak catalog directly.
    let refresh_effects = update(&mut state, Msg::Key(KeyEvent::ch('r')));
    assert!(
        refresh_effects.contains(&rig_tui::Effect::LoadFlatpakCatalog {
            force_refresh: true
        })
    );
}

#[test]
fn search_filter_chips_and_size_diagnostic_render_clearly() {
    let mut state = make_state(ThemeId::TokyoNight, ColorDepth::Truecolor);
    let mut cat = Catalog {
        distro_id: "cachyos".into(),
        packages: vec![
            Package {
                key: PkgKey::new(BackendId::Arch, "cachyos-v3", PkgScope::System, "bash"),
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
                key: PkgKey::new(
                    BackendId::Arch,
                    "cachyos-v3",
                    PkgScope::System,
                    "compiler-rt",
                ),
                version: "23.1.7-2".into(),
                installed_version: Some("23.1.7-2".into()),
                desc: "Compiler runtime libraries for clang".into(),
                installed_size: Some(ByteSize(60_200_000)),
                download_size: Some(ByteSize(4_000_000)),
                installed: true,
                explicit: false,
                orphan: false,
                foreign: false,
                has_update: false,
            },
            Package {
                key: PkgKey::new(BackendId::Arch, "extra", PkgScope::System, "firefox"),
                version: "161.0-1".into(),
                installed_version: None,
                desc: "Fast, Private & Safe Web Browser".into(),
                installed_size: Some(ByteSize(311_951_360)),
                download_size: Some(ByteSize(72_000_000)),
                installed: false,
                explicit: false,
                orphan: false,
                foreign: false,
                has_update: false,
            },
        ],
        repo_counts: Vec::new(),
    };
    cat.recompute_repo_counts();
    update(&mut state, Msg::CatalogLoaded(Box::new(Arc::new(cat))));

    // Type `size:57` (unitless) — must show diagnostic pill instead of pretending it filtered.
    update(&mut state, Msg::Key(KeyEvent::ch('/')));
    for ch in "size:57".chars() {
        update(&mut state, Msg::Key(KeyEvent::ch(ch)));
    }
    let diag_rendered = render_to_string(&state, 160, 24);
    assert!(
        diag_rendered.contains("missing unit"),
        "got:\n{diag_rendered}"
    );
    assert!(diag_rendered.contains("1 issue"), "got:\n{diag_rendered}");

    // Replace with `size:>50MiB` — must render exact IEC chip and narrow to 2 matches.
    update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Esc)));
    update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Esc)));
    update(&mut state, Msg::Key(KeyEvent::ch('/')));
    for ch in "size:>50MiB".chars() {
        update(&mut state, Msg::Key(KeyEvent::ch(ch)));
    }
    let filtered_rendered = render_to_string(&state, 160, 24);
    assert!(
        filtered_rendered.contains("size > 50.0 MiB"),
        "got:\n{filtered_rendered}"
    );
    assert!(
        filtered_rendered.contains("1/2"),
        "got:\n{filtered_rendered}"
    );
    assert!(
        filtered_rendered.contains("DESCRIPTION"),
        "got:\n{filtered_rendered}"
    );
    assert_snapshot!("populated_search_chips_160x24", filtered_rendered);
}

#[test]
fn snapshot_password_modal_and_failed_exec_and_determinate_progress() {
    let mut state = make_state(ThemeId::TokyoNight, ColorDepth::Truecolor);
    let plan = TxPlan {
        to_install: vec![PkgKey::new(
            BackendId::Apt,
            "main",
            PkgScope::System,
            "curl",
        )],
        download_size: Some(ByteSize(2_048_000)),
        installed_size_delta: Some(6_144_000),
        ..TxPlan::default()
    };

    // Password modal snapshot (masked bullets, never leaks plaintext).
    update(
        &mut state,
        Msg::RequestSudoPassword {
            plan: plan.clone(),
            interactive: false,
            error: Some("Incorrect password, try again.".to_owned()),
        },
    );
    for ch in "secret-pass".chars() {
        update(&mut state, Msg::Key(KeyEvent::ch(ch)));
    }
    let pw_rendered = render_to_string(&state, 120, 40);
    assert!(!pw_rendered.contains("secret-pass"));
    assert_snapshot!("password_modal_120x40", pw_rendered);
    update(&mut state, Msg::Key(KeyEvent::key(KeyCode::Esc)));

    // Determinate progress snapshot (APT-style observed package bar, byte bar, and real speed_history).
    state.last_exec_plan = Some(plan);
    update(
        &mut state,
        Msg::ExecStarted {
            command_label: "apt-get install -y curl".into(),
            interactive: false,
        },
    );
    let mut prog = rig_core::ProgressState::new(Some(4));
    let k1 = PkgKey::new(BackendId::Apt, "main", PkgScope::System, "libcurl4");
    let k2 = PkgKey::new(BackendId::Apt, "main", PkgScope::System, "curl");
    prog.observe_pkg_step(k1, rig_core::PkgStep::Done, Duration::from_secs(2));
    prog.observe_pkg_step(k2, rig_core::PkgStep::Downloading, Duration::from_secs(3));
    prog.phases[0].status = rig_core::PhaseStatus::Done;
    prog.phases[1].status = rig_core::PhaseStatus::Active(rig_core::ProgressSignal::Determinate {
        done: 1,
        total: 2,
        bytes_done: Some(1_024_000),
        bytes_total: Some(2_048_000),
        speed_bps: Some(512_000),
        eta_secs: Some(2),
    });
    for bps in [120_000u64, 240_000, 380_000, 512_000, 450_000, 512_000] {
        prog.push_speed_sample(bps, Duration::from_secs(3));
    }
    update(&mut state, Msg::ExecProgress(prog));
    update(
        &mut state,
        Msg::ExecTick {
            elapsed: Duration::from_secs(5),
        },
    );
    assert_snapshot!(
        "exec_determinate_progress_120x40",
        render_to_string(&state, 120, 40)
    );

    // Failed exec summary (with origin_plan -> shows `r Retry Interactively`).
    update(
        &mut state,
        Msg::ExecFinished {
            exit_code: Some(1),
            interrupted: false,
            success: false,
            tail_lines: vec![
                "Reading package lists... Done".into(),
                "error: unable to lock database".into(),
            ],
            applied: Vec::new(),
        },
    );
    // Failed exec auto-collapses to summary view (with origin_plan -> shows `r Retry Interactively`).
    let failed_with_plan = render_to_string(&state, 120, 40);
    assert!(failed_with_plan.contains("r Retry Interactively"));
    assert_snapshot!("exec_failed_summary_120x40", failed_with_plan);

    // Without origin_plan, `r Retry Interactively` is omitted.
    if let Some(rig_tui::ModalState::Exec(exec)) = &mut state.modal {
        exec.origin_plan = None;
    }
    let failed_no_plan = render_to_string(&state, 120, 40);
    assert!(!failed_no_plan.contains("r Retry Interactively"));
}

#[test]
fn snapshot_no_color_ascii_and_remove_and_updates_tabs() {
    let theme = resolve_theme(&ThemeId::Terminal, ColorDepth::Monochrome);
    let icons = detect_icon_mode(IconMode::Ascii, Some("dumb"), Some("C"), None);
    let mut state = AppState::new(
        "debian",
        "apt (2.9.0)",
        theme,
        ColorDepth::Monochrome,
        icons,
        true,
    );
    let mut cat = Catalog {
        distro_id: "debian".into(),
        packages: vec![
            Package {
                key: PkgKey::new(BackendId::Apt, "main", PkgScope::System, "curl"),
                version: "8.11.0-1".into(),
                installed_version: Some("8.10.0-1".into()),
                desc: "command line tool for transferring data".into(),
                installed_size: Some(ByteSize(512_000)),
                download_size: Some(ByteSize(256_000)),
                installed: true,
                explicit: true,
                orphan: false,
                foreign: false,
                has_update: true,
            },
            Package {
                key: PkgKey::new(BackendId::Apt, "main", PkgScope::System, "libunused"),
                version: "1.2.3-1".into(),
                installed_version: Some("1.2.3-1".into()),
                desc: "orphaned library package".into(),
                installed_size: Some(ByteSize(128_000)),
                download_size: None,
                installed: true,
                explicit: false,
                orphan: true,
                foreign: false,
                has_update: false,
            },
        ],
        repo_counts: Vec::new(),
    };
    cat.recompute_repo_counts();
    update(&mut state, Msg::CatalogLoaded(Box::new(Arc::new(cat))));

    // NO_COLOR / ASCII mode.
    assert_snapshot!("no_color_ascii_120x40", render_to_string(&state, 120, 40));

    // Switch to Remove tab and Updates tab in Tokyo Night Unicode.
    let mut tn = make_state(ThemeId::TokyoNight, ColorDepth::Truecolor);
    let cat2 = (*state.catalog).clone();
    update(&mut tn, Msg::CatalogLoaded(Box::new(Arc::new(cat2))));
    update(&mut tn, Msg::Key(KeyEvent::ch('2')));
    assert_snapshot!("remove_tab_120x40", render_to_string(&tn, 120, 40));
    update(&mut tn, Msg::Key(KeyEvent::ch('3')));
    assert_snapshot!("updates_tab_120x40", render_to_string(&tn, 120, 40));
}
