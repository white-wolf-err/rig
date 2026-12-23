use super::*;
use crate::theme::ColorDepth;

#[test]
fn highlight_spans_handles_sorted_and_unsorted_indices() {
    let normal = Style::default();
    let hl = Style::default().add_modifier(Modifier::BOLD);

    let spans = highlight_spans("ripgrep", &[0, 3, 6], normal, hl);
    assert_eq!(spans.len(), 5);
    assert_eq!(spans[0].content, "r");
    assert_eq!(spans[0].style, hl);
    assert_eq!(spans[1].content, "ip");
    assert_eq!(spans[1].style, normal);
    assert_eq!(spans[2].content, "g");
    assert_eq!(spans[2].style, hl);

    let unsorted = highlight_spans("ripgrep", &[6, 0, 3, 3], normal, hl);
    assert_eq!(unsorted, spans);
}

#[test]
fn search_input_horizontal_scroll_tracks_cjk_char_cursor() {
    let (before, after) = slice_input_around_cursor("日本語テスト文字列", 3, 8);
    assert!(before.width() + after.width() <= 8);
    assert!(before.ends_with('語'));
    assert!(after.starts_with('テ'));

    let long = "abcdefghijklmnopqrstuvwxyz";
    let (b2, a2) = slice_input_around_cursor(long, 25, 10);
    assert!(b2.width() + a2.width() <= 10);
    assert!(b2.ends_with('y'));
    assert_eq!(a2, "z");
}

#[test]
fn wrapped_line_count_matches_word_boundaries() {
    let lines = vec![Line::from("alpha beta gamma delta")];
    // Width 12: "alpha beta " (11) | "gamma delta" (11) -> 2 lines (not 2 at char boundary).
    assert_eq!(wrapped_line_count(&lines, 12), 2);
    // Width 10: "alpha " (6) | "beta " (5) | "gamma " (6) | "delta" (5) -> 4 lines.
    let lines2 = vec![Line::from("four supercalifragilistic words")];
    // Width 10: "four " (5) | "supercalif" (10) | "ragilistic" (10) | " words" (6) -> 4 lines
    // Compare directly against Paragraph rendering into a TestBackend buffer!
    let mut exact_rows = 0usize;
    for w in [10u16, 12, 16, 20, 40] {
        let line_text = "alpha beta gamma https://example.org/very/long/package/url/path tail";
        let test_lines = vec![Line::from(line_text)];
        let expected = {
            let h = 12u16;
            let mut buf = Buffer::empty(Rect::new(0, 0, w, h));
            Paragraph::new(test_lines.clone())
                .wrap(Wrap { trim: false })
                .render(Rect::new(0, 0, w, h), &mut buf);
            let mut last_non_empty = 0usize;
            for y in 0..usize::from(h) {
                let row_has_text =
                    (0..usize::from(w)).any(|x| buf[(x as u16, y as u16)].symbol() != " ");
                if row_has_text {
                    last_non_empty = y + 1;
                }
            }
            last_non_empty
        };
        assert_eq!(
            wrapped_line_count(&test_lines, w),
            expected,
            "mismatch at width {w}"
        );
        exact_rows += expected;
    }
    assert!(exact_rows > 0);
    assert_eq!(wrapped_line_count(&lines2, 10), 4);
}

#[test]
fn tiny_viewports_and_all_modals_render_without_panic() {
    use ratatui_core::backend::TestBackend;
    use ratatui_core::terminal::Terminal;
    use rig_core::{ByteSize, Catalog, Package, PkgScope, ThemeId, TxPlan, TxRequest};

    let make_base = |icons: IconMode| {
        let theme = crate::theme::resolve_theme(&ThemeId::TokyoNight, ColorDepth::Truecolor);
        let icon_set = crate::theme::detect_icon_mode(icons, Some("xterm-256color"), None, None);
        let mut s = AppState::new(
            "arch",
            "pacman",
            theme,
            ColorDepth::Truecolor,
            icon_set,
            false,
        );
        let key = PkgKey::new(BackendId::Arch, "core", PkgScope::System, "linux");
        let mut cat = Catalog {
            distro_id: "arch".into(),
            packages: vec![Package {
                key: key.clone(),
                version: "6.14.0-1".into(),
                installed_version: Some("6.14.0-1".into()),
                desc: "Linux kernel".into(),
                installed_size: Some(ByteSize(140_000_000)),
                download_size: None,
                installed: true,
                explicit: true,
                orphan: false,
                foreign: false,
                has_update: false,
            }],
            repo_counts: Vec::new(),
        };
        cat.recompute_repo_counts();
        crate::update::update(
            &mut s,
            crate::update::Msg::CatalogLoaded(Box::new(std::sync::Arc::new(cat))),
        );
        (s, key)
    };

    for (w, h) in [(0u16, 0u16), (10, 5), (30, 10)] {
        let (mut s, key) = make_base(IconMode::Unicode);
        s.viewport = (w, h);
        let mut term = Terminal::new(TestBackend::new(w.max(1), h.max(1))).unwrap();
        if w > 0 && h > 0 {
            let modals = vec![
                None,
                Some(ModalState::Help),
                Some(ModalState::DetailOverlay),
                Some(ModalState::Confirm(Box::new(ConfirmModalState {
                    request: TxRequest::default(),
                    plan: TxPlan {
                        to_remove: vec![key.clone()],
                        ..TxPlan::default()
                    },
                    protected_targets: vec![key.clone()],
                    confirm_input: tui_input::Input::new("CONFIRM_EXTRA_LONG_INPUT".into()),
                    scroll_offset: 0,
                    default_interactive: false,
                }))),
                Some(ModalState::Password(Box::new(PasswordModalState {
                    prompt_title: "Auth".into(),
                    error_banner: Some(
                        "Very long authentication failure message returned by PAM.".into(),
                    ),
                    input: crate::state::PasswordBuffer::new(),
                    pending_plan: TxPlan::default(),
                    pending_interactive: false,
                }))),
                Some(ModalState::Exec(Box::new(
                    crate::state::ExecModalState::new("pacman -S x".into(), true),
                ))),
            ];
            for m in modals {
                s.modal = m;
                term.draw(|f| view(&s, f)).unwrap();
            }
        } else {
            let mut zero_buf = Buffer::empty(Rect::new(0, 0, 0, 0));
            let _ = confirm_max_scroll(
                &s,
                &ConfirmModalState {
                    request: TxRequest::default(),
                    plan: TxPlan::default(),
                    protected_targets: vec![key],
                    confirm_input: tui_input::Input::default(),
                    scroll_offset: 0,
                    default_interactive: false,
                },
            );
            let _ = detail_max_scroll(&s);
            render_password_modal(
                &s,
                &PasswordModalState {
                    prompt_title: "Auth".into(),
                    error_banner: None,
                    input: crate::state::PasswordBuffer::new(),
                    pending_plan: TxPlan::default(),
                    pending_interactive: false,
                },
                Rect::new(0, 0, 0, 0),
                &mut zero_buf,
            );
        }
    }
}

#[test]
fn narrow_footer_keeps_help_and_quit_and_truncates_status_notice() {
    use ratatui_core::backend::TestBackend;
    use ratatui_core::terminal::Terminal;
    use rig_core::ThemeId;

    let theme = crate::theme::resolve_theme(&ThemeId::TokyoNight, ColorDepth::Truecolor);
    let icons =
        crate::theme::detect_icon_mode(IconMode::Unicode, Some("xterm-256color"), None, None);
    let mut s = AppState::new("arch", "pacman", theme, ColorDepth::Truecolor, icons, false);
    for w in [64u16, 80, 90] {
        let mut term = Terminal::new(TestBackend::new(w, 20)).unwrap();
        term.draw(|f| view(&s, f)).unwrap();
        let rendered = term.backend().to_string();
        let footer_line = rendered.lines().last().unwrap();
        assert!(footer_line.contains("? help"), "w={w}: {footer_line}");
        assert!(footer_line.contains("q quit"), "w={w}: {footer_line}");
    }
    s.status_notice = Some("A very long status notice that definitely overflows half width".into());
    let mut term = Terminal::new(TestBackend::new(64, 20)).unwrap();
    term.draw(|f| view(&s, f)).unwrap();
    let footer_line = term.backend().to_string();
    let last = footer_line.lines().last().unwrap();
    assert!(last.contains('…'), "expected ellipsis in footer: {last}");
}

#[test]
fn password_modal_80x24_long_error_keeps_footer_and_neutral_copy() {
    use ratatui_core::backend::TestBackend;
    use ratatui_core::terminal::Terminal;
    use rig_core::{ThemeId, TxPlan};

    let theme = crate::theme::resolve_theme(&ThemeId::TokyoNight, ColorDepth::Truecolor);
    let icons =
        crate::theme::detect_icon_mode(IconMode::Unicode, Some("xterm-256color"), None, None);
    let mut s = AppState::new("debian", "apt", theme, ColorDepth::Truecolor, icons, false);
    s.modal = Some(ModalState::Password(Box::new(PasswordModalState {
            prompt_title: "Administrator authentication required".into(),
            error_banner: Some(
                "Authentication failed for this session: please verify your password and try again immediately.".into(),
            ),
            input: crate::state::PasswordBuffer::new(),
            pending_plan: TxPlan::default(),
            pending_interactive: false,
        })));
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term.draw(|f| view(&s, f)).unwrap();
    let rendered = term.backend().to_string();
    assert!(rendered.contains("Enter Submit"), "got:\n{rendered}");
    assert!(rendered.contains("Esc Cancel"), "got:\n{rendered}");
    assert!(!rendered.contains("askpass socket"), "got:\n{rendered}");
}

#[test]
fn selected_row_secondary_text_uses_selection_fg() {
    use ratatui_core::backend::TestBackend;
    use ratatui_core::terminal::Terminal;
    use rig_core::{ByteSize, Catalog, Package, PkgScope, ThemeId};

    let theme = crate::theme::resolve_theme(&ThemeId::TokyoNight, ColorDepth::Truecolor);
    let expected_fg = theme.selection_fg;
    let icons =
        crate::theme::detect_icon_mode(IconMode::Unicode, Some("xterm-256color"), None, None);
    let mut s = AppState::new("arch", "pacman", theme, ColorDepth::Truecolor, icons, false);
    let mut cat = Catalog {
        distro_id: "arch".into(),
        packages: vec![Package {
            key: PkgKey::new(BackendId::Arch, "core", PkgScope::System, "bash"),
            version: "5.3-1".into(),
            installed_version: Some("5.3-1".into()),
            desc: "GNU shell".into(),
            installed_size: Some(ByteSize(1_048_576)),
            download_size: None,
            installed: true,
            explicit: true,
            orphan: false,
            foreign: false,
            has_update: false,
        }],
        repo_counts: Vec::new(),
    };
    cat.recompute_repo_counts();
    crate::update::update(
        &mut s,
        crate::update::Msg::CatalogLoaded(Box::new(std::sync::Arc::new(cat))),
    );

    let mut term = Terminal::new(TestBackend::new(160, 40)).unwrap();
    term.draw(|f| view(&s, f)).unwrap();
    let buf = term.backend().buffer();
    // Find "GNU shell" cell on the selected row and verify fg == selection_fg.
    let mut found_desc = false;
    let mut found_ver = false;
    for y in 0..40u16 {
        let row: String = (0..160u16).map(|x| buf[(x, y)].symbol()).collect();
        if let Some(col) = row.find("GNU shell") {
            assert_eq!(buf[(col as u16, y)].fg, expected_fg);
            found_desc = true;
        }
        if let Some(col) = row.find("5.3-1")
            && row.contains("GNU shell")
        {
            assert_eq!(buf[(col as u16, y)].fg, expected_fg);
            found_ver = true;
        }
    }
    assert!(found_desc && found_ver);
}

#[test]
fn protected_confirm_overflow_badge_shows_arrow_scroll_not_jk() {
    use ratatui_core::backend::TestBackend;
    use ratatui_core::terminal::Terminal;
    use rig_core::{PkgScope, ThemeId, TxPlan, TxRequest};

    let theme = crate::theme::resolve_theme(&ThemeId::TokyoNight, ColorDepth::Truecolor);
    let icons =
        crate::theme::detect_icon_mode(IconMode::Unicode, Some("xterm-256color"), None, None);
    let mut s = AppState::new("arch", "pacman", theme, ColorDepth::Truecolor, icons, false);
    let keys: Vec<PkgKey> = (0..20)
        .map(|i| {
            PkgKey::new(
                BackendId::Arch,
                "core",
                PkgScope::System,
                format!("pkg-{i:02}"),
            )
        })
        .collect();
    s.modal = Some(ModalState::Confirm(Box::new(ConfirmModalState {
        request: TxRequest::default(),
        plan: TxPlan {
            to_remove: keys.clone(),
            ..TxPlan::default()
        },
        protected_targets: vec![keys[0].clone()],
        confirm_input: tui_input::Input::default(),
        scroll_offset: 0,
        default_interactive: false,
    })));
    let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();
    term.draw(|f| view(&s, f)).unwrap();
    let rendered = term.backend().to_string();
    assert!(rendered.contains("↑/↓ scroll"), "got:\n{rendered}");
    assert!(!rendered.contains("j/k scroll"), "got:\n{rendered}");
}

#[test]
fn selected_pane_expands_up_to_12_and_appears_in_tiled_modes() {
    use ratatui_core::backend::TestBackend;
    use ratatui_core::terminal::Terminal;
    use rig_core::{Catalog, Package, PkgDetail, PkgScope, ThemeId};

    let make_state_with_n_marked = |n: usize, tab: Tab| {
        let theme = crate::theme::resolve_theme(&ThemeId::TokyoNight, ColorDepth::Truecolor);
        let icons =
            crate::theme::detect_icon_mode(IconMode::Unicode, Some("xterm-256color"), None, None);
        let mut s = AppState::new(
            "cachyos",
            "pacman",
            theme,
            ColorDepth::Truecolor,
            icons,
            false,
        );
        let packages: Vec<Package> = (0..15)
            .map(|i| Package {
                key: PkgKey::new(
                    BackendId::Arch,
                    "cachyos-extra-v3",
                    PkgScope::System,
                    format!("pkg-{i:02}"),
                ),
                version: "1.0.0-1".into(),
                installed_version: (tab != Tab::Install).then(|| "1.0.0-1".into()),
                desc: String::new().into(),
                installed_size: None,
                download_size: None,
                installed: tab != Tab::Install,
                explicit: tab != Tab::Install,
                orphan: false,
                foreign: false,
                has_update: tab == Tab::Updates,
            })
            .collect();
        let mut cat = Catalog {
            distro_id: "cachyos".into(),
            packages,
            repo_counts: Vec::new(),
        };
        cat.recompute_repo_counts();
        crate::update::update(
            &mut s,
            crate::update::Msg::CatalogLoaded(Box::new(std::sync::Arc::new(cat))),
        );
        s.active_tab = tab;
        s.recompute_chips();
        for i in 0..n {
            s.marked.insert(PkgKey::new(
                BackendId::Arch,
                "cachyos-extra-v3",
                PkgScope::System,
                format!("pkg-{i:02}"),
            ));
        }
        s.insert_detail_cache(
            PkgKey::new(
                BackendId::Arch,
                "cachyos-extra-v3",
                PkgScope::System,
                "pkg-00",
            ),
            PkgDetail {
                description: Some("Fallback detail description".into()),
                ..PkgDetail::default()
            },
        );
        s
    };

    // Wide 160x44 with 12 marked: all 12 visible, zero overflow line, fallback description shown,
    // full [cachyos-extra-v3] repo label visible without truncation, install marker ✚ used.
    let s12 = make_state_with_n_marked(12, Tab::Install);
    let mut term12 = Terminal::new(TestBackend::new(160, 44)).unwrap();
    term12.draw(|f| view(&s12, f)).unwrap();
    let out12 = term12.backend().to_string();
    assert!(out12.contains("Selected to Install"), "got:\n{out12}");
    assert!(
        out12.contains("Fallback detail description"),
        "missing detail description fallback:\n{out12}"
    );
    assert!(
        out12.contains("[cachyos-extra-v3]"),
        "repo badge truncated on wide screen:\n{out12}"
    );
    assert!(out12.contains("✚ cachyos-extra-v3/pkg-11"), "got:\n{out12}");
    assert!(
        !out12.contains("more — Enter"),
        "unexpected overflow:\n{out12}"
    );

    // Wide 160x44 with 15 marked: 12 visible + (+3 more — Enter to review plan).
    let s15 = make_state_with_n_marked(15, Tab::Install);
    let mut term15 = Terminal::new(TestBackend::new(160, 44)).unwrap();
    term15.draw(|f| view(&s15, f)).unwrap();
    let out15 = term15.backend().to_string();
    assert!(out15.contains("✚ cachyos-extra-v3/pkg-11"), "got:\n{out15}");
    assert!(
        out15.contains("(+3 more — Enter to review plan)"),
        "got:\n{out15}"
    );

    // Medium/tiled 90x42 with 9 marked Remove tab: bottom row splits side-by-side into
    // Package Info (left) + Selected to Remove (right) with all 9 & ✗ marker + [c] clear.
    let s_rm = make_state_with_n_marked(9, Tab::Remove);
    let layout_rm = LayoutRects::compute(&s_rm, Rect::new(0, 0, 90, 42));
    assert!(layout_rm.selected_area.height > 0);
    assert_eq!(layout_rm.detail_area.y, layout_rm.selected_area.y);
    assert!(layout_rm.selected_area.x >= layout_rm.detail_area.x + layout_rm.detail_area.width);
    let mut term_rm = Terminal::new(TestBackend::new(90, 42)).unwrap();
    term_rm.draw(|f| view(&s_rm, f)).unwrap();
    let out_rm = term_rm.backend().to_string();
    assert!(out_rm.contains("Selected to Remove"), "got:\n{out_rm}");
    assert!(
        out_rm.contains("✗ cachyos-extra-v3/pkg-08"),
        "got:\n{out_rm}"
    );
    assert!(out_rm.contains("[c] clear"), "got:\n{out_rm}");
    assert!(!out_rm.contains("more — Enter"), "got:\n{out_rm}");

    // Pressing `c` clears all selected packages and updates status notice.
    let mut s_clear = make_state_with_n_marked(5, Tab::Install);
    crate::update::update(
        &mut s_clear,
        crate::update::Msg::Key(rig_core::KeyEvent::ch('c')),
    );
    assert!(s_clear.marked.is_empty());
    assert_eq!(
        s_clear.status_notice.as_deref(),
        Some("Cleared 5 selected packages.")
    );

    // Updates tab marked uses ⇑ marker.
    let s_up = make_state_with_n_marked(1, Tab::Updates);
    let mut term_up = Terminal::new(TestBackend::new(120, 40)).unwrap();
    term_up.draw(|f| view(&s_up, f)).unwrap();
    let out_up = term_up.backend().to_string();
    assert!(out_up.contains("Selected to Upgrade"), "got:\n{out_up}");
    assert!(
        out_up.contains("⇑ cachyos-extra-v3/pkg-00"),
        "got:\n{out_up}"
    );
}

proptest::proptest! {
    #[test]
    fn prop_pad_trunc_and_pad_left_never_exceed_target_width(
        s in "\\PC{0,40}",
        w in 0usize..30,
    ) {
        let t = pad_trunc(&s, w);
        proptest::prop_assert!(t.width() <= w || (w == 0 && t.is_empty()));
        let l = pad_left(&s, w);
        proptest::prop_assert!(l.width() <= w || (w == 0 && l.is_empty()));
    }

    #[test]
    fn prop_slice_input_around_cursor_stays_within_budget(
        s in "\\PC{0,30}",
        cur in 0usize..40,
        avail in 0usize..24,
    ) {
        let (before, after) = slice_input_around_cursor(&s, cur, avail);
        proptest::prop_assert!(before.width() + after.width() <= avail);
    }
}
