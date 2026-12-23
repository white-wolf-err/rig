use super::*;

pub(super) fn compute_list_scroll_start(total: usize, selected: usize, rows_avail: usize) -> usize {
    if rows_avail == 0 || total == 0 {
        return 0;
    }
    let base = if selected >= rows_avail {
        selected + 1 - rows_avail
    } else {
        0
    };
    base.min(total.saturating_sub(rows_avail))
}

pub(super) fn render_body_with_layout(state: &AppState, layout: &LayoutRects, buf: &mut Buffer) {
    render_package_list(state, layout.breakpoint, layout.list_area, buf);
    if layout.detail_area.width > 0 && layout.detail_area.height > 0 {
        render_detail_pane(state, layout.detail_area, buf, false);
    }
    if layout.selected_area.width > 0 && layout.selected_area.height > 0 {
        render_selected_packages_pane(state, layout.selected_area, buf);
    }
}

const MAX_VISIBLE_SELECTED_PKGS: usize = 12;

pub(super) fn desired_selected_pane_height(marked_count: usize) -> u16 {
    let visible = marked_count.min(MAX_VISIBLE_SELECTED_PKGS);
    let overflow = usize::from(marked_count > MAX_VISIBLE_SELECTED_PKGS);
    (visible + overflow + 2) as u16
}

pub(super) fn compute_wide_selected_height(marked_count: usize, container_h: u16) -> u16 {
    if marked_count == 0 {
        return if container_h < 22 { 5 } else { 7 };
    }
    let desired = desired_selected_pane_height(marked_count);
    let min_detail_h = if container_h >= 26 { 10 } else { 7 };
    let max_sel_h = container_h.saturating_sub(min_detail_h).max(4);
    desired.min(max_sel_h)
}

fn marked_action_marker(state: &AppState) -> (&'static str, Color) {
    let t = &state.theme;
    let ascii = is_ascii(state);
    match state.active_tab {
        Tab::Install => (if ascii { "*" } else { "✚" }, t.success),
        Tab::Remove => (if ascii { "x" } else { "✗" }, t.danger),
        Tab::Updates => (if ascii { "!" } else { "⇑" }, t.warning),
    }
}

fn pkg_status_marker(
    state: &AppState,
    pkg: &Package,
    is_marked: bool,
) -> (&'static str, Color, Modifier) {
    let t = &state.theme;
    let ascii = is_ascii(state);
    if is_marked {
        let (glyph, color) = marked_action_marker(state);
        (glyph, color, Modifier::BOLD)
    } else if pkg.has_update {
        (state.icons.upgradable, t.warning, Modifier::empty())
    } else if pkg.installed {
        (if ascii { "+" } else { "●" }, t.success, Modifier::empty())
    } else {
        (" ", t.text_muted, Modifier::empty())
    }
}

fn render_selected_packages_pane(state: &AppState, area: Rect, buf: &mut Buffer) {
    let t = &state.theme;
    let (sel_glyph, sel_color) = marked_action_marker(state);
    let title_text = if state.marked.is_empty() {
        " Selected Packages "
    } else {
        match state.active_tab {
            Tab::Install => " Selected to Install ",
            Tab::Remove => " Selected to Remove ",
            Tab::Updates => " Selected to Upgrade ",
        }
    };
    let title_color = if state.marked.is_empty() {
        t.text_muted
    } else {
        sel_color
    };
    let border_style = if state.active_tab == Tab::Remove && !state.marked.is_empty() {
        Style::default().fg(t.danger)
    } else {
        t.border_style(false)
    };
    let right_badge = if state.marked.is_empty() {
        " empty ".to_owned()
    } else {
        match state.queue_size_cache {
            Some(sz) => format!(
                " {} {} {} ",
                state.marked.len(),
                sep_dot(state),
                format_bytes_iec(sz)
            ),
            None => format!(" {} ", state.marked.len()),
        }
    };
    let mut block = Block::default()
        .title(Span::styled(
            title_text,
            Style::default()
                .fg(title_color)
                .add_modifier(Modifier::BOLD),
        ))
        .title(
            Line::from(Span::styled(
                right_badge,
                Style::default().fg(if state.marked.is_empty() {
                    t.text_muted
                } else {
                    t.info
                }),
            ))
            .right_aligned(),
        )
        .borders(Borders::ALL)
        .border_type(border_type(state))
        .border_style(border_style)
        .style(t.bg_style())
        .padding(Padding::horizontal(1));
    if !state.marked.is_empty() && area.width >= 18 {
        let clear_key = if state.keymap.has_override(Action::ClearMarks) {
            state
                .keymap
                .label_for_action(Action::ClearMarks)
                .unwrap_or("c")
        } else {
            "c"
        };
        block = block.title_bottom(
            Line::from(vec![
                Span::styled(format!(" [{clear_key}] "), t.keycap_style(false)),
                Span::styled("clear ", t.muted_style()),
            ])
            .right_aligned(),
        );
    }
    let inner = block.inner(area);
    block.render(area, buf);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let lines = if state.marked.is_empty() {
        vec![
            Line::from(Span::styled("No packages selected.", t.muted_style())),
            Line::from(vec![
                Span::styled("[Space]", t.keycap_style(false)),
                Span::styled(" select   ", t.muted_style()),
                Span::styled("[u]", t.keycap_style(false)),
                Span::styled(" sys-update", t.muted_style()),
            ]),
        ]
    } else {
        let max_rows = usize::from(inner.height);
        let max_w = usize::from(inner.width);
        let overflow_needed =
            state.marked.len() > max_rows || state.marked.len() > MAX_VISIBLE_SELECTED_PKGS;
        let show_n = max_rows
            .min(MAX_VISIBLE_SELECTED_PKGS)
            .saturating_sub(usize::from(
                overflow_needed && max_rows <= MAX_VISIBLE_SELECTED_PKGS,
            ));
        let mut out = Vec::with_capacity(max_rows);
        let ascii = is_ascii(state);
        for key in state.marked.iter().take(show_n) {
            let prefix_w = sel_glyph.width() + 1;
            let repo_part = format!("{}/", key.repo);
            let full_w = prefix_w + repo_part.width() + key.name.width();
            if full_w <= max_w {
                out.push(Line::from(vec![
                    Span::styled(
                        format!("{sel_glyph} "),
                        Style::default().fg(sel_color).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(repo_part, t.repo_badge_style(&key.repo)),
                    Span::styled(
                        key.name.as_str(),
                        Style::default().fg(t.text).add_modifier(Modifier::BOLD),
                    ),
                ]));
            } else {
                let avail = max_w.saturating_sub(prefix_w);
                let repo_w = repo_part.width();
                if repo_w < avail.saturating_sub(3) {
                    let name_clipped = pad_trunc_mode(key.name.as_str(), avail - repo_w, ascii);
                    out.push(Line::from(vec![
                        Span::styled(
                            format!("{sel_glyph} "),
                            Style::default().fg(sel_color).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(repo_part, t.repo_badge_style(&key.repo)),
                        Span::styled(
                            name_clipped.trim_end().to_owned(),
                            Style::default().fg(t.text).add_modifier(Modifier::BOLD),
                        ),
                    ]));
                } else {
                    let combined = format!("{repo_part}{}", key.name);
                    let clipped = pad_trunc_mode(&combined, avail, ascii);
                    out.push(Line::from(vec![
                        Span::styled(
                            format!("{sel_glyph} "),
                            Style::default().fg(sel_color).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            clipped.trim_end().to_owned(),
                            Style::default().fg(t.text).add_modifier(Modifier::BOLD),
                        ),
                    ]));
                }
            }
        }
        if state.marked.len() > out.len() {
            let overflow_txt = format!(
                "(+{} more {} Enter to review plan)",
                state.marked.len() - out.len(),
                em_dash(state)
            );
            let shown = if overflow_txt.width() > max_w {
                format!("(+{} more)", state.marked.len() - out.len())
            } else {
                overflow_txt
            };
            out.push(Line::from(Span::styled(shown, t.muted_style())));
        }
        out
    };

    Paragraph::new(lines).render(inner, buf);
}

fn catalog_banner_lines(state: &AppState, max_w: usize) -> Vec<Line<'static>> {
    if state.active_tab != Tab::Install {
        return Vec::new();
    }
    match state.active_chip {
        ChipFilter::Aur => aur_banner_lines(state, max_w),
        ChipFilter::Flatpak => flatpak_banner_lines(state, max_w),
        ChipFilter::Snap => snap_banner_lines(state, max_w),
        _ => Vec::new(),
    }
}

fn snap_banner_lines(state: &AppState, max_w: usize) -> Vec<Line<'static>> {
    let t = &state.theme;
    let ascii = is_ascii(state);
    let mut lines = Vec::new();
    match &state.snap_catalog_state {
        SnapCatalogState::Idle => {}
        SnapCatalogState::Loading { phase } => {
            let spinner = if state.reduced_motion {
                state.icons.reduced_motion_busy
            } else {
                state.icons.spinner_frames[state.spinner_frame % state.icons.spinner_frames.len()]
            };
            lines.push(Line::from(vec![
                Span::styled(format!(" {spinner} "), Style::default().fg(t.info)),
                Span::styled(phase.clone(), Style::default().fg(t.text)),
            ]));
            lines.push(Line::from(Span::styled(
                hrule_char(state).repeat(max_w.min(240)),
                Style::default().fg(t.border),
            )));
        }
        SnapCatalogState::Ready { count } => {
            if state.parsed_query.free_text.is_empty() {
                let msg = if ascii {
                    format!(
                        " {} Featured Snap Store packages ({}) - press / to search all snaps (r refresh)",
                        state.icons.pending,
                        fmt_count(*count)
                    )
                } else {
                    format!(
                        " {} Featured Snap Store packages ({}) — press / to search all snaps (r refresh)",
                        state.icons.pending,
                        fmt_count(*count)
                    )
                };
                let clipped = if msg.width() > max_w && max_w > 0 {
                    pad_trunc_mode(&msg, max_w, ascii)
                } else {
                    msg
                };
                lines.push(Line::from(Span::styled(clipped, t.muted_style())));
                lines.push(Line::from(Span::styled(
                    hrule_char(state).repeat(max_w.min(240)),
                    Style::default().fg(t.border),
                )));
            }
        }
        SnapCatalogState::Failed {
            reason,
            has_installed_snap,
        } => {
            let msg = format!(" {} {reason}", state.icons.warning);
            let clipped = if msg.width() > max_w && max_w > 0 {
                pad_trunc_mode(&msg, max_w, ascii)
            } else {
                msg
            };
            lines.push(Line::from(Span::styled(
                clipped,
                Style::default().fg(t.warning).add_modifier(Modifier::BOLD),
            )));
            let hint = if *has_installed_snap {
                "   Showing installed snaps below. Press r to retry."
            } else {
                "   Press r to retry, or / to search once snapd is reachable."
            };
            lines.push(Line::from(Span::styled(hint.to_owned(), t.muted_style())));
            lines.push(Line::from(Span::styled(
                hrule_char(state).repeat(max_w.min(240)),
                Style::default().fg(t.border),
            )));
        }
    }
    lines
}

fn flatpak_banner_lines(state: &AppState, max_w: usize) -> Vec<Line<'static>> {
    let t = &state.theme;
    let ascii = is_ascii(state);
    let mut lines = Vec::new();
    match &state.flatpak_catalog_state {
        FlatpakCatalogState::Idle => {}
        FlatpakCatalogState::Loading { phase } => {
            let spinner = if state.reduced_motion {
                state.icons.reduced_motion_busy
            } else {
                state.icons.spinner_frames[state.spinner_frame % state.icons.spinner_frames.len()]
            };
            lines.push(Line::from(vec![
                Span::styled(format!(" {spinner} "), Style::default().fg(t.info)),
                Span::styled(phase.clone(), Style::default().fg(t.text)),
            ]));
            lines.push(Line::from(Span::styled(
                hrule_char(state).repeat(max_w.min(240)),
                Style::default().fg(t.border),
            )));
        }
        FlatpakCatalogState::Ready {
            count,
            from_stale_cache: true,
            offline_reason,
        } => {
            let reason = offline_reason.as_deref().unwrap_or("offline");
            let msg = if ascii {
                format!(
                    " {} Cached Flatpak ({} apps) - {} (r retry)",
                    state.icons.warning,
                    fmt_count(*count),
                    reason
                )
            } else {
                format!(
                    " {} Cached Flatpak ({} apps) — {} (r retry)",
                    state.icons.warning,
                    fmt_count(*count),
                    reason
                )
            };
            let clipped = if msg.width() > max_w && max_w > 0 {
                pad_trunc_mode(&msg, max_w, ascii)
            } else {
                msg
            };
            lines.push(Line::from(Span::styled(
                clipped,
                Style::default().fg(t.warning),
            )));
            lines.push(Line::from(Span::styled(
                hrule_char(state).repeat(max_w.min(240)),
                Style::default().fg(t.border),
            )));
        }
        FlatpakCatalogState::Ready {
            from_stale_cache: false,
            ..
        } => {}
        FlatpakCatalogState::Failed {
            reason,
            has_installed_flatpak,
        } => {
            let msg = format!(" {} {reason}", state.icons.warning);
            let clipped = if msg.width() > max_w && max_w > 0 {
                pad_trunc_mode(&msg, max_w, ascii)
            } else {
                msg
            };
            lines.push(Line::from(Span::styled(
                clipped,
                Style::default().fg(t.warning).add_modifier(Modifier::BOLD),
            )));
            let lower = reason.to_ascii_lowercase();
            let hint = if lower.contains("no flatpak remotes") {
                "   Press a and type flathub (or run: flatpak remote-add --if-not-exists --user flathub https://dl.flathub.org/repo/flathub.flatpakrepo)"
            } else if *has_installed_flatpak {
                "   Showing installed Flatpak apps below. Press r to retry."
            } else {
                "   Check your internet connection and press r to retry."
            };
            let hint_clipped = if hint.width() > max_w && max_w > 0 {
                pad_trunc_mode(hint, max_w, ascii)
            } else {
                hint.to_owned()
            };
            lines.push(Line::from(Span::styled(hint_clipped, t.muted_style())));
            lines.push(Line::from(Span::styled(
                hrule_char(state).repeat(max_w.min(240)),
                Style::default().fg(t.border),
            )));
        }
    }
    lines
}

fn aur_banner_lines(state: &AppState, max_w: usize) -> Vec<Line<'static>> {
    if state.active_tab != Tab::Install || !matches!(state.active_chip, ChipFilter::Aur) {
        return Vec::new();
    }
    let t = &state.theme;
    let ascii = is_ascii(state);
    let mut lines = Vec::new();
    match &state.aur_catalog_state {
        AurCatalogState::Idle => {}
        AurCatalogState::Loading {
            phase,
            bytes_done,
            bytes_total,
        } => {
            let spinner = if state.reduced_motion {
                state.icons.reduced_motion_busy
            } else {
                state.icons.spinner_frames[state.spinner_frame % state.icons.spinner_frames.len()]
            };
            lines.push(Line::from(vec![
                Span::styled(format!(" {spinner} "), Style::default().fg(t.info)),
                Span::styled(phase.clone(), Style::default().fg(t.text)),
            ]));
            match (bytes_done, bytes_total) {
                (Some(done), Some(total)) if *total > 0 => {
                    let ratio = (*done as f64 / *total as f64).clamp(0.0, 1.0);
                    let stats = format!(
                        " {} / {}",
                        format_bytes_iec(rig_core::ByteSize(*done)),
                        format_bytes_iec(rig_core::ByteSize(*total)),
                    );
                    let bar_w = max_w.saturating_sub(stats.width() + 5).clamp(8, 32);
                    let bar = format_subcell_bar(ratio, bar_w, &state.icons);
                    lines.push(Line::from(vec![
                        Span::styled("   ", Style::default()),
                        Span::styled(bar, Style::default().fg(t.repo_aur)),
                        Span::styled(stats, t.muted_style()),
                    ]));
                }
                (Some(done), _) if *done > 0 => {
                    lines.push(Line::from(Span::styled(
                        format!(
                            "   {} downloaded",
                            format_bytes_iec(rig_core::ByteSize(*done))
                        ),
                        t.muted_style(),
                    )));
                }
                _ => {}
            }
            lines.push(Line::from(Span::styled(
                hrule_char(state).repeat(max_w.min(240)),
                Style::default().fg(t.border),
            )));
        }
        AurCatalogState::Ready {
            count,
            from_stale_cache: true,
            offline_reason,
        } => {
            let reason = offline_reason.as_deref().unwrap_or("offline");
            let msg = if ascii {
                format!(
                    " {} Cached AUR ({} pkgs) - {} (r retry)",
                    state.icons.warning,
                    fmt_count(*count),
                    reason
                )
            } else {
                format!(
                    " {} Cached AUR ({} pkgs) — {} (r retry)",
                    state.icons.warning,
                    fmt_count(*count),
                    reason
                )
            };
            let clipped = if msg.width() > max_w && max_w > 0 {
                pad_trunc_mode(&msg, max_w, ascii)
            } else {
                msg
            };
            lines.push(Line::from(Span::styled(
                clipped,
                Style::default().fg(t.warning),
            )));
            lines.push(Line::from(Span::styled(
                hrule_char(state).repeat(max_w.min(240)),
                Style::default().fg(t.border),
            )));
        }
        AurCatalogState::Ready {
            from_stale_cache: false,
            ..
        } => {}
        AurCatalogState::Failed {
            reason,
            has_installed_aur,
        } => {
            let msg = format!(" {} {reason}", state.icons.warning);
            let clipped = if msg.width() > max_w && max_w > 0 {
                pad_trunc_mode(&msg, max_w, ascii)
            } else {
                msg
            };
            lines.push(Line::from(Span::styled(
                clipped,
                Style::default().fg(t.warning).add_modifier(Modifier::BOLD),
            )));
            let lower = reason.to_ascii_lowercase();
            let hint = if lower.contains("not installed") || lower.contains("no aur helper") {
                "   Install paru or yay, or press A to change AUR helper setting."
            } else if *has_installed_aur {
                "   Showing installed AUR packages below. Press r to retry."
            } else {
                "   Check your internet connection and press r to retry."
            };
            let hint_clipped = if hint.width() > max_w && max_w > 0 {
                pad_trunc_mode(hint, max_w, ascii)
            } else {
                hint.to_owned()
            };
            lines.push(Line::from(Span::styled(hint_clipped, t.muted_style())));
            lines.push(Line::from(Span::styled(
                hrule_char(state).repeat(max_w.min(240)),
                Style::default().fg(t.border),
            )));
        }
    }
    lines
}

pub(super) fn catalog_banner_row_count(state: &AppState, max_w: usize) -> usize {
    if state.active_tab != Tab::Install
        || !matches!(
            state.active_chip,
            ChipFilter::Aur | ChipFilter::Flatpak | ChipFilter::Snap
        )
    {
        return 0;
    }
    if state.filtered.is_empty() {
        return 0;
    }
    catalog_banner_lines(state, max_w).len()
}

fn render_package_list(state: &AppState, bp: LayoutBreakpoint, area: Rect, buf: &mut Buffer) {
    let t = &state.theme;
    let focused = state.focus == FocusPane::List && state.modal.is_none();
    let total = state.filtered.len();
    let selected = state.selected_idx.unwrap_or(0);
    let pos_title = if total == 0 {
        " 0/0 ".to_owned()
    } else {
        format!(" {}/{} ", selected + 1, fmt_count(total))
    };

    let block = Block::default()
        .title(Span::styled(
            " Packages ",
            Style::default()
                .fg(if focused { t.accent } else { t.text_muted })
                .add_modifier(Modifier::BOLD),
        ))
        .title(
            Line::from(Span::styled(pos_title, Style::default().fg(t.text_muted))).right_aligned(),
        )
        .borders(Borders::ALL)
        .border_type(border_type(state))
        .border_style(t.border_style(focused))
        .style(t.bg_style())
        .padding(Padding::horizontal(1));
    let inner = block.inner(area);
    block.render(area, buf);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let inner_w = usize::from(inner.width);
    let max_repo_len = state
        .repo_counts
        .iter()
        .map(|r| {
            if r.backend == BackendId::Flatpak {
                r.repo.len() + 5 // room for `:user` / `:sys`
            } else {
                r.repo.len()
            }
        })
        .max()
        .unwrap_or(10);
    let cols = column_widths(bp, inner_w, max_repo_len);

    let header_style = Style::default()
        .fg(t.text_muted)
        .bg(t.bg)
        .add_modifier(Modifier::BOLD);
    let ascii = is_ascii(state);
    let header_line = match bp {
        LayoutBreakpoint::Wide | LayoutBreakpoint::Medium => {
            let mut h = vec![
                Span::styled(" S ", header_style),
                Span::styled(pad_trunc_mode("REPO", cols.repo, ascii), header_style),
                Span::styled(" ", header_style),
                Span::styled(pad_trunc_mode("PACKAGE", cols.name, ascii), header_style),
            ];
            if cols.desc > 0 {
                h.push(Span::styled(" ", header_style));
                h.push(Span::styled(
                    pad_trunc_mode("DESCRIPTION", cols.desc, ascii),
                    header_style,
                ));
            }
            h.push(Span::styled(" ", header_style));
            h.push(Span::styled(
                pad_trunc_mode("VERSION", cols.ver, ascii),
                header_style,
            ));
            h.push(Span::styled(" ", header_style));
            h.push(Span::styled(
                pad_left_mode("SIZE", cols.size, ascii),
                header_style,
            ));
            Line::from(h)
        }
        LayoutBreakpoint::Narrow => Line::from(vec![
            Span::styled(" S ", header_style),
            Span::styled(pad_trunc_mode("REPO", cols.repo, ascii), header_style),
            Span::styled(" ", header_style),
            Span::styled(pad_trunc_mode("PACKAGE", cols.name, ascii), header_style),
        ]),
    };

    let divider_line = Line::from(Span::styled(
        hrule_char(state).repeat(inner_w.min(240)),
        Style::default().fg(t.border).bg(t.bg),
    ));

    if state.catalog.packages.is_empty() {
        let empty_hint = if state.catalog_loading {
            "Syncing package catalog in background..."
        } else {
            match state.active_tab {
                Tab::Install => "No packages loaded yet. Press r to refresh backends.",
                Tab::Remove => "No installed packages loaded yet. Press r to refresh.",
                Tab::Updates => "No updates checked yet. Press r to refresh.",
            }
        };
        let lines = vec![
            header_line,
            divider_line,
            Line::raw(""),
            Line::from(vec![
                Span::styled(
                    format!("  {} ", state.icons.pending),
                    Style::default().fg(t.info),
                ),
                Span::styled(empty_hint, t.muted_style()),
            ]),
            Line::from(Span::styled(
                format!("    Active backends: {}", state.backends_label),
                t.muted_style(),
            )),
        ];
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .render(inner, buf);
        return;
    }

    if state.filtered.is_empty() {
        let mut lines = vec![header_line, divider_line, Line::raw("")];

        if matches!(
            state.active_chip,
            ChipFilter::Aur | ChipFilter::Flatpak | ChipFilter::Snap
        ) {
            let banner = catalog_banner_lines(state, inner_w);
            if !banner.is_empty() {
                lines.extend(banner);
                Paragraph::new(lines)
                    .wrap(Wrap { trim: false })
                    .render(inner, buf);
                return;
            }
            if matches!(state.active_chip, ChipFilter::Snap) {
                lines.push(Line::from(vec![
                    Span::styled(
                        format!("  {} ", state.icons.pending),
                        Style::default().fg(t.repo_thirdparty),
                    ),
                    Span::styled(
                        "No Snap packages returned yet.",
                        Style::default().fg(t.text),
                    ),
                ]));
                lines.push(Line::raw(""));
                lines.push(Line::from(Span::styled(
                    "    Press r to fetch featured snaps, or / to search the Snap Store.",
                    t.muted_style(),
                )));
                Paragraph::new(lines)
                    .wrap(Wrap { trim: false })
                    .render(inner, buf);
                return;
            }
            if matches!(state.active_chip, ChipFilter::Flatpak) {
                lines.push(Line::from(vec![
                    Span::styled(
                        format!("  {} ", state.icons.pending),
                        Style::default().fg(t.repo_thirdparty),
                    ),
                    Span::styled(
                        "Flatpak apps are loaded on demand when entering this filter.",
                        Style::default().fg(t.text),
                    ),
                ]));
                lines.push(Line::raw(""));
                lines.push(Line::from(Span::styled(
                    "    Press r to fetch configured Flatpak remotes.",
                    t.muted_style(),
                )));
                Paragraph::new(lines)
                    .wrap(Wrap { trim: false })
                    .render(inner, buf);
                return;
            }
            lines.push(Line::from(vec![
                Span::styled(
                    format!("  {} ", state.icons.pending),
                    Style::default().fg(t.repo_aur),
                ),
                Span::styled(
                    "AUR packages are queried on demand (lazy-loaded).",
                    Style::default().fg(t.text),
                ),
            ]));
            lines.push(Line::raw(""));
            lines.push(Line::from(Span::styled(
                "    Press / and type 2+ characters to search AUR   (use --official to skip AUR)",
                t.muted_style(),
            )));
            Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .render(inner, buf);
            return;
        }

        let empty_msg = match state.active_tab {
            Tab::Install => "No packages match current filters.",
            Tab::Remove => "No installed packages match current filters.",
            Tab::Updates => {
                if is_ascii(state) {
                    "System is up to date - 0 pending updates matching filters."
                } else {
                    "System is up to date — 0 pending updates matching filters."
                }
            }
        };
        let (icon, icon_color) =
            if state.active_tab == Tab::Updates && state.parsed_query.is_empty() {
                (state.icons.installed, t.success)
            } else {
                (state.icons.pending, t.info)
            };
        lines.push(Line::from(vec![
            Span::styled(format!("  {icon} "), Style::default().fg(icon_color)),
            Span::styled(empty_msg, Style::default().fg(t.text)),
        ]));

        for diag in &state.parsed_query.diagnostics {
            lines.push(Line::from(vec![
                Span::styled(
                    format!("    {} ", state.icons.warning),
                    Style::default().fg(t.warning),
                ),
                Span::styled(
                    format!("{} {} {}", diag.token, em_dash(state), diag.message),
                    Style::default().fg(t.warning),
                ),
            ]));
        }
        if state.parsed_query.filters.iter().any(|f| {
            matches!(
                f,
                FilterTerm::Source {
                    value: BackendId::Aur,
                    negated: false
                }
            )
        }) {
            lines.push(Line::raw(""));
            lines.push(Line::from(Span::styled(
                if is_ascii(state) {
                    "    AUR is queried on demand - try is:foreign or run: rig search --aur <query>"
                } else {
                    "    AUR is queried on demand — try is:foreign or run: rig search --aur <query>"
                },
                t.muted_style(),
            )));
        }
        if state
            .parsed_query
            .filters
            .iter()
            .any(|f| matches!(f, FilterTerm::Repo { negated: false, .. }))
            && !state.repo_counts.is_empty()
        {
            let names: Vec<&str> = state.repo_counts.iter().map(|r| r.repo.as_str()).collect();
            lines.push(Line::raw(""));
            lines.push(Line::from(Span::styled(
                format!("    Available repos: {}", names.join(", ")),
                t.muted_style(),
            )));
        }
        lines.push(Line::raw(""));
        lines.push(Line::from(Span::styled(
            "    Use h/l to switch Filter chips, or Esc to clear search.",
            t.muted_style(),
        )));

        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .render(inner, buf);
        return;
    }

    let banner = catalog_banner_lines(state, inner_w);
    let banner_h = banner.len();
    let rows_avail = usize::from(inner.height).saturating_sub(2 + banner_h);
    let scroll_start = compute_list_scroll_start(total, selected, rows_avail);

    let mut lines = Vec::with_capacity(rows_avail + 2 + banner_h);
    lines.push(header_line);
    lines.push(divider_line);
    lines.extend(banner);

    let arrow = if is_ascii(state) { "->" } else { "→" };
    let rail_sel = if is_ascii(state) { ">" } else { "▸" };

    if rows_avail > 0 {
        for (row_pos, &pkg_idx) in state
            .filtered
            .iter()
            .enumerate()
            .skip(scroll_start)
            .take(rows_avail)
        {
            let pkg = &state.catalog.packages[pkg_idx];
            let is_selected = state.selected_idx == Some(row_pos);
            let is_marked = state.marked.contains(&pkg.key);
            let (st_glyph, st_color, st_mod) = pkg_status_marker(state, pkg, is_marked);

            let rev_sel = is_selected && t.selection_modifiers.contains(Modifier::REVERSED);
            let row_bg = if is_selected { t.selection_bg } else { t.bg };
            let row_fg = if is_selected { t.selection_fg } else { t.text };
            let base_style = if is_selected {
                Style::default()
                    .fg(row_fg)
                    .bg(row_bg)
                    .add_modifier(t.selection_modifiers)
            } else {
                Style::default().fg(row_fg).bg(row_bg)
            };
            let plain_row_style = if rev_sel {
                Style::default()
                    .fg(row_fg)
                    .bg(row_bg)
                    .add_modifier(Modifier::REVERSED)
            } else {
                Style::default().fg(row_fg).bg(row_bg)
            };
            let rail_style = if is_selected {
                Style::default()
                    .fg(t.accent)
                    .bg(row_bg)
                    .add_modifier(if rev_sel {
                        Modifier::REVERSED | Modifier::BOLD
                    } else {
                        Modifier::BOLD
                    })
            } else {
                Style::default().bg(row_bg)
            };
            let st_style = if rev_sel {
                Style::default()
                    .fg(st_color)
                    .bg(row_bg)
                    .add_modifier(Modifier::REVERSED | st_mod)
            } else {
                Style::default()
                    .fg(st_color)
                    .bg(row_bg)
                    .add_modifier(st_mod)
            };
            let muted_row = if is_selected {
                plain_row_style
            } else {
                Style::default().fg(t.text_muted).bg(row_bg)
            };
            let ver_style = if pkg.has_update && !state.theme.monochrome {
                Style::default()
                    .fg(t.warning)
                    .bg(row_bg)
                    .add_modifier(if rev_sel {
                        Modifier::REVERSED
                    } else {
                        Modifier::empty()
                    })
            } else {
                muted_row
            };
            let repo_fg = if state.theme.monochrome {
                row_fg
            } else {
                t.repo_color(&pkg.key.repo)
            };
            let repo_style = if is_selected {
                Style::default()
                    .fg(repo_fg)
                    .bg(row_bg)
                    .add_modifier(if rev_sel {
                        Modifier::REVERSED | Modifier::BOLD
                    } else {
                        Modifier::BOLD
                    })
            } else {
                Style::default().fg(repo_fg).bg(row_bg)
            };

            let ascii = is_ascii(state);
            let repo_label = if pkg.key.backend == BackendId::Flatpak {
                match pkg.key.scope {
                    rig_core::PkgScope::User => format!("[{}:user]", pkg.key.repo),
                    rig_core::PkgScope::System => format!("[{}:sys]", pkg.key.repo),
                }
            } else if pkg.key.scope == rig_core::PkgScope::User {
                format!("[{}:user]", pkg.key.repo)
            } else {
                format!("[{}]", pkg.key.repo)
            };
            let mut row_spans = Vec::with_capacity(14);
            row_spans.push(Span::styled(
                if is_selected { rail_sel } else { " " },
                rail_style,
            ));
            row_spans.push(Span::styled(st_glyph, st_style));
            row_spans.push(Span::styled(" ", plain_row_style));
            row_spans.push(Span::styled(
                pad_trunc_mode(&repo_label, cols.repo, ascii),
                repo_style,
            ));
            row_spans.push(Span::styled(" ", plain_row_style));

            let name_padded = pad_trunc_mode(pkg.key.name.as_str(), cols.name, ascii);
            if let Some(hl) = state.match_highlights.get(&pkg_idx) {
                let hl_style =
                    Style::default()
                        .fg(t.accent_alt)
                        .bg(row_bg)
                        .add_modifier(if rev_sel {
                            Modifier::REVERSED | Modifier::BOLD | Modifier::UNDERLINED
                        } else {
                            Modifier::BOLD | Modifier::UNDERLINED
                        });
                row_spans.extend(highlight_spans(&name_padded, hl, base_style, hl_style));
            } else {
                row_spans.push(Span::styled(name_padded, base_style));
            }

            if matches!(bp, LayoutBreakpoint::Wide | LayoutBreakpoint::Medium) {
                if cols.desc > 0 {
                    row_spans.push(Span::styled(" ", plain_row_style));
                    row_spans.push(Span::styled(
                        pad_trunc_mode(pkg.desc.as_str(), cols.desc, ascii),
                        muted_row,
                    ));
                }
                let ver_display = if pkg.has_update {
                    if let Some(iv) = &pkg.installed_version {
                        format!("{iv} {arrow} {}", pkg.version)
                    } else {
                        pkg.version.to_string()
                    }
                } else {
                    pkg.version.to_string()
                };
                let size_display = pkg
                    .installed_size
                    .or(pkg.download_size)
                    .map_or_else(|| em_dash(state).to_owned(), format_bytes_iec);

                row_spans.push(Span::styled(" ", plain_row_style));
                row_spans.push(Span::styled(
                    pad_trunc_mode(&ver_display, cols.ver, ascii),
                    ver_style,
                ));
                row_spans.push(Span::styled(" ", plain_row_style));
                row_spans.push(Span::styled(
                    pad_left_mode(&size_display, cols.size, ascii),
                    muted_row,
                ));
            }

            lines.push(Line::from(row_spans).style(plain_row_style));
        }
    }

    Paragraph::new(lines).render(inner, buf);

    // Draw crisp scrollbar thumb right along the panel's right border when overflowing.
    if total > rows_avail && area.width > 0 && area.height > 2 && rows_avail > 0 {
        let track_x = area.x + area.width - 1;
        let track_y0 = area.y + 1;
        let track_h = area.height - 2;
        let thumb_h = ((usize::from(track_h) * rows_avail) / total)
            .max(1)
            .min(usize::from(track_h));
        let max_scroll = total.saturating_sub(rows_avail);
        let max_thumb_off = usize::from(track_h).saturating_sub(thumb_h);
        let thumb_off = (scroll_start * max_thumb_off)
            .checked_div(max_scroll)
            .unwrap_or(0);
        let thumb_sym = if is_ascii(state) { "#" } else { "┃" };
        let track_sym = if is_ascii(state) { "|" } else { "│" };
        for dy in 0..usize::from(track_h) {
            let y = track_y0 + dy as u16;
            if let Some(cell) = buf.cell_mut((track_x, y)) {
                if dy >= thumb_off && dy < thumb_off + thumb_h {
                    cell.set_symbol(thumb_sym);
                    cell.set_style(Style::default().fg(t.accent));
                } else {
                    cell.set_symbol(track_sym);
                    cell.set_style(Style::default().fg(t.border));
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct TableCols {
    repo: usize,
    name: usize,
    desc: usize,
    ver: usize,
    size: usize,
}

fn column_widths(bp: LayoutBreakpoint, inner_w: usize, max_repo_len: usize) -> TableCols {
    match bp {
        LayoutBreakpoint::Wide | LayoutBreakpoint::Medium => {
            // rail(1) + repo + sp(1) + name + [sp(1) + desc] + sp(1) + ver + sp(1) + size + sp(1) + S(1)
            let fixed = 1 + 3 + 2;
            let avail = inner_w.saturating_sub(fixed);
            let show_desc = bp == LayoutBreakpoint::Wide && inner_w >= 86;
            let repo_max = if show_desc || inner_w >= 64 { 20 } else { 14 };
            let repo_cap = if show_desc {
                avail / 4
            } else if inner_w >= 64 {
                avail / 3
            } else {
                avail / 5
            };
            let repo_w = (max_repo_len + 2)
                .clamp(9, repo_max)
                .min(repo_cap)
                .max(7.min(avail));
            let size_w = 10usize
                .min(avail / 6)
                .max(7.min(avail.saturating_sub(repo_w)));
            if show_desc {
                let ver_w = (avail * 18 / 100).clamp(14, 22);
                let name_w = (avail * 25 / 100).clamp(18, 26);
                let desc_w = avail.saturating_sub(repo_w + size_w + ver_w + name_w + 1);
                TableCols {
                    repo: repo_w,
                    name: name_w,
                    desc: desc_w,
                    ver: ver_w,
                    size: size_w,
                }
            } else {
                let rem = avail.saturating_sub(repo_w + size_w);
                let ver_w = (rem * 44 / 100).clamp(13, 22).min(rem / 2);
                let name_w = rem.saturating_sub(ver_w);
                TableCols {
                    repo: repo_w,
                    name: name_w,
                    desc: 0,
                    ver: ver_w,
                    size: size_w,
                }
            }
        }
        LayoutBreakpoint::Narrow => {
            let fixed = 1 + 1 + 2;
            let avail = inner_w.saturating_sub(fixed);
            let repo_w = (max_repo_len + 2)
                .clamp(8, 12)
                .min(avail / 3)
                .max(6.min(avail));
            let name_w = avail.saturating_sub(repo_w);
            TableCols {
                repo: repo_w,
                name: name_w,
                desc: 0,
                ver: 0,
                size: 0,
            }
        }
    }
}

#[cfg(test)]
pub(super) fn test_column_widths(
    bp: LayoutBreakpoint,
    inner_w: usize,
    max_repo_len: usize,
) -> (usize, usize, usize, usize, usize) {
    let c = column_widths(bp, inner_w, max_repo_len);
    (c.repo, c.name, c.desc, c.ver, c.size)
}

pub(super) fn highlight_spans(
    text: &str,
    indices: &[u32],
    normal: Style,
    highlighted: Style,
) -> Vec<Span<'static>> {
    if indices.is_empty() {
        return vec![Span::styled(text.to_owned(), normal)];
    }
    let is_sorted = indices.windows(2).all(|w| w[0] <= w[1]);
    let owned_sorted;
    let sorted: &[u32] = if is_sorted {
        indices
    } else {
        let mut v = indices.to_vec();
        v.sort_unstable();
        v.dedup();
        owned_sorted = v;
        &owned_sorted
    };

    let mut spans = Vec::new();
    let mut chunk = String::new();
    let mut cur_hl = false;
    let mut pos = 0usize;

    for (ci, ch) in text.chars().enumerate() {
        while pos < sorted.len() && (sorted[pos] as usize) < ci {
            pos += 1;
        }
        let want_hl = pos < sorted.len() && (sorted[pos] as usize) == ci;
        if ci > 0 && want_hl != cur_hl && !chunk.is_empty() {
            spans.push(Span::styled(
                std::mem::take(&mut chunk),
                if cur_hl { highlighted } else { normal },
            ));
        }
        cur_hl = want_hl;
        chunk.push(ch);
    }
    if !chunk.is_empty() {
        spans.push(Span::styled(
            chunk,
            if cur_hl { highlighted } else { normal },
        ));
    }
    spans
}
