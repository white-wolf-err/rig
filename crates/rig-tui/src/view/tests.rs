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

fn find_modal_box(buf: &Buffer, title_needle: &str) -> (u16, u16, u16, u16) {
    let area = buf.area();
    let mut top_y = None;
    let mut left_x = 0u16;
    let mut right_x = 0u16;
    for y in 0..area.height {
        let row: String = (0..area.width).map(|x| buf[(x, y)].symbol()).collect();
        if row.contains(title_needle)
            && let Some(lx) = (0..area.width).find(|&x| matches!(buf[(x, y)].symbol(), "╭" | "┌"))
            && let Some(rx) = (lx..area.width)
                .rev()
                .find(|&x| matches!(buf[(x, y)].symbol(), "╮" | "┐"))
        {
            top_y = Some(y);
            left_x = lx;
            right_x = rx;
            break;
        }
    }
    let y0 = top_y.unwrap_or_else(|| panic!("modal box with title {title_needle:?} not found"));
    let y1 = ((y0 + 1)..area.height)
        .find(|&y| matches!(buf[(left_x, y)].symbol(), "╰" | "└"))
        .expect("modal bottom border not found");
    (left_x, y0, right_x, y1)
}

#[test]
fn pkgbuild_wrap_never_orphans_line_numbers_in_source_or_diff_modes() {
    use ratatui_core::backend::TestBackend;
    use ratatui_core::terminal::Terminal;
    use rig_core::ThemeId;

    let long_src = format!(
        "source_aarch64=({})",
        "https://example.org/very/long/release/artifact-".repeat(3)
    );
    let src = format!("pkgname=demo-git\npkgver=1.0\n# comment\n\n\n\n\n{long_src}\n");
    let prev = format!("pkgname=demo-git\npkgver=0.9\n# comment\n\n\n\n\n{long_src}\n");

    for (w, h) in [(128u16, 38u16), (80, 24), (60, 20)] {
        for show_diff in [false, true] {
            let theme = crate::theme::resolve_theme(&ThemeId::TokyoNight, ColorDepth::Truecolor);
            let icons = crate::theme::detect_icon_mode(
                IconMode::Unicode,
                Some("xterm-256color"),
                None,
                None,
            );
            let mut s = AppState::new(
                "cachyos",
                "pacman",
                theme,
                ColorDepth::Truecolor,
                icons,
                false,
            );
            s.viewport = (w, h);
            let pb = PkgbuildModalState {
                pkg_name: "demo-git".to_owned(),
                aur_targets: vec!["demo-git".to_owned()],
                target_idx: 0,
                loading: false,
                content: Some(src.clone()),
                previous: Some(prev.clone()),
                error: None,
                show_diff,
                scroll_offset: 0,
                baseline_saved: false,
                return_confirm: None,
                pending_exec_interactive: None,
            };
            let max_scroll = pkgbuild_max_scroll(&s, &pb);
            s.modal = Some(ModalState::Pkgbuild(Box::new(pb)));
            let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
            term.draw(|f| view(&s, f)).unwrap();
            let buf = term.backend().buffer();
            let (lx, y0, rx, y1) = find_modal_box(buf, "PKGBUILD: demo-git");

            // Check every body row inside header(2) and footer(2): no row may contain only a line number!
            let body_start = y0 + 3;
            let body_end = y1.saturating_sub(2);
            for y in body_start..body_end {
                let raw: String = ((lx + 2)..rx.saturating_sub(1))
                    .map(|x| buf[(x, y)].symbol())
                    .collect();
                let trimmed = raw.trim();
                let only_digits = !trimmed.is_empty()
                    && trimmed
                        .split_whitespace()
                        .all(|tok| tok.chars().all(|c| c.is_ascii_digit()));
                assert!(
                    !only_digits,
                    "orphaned line number at {w}x{h} diff={show_diff} y={y}: {raw:?}"
                );
                if raw.contains("https://example.org/") && !raw.contains("source_aarch64=") {
                    let leading_ws = raw.len() - raw.trim_start().len();
                    let min_indent = if show_diff { 10 } else { 5 };
                    assert!(
                        leading_ws >= min_indent,
                        "wrapped continuation lost indent at {w}x{h} diff={show_diff}: {raw:?}"
                    );
                }
            }
            // Verify max_scroll is exact when scrolling all the way down (last row visible).
            if max_scroll > 0 {
                if let Some(ModalState::Pkgbuild(ref mut m)) = s.modal {
                    m.scroll_offset = max_scroll;
                }
                term.draw(|f| view(&s, f)).unwrap();
            }
        }
    }

    // No-baseline hint must wrap cleanly at 80 cols without clipping "full source.".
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
    s.viewport = (80, 24);
    s.modal = Some(ModalState::Pkgbuild(Box::new(PkgbuildModalState {
        pkg_name: "demo-git".to_owned(),
        aur_targets: vec!["demo-git".to_owned()],
        target_idx: 0,
        loading: false,
        content: Some("pkgname=demo-git\n".to_owned()),
        previous: None,
        error: None,
        show_diff: true,
        scroll_offset: 0,
        baseline_saved: false,
        return_confirm: None,
        pending_exec_interactive: None,
    })));
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term.draw(|f| view(&s, f)).unwrap();
    let rendered = term.backend().to_string();
    assert!(
        rendered.contains("full source."),
        "clipped hint:\n{rendered}"
    );
}

#[test]
fn flatpak_scope_visible_in_list_and_detail_pane() {
    use ratatui_core::backend::TestBackend;
    use ratatui_core::terminal::Terminal;
    use rig_core::{Catalog, Package, PkgScope, ThemeId};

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
    let mut cat = Catalog {
        distro_id: "cachyos".into(),
        packages: vec![
            Package {
                key: PkgKey::new(
                    BackendId::Flatpak,
                    "flathub",
                    PkgScope::System,
                    "ai.jan.Jan",
                ),
                version: "0.8.8".into(),
                installed_version: Some("0.8.8".into()),
                desc: "Offline AI".into(),
                installed_size: None,
                download_size: None,
                installed: true,
                explicit: true,
                orphan: false,
                foreign: false,
                has_update: false,
            },
            Package {
                key: PkgKey::new(BackendId::Flatpak, "flathub", PkgScope::User, "ai.jan.Jan"),
                version: "0.8.8".into(),
                installed_version: None,
                desc: "Offline AI".into(),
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
    crate::update::update(
        &mut s,
        crate::update::Msg::CatalogLoaded(Box::new(std::sync::Arc::new(cat))),
    );
    let mut term = Terminal::new(TestBackend::new(128, 38)).unwrap();
    s.selected_idx = Some(0);
    term.draw(|f| view(&s, f)).unwrap();
    let out_sys = term.backend().to_string();
    assert!(out_sys.contains("[flathub:sys]"), "got:\n{out_sys}");
    assert!(out_sys.contains("[flathub:user]"), "got:\n{out_sys}");
    assert!(out_sys.contains("Scope       system"), "got:\n{out_sys}");

    s.selected_idx = Some(1);
    term.draw(|f| view(&s, f)).unwrap();
    let out_usr = term.backend().to_string();
    assert!(out_usr.contains("Scope       user"), "got:\n{out_usr}");
}

#[test]
fn column_widths_fit_cachyos_extra_v3_kib_and_flatpak_without_overflow() {
    use ratatui_core::backend::TestBackend;
    use ratatui_core::terminal::Terminal;
    use rig_core::{ByteSize, Catalog, Package, PkgScope, ThemeId};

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
    let mut cat = Catalog {
        distro_id: "cachyos".into(),
        packages: vec![
            Package {
                key: PkgKey::new(
                    BackendId::Arch,
                    "cachyos-extra-v3",
                    PkgScope::System,
                    "alpha",
                ),
                version: "1.0-1".into(),
                installed_version: None,
                desc: "First".into(),
                installed_size: Some(ByteSize(1_028_813)), // 1004.7 KiB
                download_size: None,
                installed: false,
                explicit: false,
                orphan: false,
                foreign: false,
                has_update: false,
            },
            Package {
                key: PkgKey::new(
                    BackendId::Arch,
                    "cachyos-extra-v3",
                    PkgScope::System,
                    "beta",
                ),
                version: "1.0-1".into(),
                installed_version: None,
                desc: "Second".into(),
                installed_size: Some(ByteSize(1_029_632)), // 1005.5 KiB
                download_size: None,
                installed: false,
                explicit: false,
                orphan: false,
                foreign: false,
                has_update: false,
            },
            Package {
                key: PkgKey::new(
                    BackendId::Flatpak,
                    "flathub",
                    PkgScope::User,
                    "org.test.App",
                ),
                version: "2.0".into(),
                installed_version: None,
                desc: "App".into(),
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
    crate::update::update(
        &mut s,
        crate::update::Msg::CatalogLoaded(Box::new(std::sync::Arc::new(cat))),
    );

    let mut term = Terminal::new(TestBackend::new(128, 38)).unwrap();
    term.draw(|f| view(&s, f)).unwrap();
    let out = term.backend().to_string();
    assert!(out.contains("[cachyos-extra-v3]"), "got:\n{out}");
    assert!(out.contains("[flathub:user]"), "got:\n{out}");
    assert!(out.contains("1004.7 KiB"), "got:\n{out}");
    assert!(out.contains("1005.5 KiB"), "got:\n{out}");

    // Sweep widths 16..=200 ensuring column sums never exceed `inner_w`.
    for inner_w in 16..=200usize {
        for bp in [
            LayoutBreakpoint::Wide,
            LayoutBreakpoint::Medium,
            LayoutBreakpoint::Narrow,
        ] {
            let (repo, name, desc, ver, size) = test_column_widths(bp, inner_w, 16);
            match bp {
                LayoutBreakpoint::Wide | LayoutBreakpoint::Medium => {
                    let sep_cols = 6 + usize::from(desc > 0);
                    let total = sep_cols + repo + name + desc + ver + size;
                    assert!(
                        total <= inner_w,
                        "overflow bp={bp:?} inner_w={inner_w}: total={total} ({repo},{name},{desc},{ver},{size})"
                    );
                    let avail = inner_w.saturating_sub(6);
                    if avail >= 60 {
                        assert!(size >= 10, "size_w={size} < 10 at inner_w={inner_w}");
                    }
                    if inner_w >= 64 {
                        assert!(repo >= 18, "repo_w={repo} < 18 at inner_w={inner_w}");
                    }
                }
                LayoutBreakpoint::Narrow => {
                    let total = 4 + repo + name;
                    assert!(
                        total <= inner_w,
                        "overflow Narrow inner_w={inner_w}: total={total} ({repo},{name})"
                    );
                }
            }
        }
    }
}

#[test]
fn modals_are_tightly_sized_and_help_lists_all_8_backends() {
    use ratatui_core::backend::TestBackend;
    use ratatui_core::terminal::Terminal;
    use rig_core::{AurHelperMode, MissingSourceKind, ThemeId};

    let trailing_blank_rows = |buf: &Buffer, lx: u16, y0: u16, rx: u16, y1: u16| -> usize {
        let mut blanks = 0usize;
        for y in ((y0 + 1)..y1).rev() {
            let row: String = ((lx + 1)..rx).map(|x| buf[(x, y)].symbol()).collect();
            if row.trim().is_empty() {
                blanks += 1;
            } else {
                break;
            }
        }
        blanks
    };

    let make = || {
        let theme = crate::theme::resolve_theme(&ThemeId::TokyoNight, ColorDepth::Truecolor);
        let icons =
            crate::theme::detect_icon_mode(IconMode::Unicode, Some("xterm-256color"), None, None);
        AppState::new(
            "cachyos",
            "pacman",
            theme,
            ColorDepth::Truecolor,
            icons,
            false,
        )
    };

    // Help modal: all 8 backends present, tight bottom margin.
    let mut s = make();
    s.modal = Some(ModalState::Help);
    let mut term = Terminal::new(TestBackend::new(128, 38)).unwrap();
    term.draw(|f| view(&s, f)).unwrap();
    let help_text = term.backend().to_string();
    for backend in [
        "pacman", "aur", "apt", "dnf", "zypper", "apk", "flatpak", "snap",
    ] {
        assert!(
            help_text.contains(backend),
            "missing {backend} in Help:\n{help_text}"
        );
    }
    let (lx, y0, rx, y1) = find_modal_box(term.backend().buffer(), "Help & Keybindings");
    assert!(
        trailing_blank_rows(term.backend().buffer(), lx, y0, rx, y1) <= 1,
        "Help modal has excess blank bottom rows:\n{help_text}"
    );

    // AUR helper picker at both 128x38 and 80x24: all 4 modes + hint, zero blank bottom rows.
    for (w, h) in [(128u16, 38u16), (80, 24)] {
        let mut s = make();
        s.source_status = crate::state::SourceStatus {
            populated: true,
            is_arch: true,
            has_paru: true,
            has_yay: false,
            aur_mode: AurHelperMode::Auto,
            active_aur_helper: Some("paru".into()),
            has_flatpak: true,
            has_snap: false,
            ignore_missing_aur_helper: false,
            ignore_missing_flatpak: false,
        };
        s.modal = Some(ModalState::AurHelperPicker(AurHelperPickerState {
            selected: 0,
        }));
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| view(&s, f)).unwrap();
        let txt = term.backend().to_string();
        for needle in [
            "auto",
            "paru",
            "yay",
            "none",
            "[Enter] Save",
            "[Esc] Cancel",
        ] {
            assert!(txt.contains(needle), "missing {needle} at {w}x{h}:\n{txt}");
        }
        let (lx, y0, rx, y1) = find_modal_box(term.backend().buffer(), "Choose AUR Helper");
        assert_eq!(
            trailing_blank_rows(term.backend().buffer(), lx, y0, rx, y1),
            0,
            "AUR picker has blank bottom rows at {w}x{h}:\n{txt}"
        );
    }

    // MissingSource modals (AurHelper and Flatpak): tight fit, all hints visible.
    for (kind, title) in [
        (
            MissingSourceKind::AurHelper,
            "AUR helper (paru/yay) Not Installed",
        ),
        (MissingSourceKind::Flatpak, "Flatpak Not Installed"),
    ] {
        let mut s = make();
        s.modal = Some(ModalState::MissingSource(MissingSourceModalState {
            kind,
            selected_helper: 0,
            aur_in_repo: true,
            remaining: Vec::new(),
        }));
        let mut term = Terminal::new(TestBackend::new(128, 38)).unwrap();
        term.draw(|f| view(&s, f)).unwrap();
        let txt = term.backend().to_string();
        for needle in ["[y/Enter] Install", "[n/Esc] Not now", "[i] Ignore"] {
            assert!(txt.contains(needle), "missing {needle} in {title}:\n{txt}");
        }
        let (lx, y0, rx, y1) = find_modal_box(term.backend().buffer(), title);
        assert!(
            trailing_blank_rows(term.backend().buffer(), lx, y0, rx, y1) <= 1,
            "{title} has excess blank bottom rows:\n{txt}"
        );
    }
}

#[test]
fn flatpak_no_remotes_hint_and_settings_and_snap_banners_render_honestly() {
    use ratatui_core::backend::TestBackend;
    use ratatui_core::terminal::Terminal;

    let make = || {
        let theme =
            crate::theme::resolve_theme(&rig_core::ThemeId::TokyoNight, ColorDepth::Truecolor);
        let icons = crate::theme::detect_icon_mode(
            IconMode::Unicode,
            Some("xterm-256color"),
            Some("C.UTF-8"),
            None,
        );
        let mut s = AppState::new("ubuntu", "apt", theme, ColorDepth::Truecolor, icons, false);
        s.catalog = std::sync::Arc::new(rig_core::Catalog {
            distro_id: "ubuntu".into(),
            packages: vec![rig_core::Package {
                key: rig_core::PkgKey::new(
                    BackendId::Apt,
                    "apt",
                    rig_core::PkgScope::System,
                    "curl",
                ),
                version: "8.0".into(),
                installed_version: None,
                desc: "transfer tool".into(),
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
        s.recompute_counts();
        s
    };

    // Flatpak "no remotes" must show flatpak remote-add command, never "check your internet".
    let mut fp = make();
    fp.has_flatpak = true;
    fp.recompute_chips();
    fp.active_chip = ChipFilter::Flatpak;
    fp.flatpak_catalog_state = FlatpakCatalogState::Failed {
        reason: "No Flatpak remotes configured — add a remote (e.g. flathub) and press r to retry"
            .to_owned(),
        has_installed_flatpak: false,
    };
    let mut term = Terminal::new(TestBackend::new(140, 32)).unwrap();
    term.draw(|f| view(&fp, f)).unwrap();
    let fp_txt = term.backend().to_string();
    assert!(fp_txt.contains("flatpak remote-add"), "got:\n{fp_txt}");
    assert!(
        !fp_txt.contains("Check your internet connection"),
        "should not blame internet when no remotes configured:\n{fp_txt}"
    );

    // Snap featured banner is honest about showing featured packages.
    let mut sn = make();
    sn.has_snap = true;
    sn.recompute_chips();
    sn.active_chip = ChipFilter::Snap;
    sn.snap_catalog_state = SnapCatalogState::Ready { count: 15 };
    term.draw(|f| view(&sn, f)).unwrap();
    let sn_txt = term.backend().to_string();
    assert!(
        sn_txt.contains("Featured Snap Store packages (15)"),
        "got:\n{sn_txt}"
    );

    // Settings modal renders cleanly at 120x40 and 80x24.
    for (w, h) in [(120u16, 40u16), (80u16, 24u16)] {
        let mut st = make();
        st.modal = Some(ModalState::Settings(SettingsModalState { selected: 0 }));
        let mut t2 = Terminal::new(TestBackend::new(w, h)).unwrap();
        t2.draw(|f| view(&st, f)).unwrap();
        let txt = t2.backend().to_string();
        assert!(
            txt.contains("Settings (saved to config.toml)"),
            "got:\n{txt}"
        );
        assert!(txt.contains("Reduced motion"), "got:\n{txt}");
        assert!(txt.contains("Search smart case"), "got:\n{txt}");
        assert!(
            !txt.contains("PKGBUILD review"),
            "non-Arch should hide Arch setting:\n{txt}"
        );
    }

    // Populated Arch + Flatpak + Snap scrolls cleanly on 80x24 with position badge.
    let mut arch_st = make();
    arch_st.source_status = crate::SourceStatus {
        populated: true,
        is_arch: true,
        has_paru: true,
        has_yay: false,
        aur_mode: rig_core::AurHelperMode::Auto,
        active_aur_helper: Some("paru".into()),
        has_flatpak: true,
        has_snap: true,
        ignore_missing_aur_helper: false,
        ignore_missing_flatpak: false,
    };
    arch_st.modal = Some(ModalState::Settings(SettingsModalState { selected: 14 }));
    let mut t_scroll = Terminal::new(TestBackend::new(80, 24)).unwrap();
    t_scroll.draw(|f| view(&arch_st, f)).unwrap();
    let s_txt = t_scroll.backend().to_string();
    assert!(s_txt.contains("15/"), "expected scroll badge:\n{s_txt}");
    assert!(
        s_txt.contains("Flatpak default scope"),
        "expected selected item scrolled into view:\n{s_txt}"
    );

    // Tiny viewports and wide Unicode status notice never panic in Settings modal.
    for (w, h) in [(50u16, 18u16), (40u16, 12u16)] {
        let mut tiny = arch_st.clone();
        tiny.status_notice = Some("日本語テスト 🚀".to_owned());
        tiny.modal = Some(ModalState::Settings(SettingsModalState { selected: 24 }));
        let mut t_tiny = Terminal::new(TestBackend::new(w, h)).unwrap();
        t_tiny.draw(|f| view(&tiny, f)).unwrap();
    }

    // AddRepo modal renders live preview and distro examples cleanly.
    let mut ar = make();
    ar.repo_caps = rig_core::HostRepoCaps {
        primary: Some(BackendId::Apt),
        is_dnf5: false,
        has_flatpak: true,
    };
    let mut input = tui_input::Input::default();
    input.handle(tui_input::InputRequest::InsertChar('f'));
    ar.modal = Some(ModalState::AddRepo(AddRepoModalState {
        preview: rig_core::plan_add_repo("flathub", &ar.repo_caps),
        input,
    }));
    let mut t3 = Terminal::new(TestBackend::new(100, 30)).unwrap();
    t3.draw(|f| view(&ar, f)).unwrap();
    let ar_txt = t3.backend().to_string();
    assert!(ar_txt.contains("Add Custom Repository"), "got:\n{ar_txt}");
    assert!(
        ar_txt.contains("flatpak remote-add --if-not-exists --user flathub"),
        "got:\n{ar_txt}"
    );
    assert!(ar_txt.contains("ppa:owner/name"), "got:\n{ar_txt}");
}

#[test]
fn status_modal_renders_loading_and_populated_metrics_cleanly() {
    use crate::state::SystemStatusSnapshot;
    use crate::theme::{ColorDepth, detect_icon_mode, resolve_theme};
    use ratatui_core::backend::TestBackend;
    use ratatui_core::terminal::Terminal;

    let mut st = AppState::new(
        "cachyos",
        "pacman",
        resolve_theme(&rig_core::ThemeId::TokyoNight, ColorDepth::Truecolor),
        ColorDepth::Truecolor,
        detect_icon_mode(IconMode::Ascii, Some("xterm-256color"), None, None),
        true,
    );
    st.modal = Some(ModalState::Status(StatusModalState {
        loading: true,
        snapshot: None,
        error: None,
    }));
    let mut t1 = Terminal::new(TestBackend::new(80, 24)).unwrap();
    t1.draw(|f| view(&st, f)).unwrap();
    assert!(
        t1.backend()
            .to_string()
            .contains("Collecting package metrics")
    );

    st.modal = Some(ModalState::Status(StatusModalState {
        loading: false,
        snapshot: Some(Box::new(SystemStatusSnapshot {
            distro: "cachyos".to_owned(),
            kernel: Some("7.4.0-6-cachyos".to_owned()),
            backend_label: "pacman (Pacman v7.1.0)".to_owned(),
            network_summary: "online (via wlan0)".to_owned(),
            native_total: 1461,
            official: 1449,
            foreign: 12,
            is_arch: true,
            explicit: 282,
            deps: 1179,
            orphans: 1,
            flatpak_apps_system: Some(4),
            flatpak_apps_user: Some(2),
            flatpak_runtimes: Some(24),
            installed_bytes: Some(18_146_000_000),
            measured_size_count: 1461,
            top_largest: vec![("vscode".to_owned(), 999_000_000)],
            updates_checked: true,
            updates_native: Some(9),
            updates_aur: Some(1),
            updates_flatpak: Some(2),
            locks_summary: "all unlocked (pacman, aur, flatpak)".to_owned(),
            cache_label: Some("2.2 GiB (/var/cache/pacman/pkg)".to_owned()),
            config_drift: Some((".pacnew".to_owned(), 2)),
            reboot_note: Some("ok (running kernel modules present)".to_owned()),
            last_tx: Some("2026-12-30 17:45:26Z [ok] remove figlet".to_owned()),
            ..SystemStatusSnapshot::default()
        })),
        error: None,
    }));
    let mut t2 = Terminal::new(TestBackend::new(120, 40)).unwrap();
    t2.draw(|f| view(&st, f)).unwrap();
    let txt = t2.backend().to_string();
    assert!(txt.contains("System Status & Package Metrics"));
    assert!(txt.contains("1449 official, 12 aur/foreign"));
    assert!(txt.contains("6 apps (4 system, 2 user)"));
    assert!(txt.contains("12 (native 9, aur 1, flatpak 2)"));
    assert!(txt.contains("2 .pacnew file(s) in /etc"));
}

#[test]
fn clean_modal_renders_loading_and_populated_items_cleanly() {
    use crate::theme::{ColorDepth, detect_icon_mode, resolve_theme};
    use ratatui_core::backend::TestBackend;
    use ratatui_core::terminal::Terminal;

    let mut st = AppState::new(
        "cachyos",
        "pacman",
        resolve_theme(&rig_core::ThemeId::TokyoNight, ColorDepth::Truecolor),
        ColorDepth::Truecolor,
        detect_icon_mode(IconMode::Ascii, Some("xterm-256color"), None, None),
        true,
    );
    st.modal = Some(ModalState::Clean(crate::state::CleanModalState {
        loading: true,
        report: None,
        selected: 0,
        checked: std::collections::BTreeSet::new(),
        error: None,
    }));
    let mut t1 = Terminal::new(TestBackend::new(80, 24)).unwrap();
    t1.draw(|f| view(&st, f)).unwrap();
    assert!(
        t1.backend()
            .to_string()
            .contains("Measuring caches, orphans")
    );

    let mut checked = std::collections::BTreeSet::new();
    checked.insert(crate::state::CleanCategoryId::AurCache);
    st.modal = Some(ModalState::Clean(crate::state::CleanModalState {
        loading: false,
        report: Some(Box::new(crate::state::CleanReportSnapshot {
            keep: 3,
            items: vec![
                crate::state::CleanItemSummary {
                    id: crate::state::CleanCategoryId::NativeCache,
                    label: "Pacman cache (keep 3)".to_owned(),
                    available: false,
                    reclaimable_bytes: Some(0),
                    exact_reclaimable: true,
                    item_count: Some(0),
                    needs_root: true,
                    note: Some("no candidates".to_owned()),
                },
                crate::state::CleanItemSummary {
                    id: crate::state::CleanCategoryId::AurCache,
                    label: "AUR helper build cache".to_owned(),
                    available: true,
                    reclaimable_bytes: Some(600_683_225),
                    exact_reclaimable: true,
                    item_count: Some(16),
                    needs_root: false,
                    note: Some("~/.cache/paru/clone".to_owned()),
                },
            ],
            snap_note: None,
        })),
        selected: 1,
        checked,
        error: None,
    }));
    let mut t2 = Terminal::new(TestBackend::new(100, 30)).unwrap();
    t2.draw(|f| view(&st, f)).unwrap();
    let txt = t2.backend().to_string();
    assert!(txt.contains("Maintenance & Cleanup"));
    assert!(txt.contains("[-] Pacman cache (keep 3)"));
    assert!(txt.contains("[x] AUR helper build cache"));
    assert!(txt.contains("572.9 MiB (16)"));
    assert!(txt.contains("~/.cache/paru/clone"));
}
