use super::*;

/// Computes the exact maximum vertical scroll offset for the currently visible detail pane
/// (overlay when `DetailOverlay` is open on Medium/Narrow, side/stacked pane otherwise).
#[must_use]
pub fn detail_max_scroll(state: &AppState) -> usize {
    if state.viewport.0 == 0 || state.viewport.1 == 0 {
        return 0;
    }
    let layout = LayoutRects::compute(state, Rect::new(0, 0, state.viewport.0, state.viewport.1));
    let is_overlay = matches!(state.modal, Some(ModalState::DetailOverlay))
        && layout.breakpoint != LayoutBreakpoint::Wide;
    let target_area = if is_overlay {
        layout.detail_overlay_area
    } else {
        layout.detail_area
    };
    let inner = rect_inner_padded(target_area, 1);
    if inner.width == 0 || inner.height == 0 {
        return 0;
    }
    if state.selected_package().is_none() {
        return 0;
    }
    let t = &state.theme;
    let panel_bg = if is_overlay { t.surface } else { t.bg };
    let built = build_detail_content(state, inner, panel_bg, is_overlay);
    match built {
        DetailContent::TwoCol {
            header_h,
            meta_lines,
            dep_lines,
            meta_w,
            dep_w,
            ..
        } => {
            let body_h = usize::from(inner.height.saturating_sub(header_h));
            if body_h == 0 {
                return 0;
            }
            let meta_rows = wrapped_line_count(&meta_lines, meta_w);
            let dep_rows = dep_lines
                .as_ref()
                .map_or(0, |d| wrapped_line_count(d, dep_w));
            meta_rows.max(dep_rows).saturating_sub(body_h)
        }
        DetailContent::SingleCol(lines) => {
            let total = wrapped_line_count(&lines, inner.width);
            total.saturating_sub(usize::from(inner.height))
        }
    }
}

enum DetailContent<'a> {
    SingleCol(Vec<Line<'a>>),
    TwoCol {
        header_lines: Vec<Line<'a>>,
        header_h: u16,
        meta_lines: Vec<Line<'a>>,
        meta_w: u16,
        dep_lines: Option<Vec<Line<'a>>>,
        dep_w: u16,
    },
}

fn build_detail_content<'a>(
    state: &'a AppState,
    inner: Rect,
    panel_bg: Color,
    is_overlay: bool,
) -> DetailContent<'a> {
    let t = &state.theme;
    let Some((_, pkg)) = state.selected_package() else {
        return DetailContent::SingleCol(Vec::new());
    };
    let inner_w = usize::from(inner.width);
    let rule_ch = hrule_char(state);
    let arrow = if is_ascii(state) { "->" } else { "→" };

    let mut lines: Vec<Line<'a>> = Vec::new();

    lines.push(Line::from(vec![
        Span::styled(
            format!("{}/", pkg.key.repo),
            t.repo_badge_style(&pkg.key.repo),
        ),
        Span::styled(
            pkg.key.name.as_str(),
            Style::default()
                .fg(t.text)
                .bg(panel_bg)
                .add_modifier(Modifier::BOLD),
        ),
    ]));

    let mut ver_row = Vec::new();
    if pkg.has_update
        && let Some(iv) = &pkg.installed_version
    {
        ver_row.push(Span::styled(
            format!("{iv} {arrow} {}", pkg.version),
            Style::default().fg(t.warning).add_modifier(Modifier::BOLD),
        ));
    } else {
        ver_row.push(Span::styled(
            pkg.installed_version
                .as_deref()
                .unwrap_or(pkg.version.as_str())
                .to_owned(),
            Style::default().fg(t.info),
        ));
    }

    let mut statuses: Vec<(String, Color)> = Vec::new();
    if pkg.installed {
        statuses.push((format!("{} installed", state.icons.installed), t.success));
    }
    if pkg.has_update {
        statuses.push((format!("{} update", state.icons.upgradable), t.warning));
    }
    if pkg.explicit {
        statuses.push(("explicit".to_owned(), t.info));
    }
    if pkg.orphan {
        statuses.push(("orphan".to_owned(), t.danger));
    }
    if pkg.foreign {
        statuses.push(("foreign".to_owned(), t.accent_alt));
    }
    if pkg.key.backend == BackendId::Flatpak || pkg.key.scope == rig_core::PkgScope::User {
        let scope_label = match pkg.key.scope {
            rig_core::PkgScope::User => "user",
            rig_core::PkgScope::System => "system",
        };
        statuses.push((scope_label.to_owned(), t.repo_thirdparty));
    }
    if !pkg.installed {
        statuses.push((format!("{} available", state.icons.pending), t.text_muted));
    }
    let dot_sep = if is_ascii(state) { " | " } else { " · " };
    for (idx, (label, color)) in statuses.into_iter().enumerate() {
        ver_row.push(Span::styled(
            if idx == 0 { "  " } else { dot_sep },
            t.muted_style(),
        ));
        ver_row.push(Span::styled(label, Style::default().fg(color)));
    }
    lines.push(Line::from(ver_row));
    lines.push(Line::from(Span::styled(
        rule_ch.repeat(inner_w),
        Style::default().fg(t.border),
    )));

    let two_col = !is_overlay && inner.width >= 72 && inner.height <= 20;

    let detail_opt = state.detail_cache.get(&pkg.key);
    let desc_text = if !pkg.desc.is_empty() {
        Some(pkg.desc.as_str())
    } else {
        detail_opt.and_then(|d| d.description.as_deref())
    };
    if let Some(desc) = desc_text {
        lines.push(Line::from(Span::styled(desc, Style::default().fg(t.text))));
        if !two_col {
            lines.push(Line::raw(""));
        }
    }

    let dl_bytes = detail_opt
        .and_then(|d| d.download_size)
        .or(pkg.download_size);
    let inst_bytes = detail_opt
        .and_then(|d| d.installed_size)
        .or(pkg.installed_size);
    let dl_str = dl_bytes.map_or_else(|| "unknown".to_owned(), format_bytes_iec);
    let inst_str = inst_bytes.map_or_else(|| "unknown".to_owned(), format_bytes_iec);

    let has_deps = detail_opt.is_some_and(|d| {
        !d.depends.is_empty()
            || !d.required_by.is_empty()
            || !d.optional_deps.is_empty()
            || !d.provides.is_empty()
            || !d.conflicts.is_empty()
            || !d.replaces.is_empty()
    });

    let build_meta_lines = |col_w: usize, out: &mut Vec<Line<'a>>| {
        push_section_header(out, "METADATA", col_w, rule_ch, t);
        push_kv_line(
            out,
            "Download",
            dl_str.clone(),
            Style::default().fg(t.info),
            t,
        );
        push_kv_line(
            out,
            "Installed",
            inst_str.clone(),
            Style::default().fg(t.text),
            t,
        );
        if pkg.key.backend == BackendId::Flatpak || pkg.key.scope == rig_core::PkgScope::User {
            let scope_val = match pkg.key.scope {
                rig_core::PkgScope::User => "user",
                rig_core::PkgScope::System => "system",
            };
            push_kv_line(
                out,
                "Scope",
                scope_val.to_owned(),
                Style::default().fg(t.repo_thirdparty),
                t,
            );
        }

        if let Some(detail) = detail_opt {
            if let Some(arch) = &detail.architecture {
                push_kv_line(
                    out,
                    "Arch",
                    arch.to_string(),
                    Style::default().fg(t.text),
                    t,
                );
            }
            if let Some(lic) = &detail.license {
                push_kv_line(
                    out,
                    "License",
                    lic.to_string(),
                    Style::default().fg(t.text),
                    t,
                );
            }
            if !detail.groups.is_empty() {
                push_kv_line(
                    out,
                    "Groups",
                    format_list_preview(&detail.groups, 6),
                    Style::default().fg(t.text),
                    t,
                );
            }
            if let Some(reason) = &detail.install_reason {
                push_kv_line(
                    out,
                    "Reason",
                    reason.to_string(),
                    Style::default().fg(t.text),
                    t,
                );
            }
            if let Some(bdate) = &detail.build_date {
                push_kv_line(
                    out,
                    "Built",
                    bdate.to_string(),
                    Style::default().fg(t.text),
                    t,
                );
            }
            if let Some(idate) = &detail.install_date {
                push_kv_line(
                    out,
                    "Inst Date",
                    idate.to_string(),
                    Style::default().fg(t.text),
                    t,
                );
            }
            if let Some(maint) = &detail.maintainer {
                push_kv_line(
                    out,
                    "Packager",
                    maint.to_string(),
                    Style::default().fg(t.text),
                    t,
                );
            }
            if let Some(val) = &detail.validated_by {
                push_kv_line(
                    out,
                    "Verified",
                    val.to_string(),
                    Style::default().fg(t.success),
                    t,
                );
            }
            if let Some(url) = &detail.url {
                push_kv_line(
                    out,
                    "URL",
                    url.to_string(),
                    Style::default()
                        .fg(t.info)
                        .add_modifier(Modifier::UNDERLINED),
                    t,
                );
            }
        }
    };

    let build_dep_lines = |col_w: usize, out: &mut Vec<Line<'a>>| {
        if let Some(detail) = detail_opt
            && has_deps
        {
            push_section_header(out, "DEPENDENCIES", col_w, rule_ch, t);
            if !detail.depends.is_empty() {
                let hdr = format!("Depends ({})", detail.depends.len());
                out.push(Line::from(Span::styled(
                    hdr,
                    Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
                )));
                out.push(Line::from(Span::styled(
                    format!("  {}", format_list_preview(&detail.depends, 20)),
                    Style::default().fg(t.text),
                )));
            }
            if !detail.required_by.is_empty() {
                let hdr = format!("Required by ({})", detail.required_by.len());
                out.push(Line::from(Span::styled(
                    hdr,
                    Style::default().fg(t.info).add_modifier(Modifier::BOLD),
                )));
                out.push(Line::from(Span::styled(
                    format!("  {}", format_list_preview(&detail.required_by, 12)),
                    Style::default().fg(t.text_muted),
                )));
            }
            if !detail.optional_deps.is_empty() {
                let hdr = format!("Optional ({})", detail.optional_deps.len());
                out.push(Line::from(Span::styled(
                    hdr,
                    Style::default()
                        .fg(t.text_muted)
                        .add_modifier(Modifier::BOLD),
                )));
                for opt in detail.optional_deps.iter().take(6) {
                    if let Some((dep, note)) = opt.split_once(':') {
                        let note_t = note.trim();
                        if note_t.is_empty() {
                            out.push(Line::from(Span::styled(
                                format!("  {}", dep.trim()),
                                Style::default().fg(t.text),
                            )));
                        } else {
                            out.push(Line::from(vec![
                                Span::styled(
                                    format!("  {}: ", dep.trim()),
                                    Style::default().fg(t.text),
                                ),
                                Span::styled(note_t.to_owned(), t.muted_style()),
                            ]));
                        }
                    } else {
                        out.push(Line::from(Span::styled(
                            format!("  {opt}"),
                            t.muted_style(),
                        )));
                    }
                }
                if detail.optional_deps.len() > 6 {
                    out.push(Line::from(Span::styled(
                        format!("  (+{} more)", detail.optional_deps.len() - 6),
                        t.muted_style(),
                    )));
                }
            }
            if !detail.provides.is_empty() {
                push_kv_line(
                    out,
                    "Provides",
                    format_list_preview(&detail.provides, 8),
                    Style::default().fg(t.text_muted),
                    t,
                );
            }
            if !detail.conflicts.is_empty() {
                push_kv_line(
                    out,
                    "Conflicts",
                    format_list_preview(&detail.conflicts, 8),
                    Style::default().fg(t.warning),
                    t,
                );
            }
            if !detail.replaces.is_empty() {
                push_kv_line(
                    out,
                    "Replaces",
                    format_list_preview(&detail.replaces, 8),
                    Style::default().fg(t.text_muted),
                    t,
                );
            }
        }
    };

    if two_col && detail_opt.is_some() {
        let header_h = (lines.len() as u16).min(inner.height);
        let body_area = Rect::new(
            inner.x,
            inner.y.saturating_add(header_h),
            inner.width,
            inner.height.saturating_sub(header_h),
        );
        if has_deps {
            let cols = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([
                    Constraint::Percentage(52),
                    Constraint::Length(2),
                    Constraint::Percentage(48),
                ])
                .split(body_area);
            let mut meta_lines = Vec::new();
            build_meta_lines(usize::from(cols[0].width), &mut meta_lines);
            let mut dep_lines = Vec::new();
            build_dep_lines(usize::from(cols[2].width), &mut dep_lines);
            return DetailContent::TwoCol {
                header_lines: lines,
                header_h,
                meta_lines,
                meta_w: cols[0].width,
                dep_lines: Some(dep_lines),
                dep_w: cols[2].width,
            };
        }
        let mut meta_lines = Vec::new();
        build_meta_lines(usize::from(body_area.width), &mut meta_lines);
        return DetailContent::TwoCol {
            header_lines: lines,
            header_h,
            meta_lines,
            meta_w: body_area.width,
            dep_lines: None,
            dep_w: 0,
        };
    }

    build_meta_lines(inner_w, &mut lines);
    if detail_opt.is_some() {
        if has_deps {
            lines.push(Line::raw(""));
            build_dep_lines(inner_w, &mut lines);
        }
    } else if state.detail_loading.as_ref() == Some(&pkg.key) {
        let spinner = if state.reduced_motion {
            state.icons.reduced_motion_busy
        } else {
            state.icons.spinner_frames[state.spinner_frame % state.icons.spinner_frames.len()]
        };
        lines.push(Line::from(vec![
            Span::styled(format!("{spinner} "), Style::default().fg(t.info)),
            Span::styled("Loading package details...", t.muted_style()),
        ]));
    }
    DetailContent::SingleCol(lines)
}

pub(super) fn render_detail_pane(state: &AppState, area: Rect, buf: &mut Buffer, is_overlay: bool) {
    let t = &state.theme;
    let title = if is_overlay {
        if is_ascii(state) {
            " Package Info [j/k Scroll | Esc Close] "
        } else {
            " Package Info [j/k Scroll · Esc Close] "
        }
    } else {
        " Package Info "
    };
    let panel_bg = if is_overlay { t.surface } else { t.bg };
    let inner_est = rect_inner_padded(area, 1);

    let has_pkg = state.selected_package().is_some();
    let built = (has_pkg && inner_est.width > 0 && inner_est.height > 0)
        .then(|| build_detail_content(state, inner_est, panel_bg, is_overlay));

    let max_scroll = match &built {
        Some(DetailContent::TwoCol {
            header_h,
            meta_lines,
            meta_w,
            dep_lines,
            dep_w,
            ..
        }) => {
            let body_h = usize::from(inner_est.height.saturating_sub(*header_h));
            if body_h == 0 {
                0
            } else {
                let meta_rows = wrapped_line_count(meta_lines, *meta_w);
                let dep_rows = dep_lines
                    .as_ref()
                    .map_or(0, |d| wrapped_line_count(d, *dep_w));
                meta_rows.max(dep_rows).saturating_sub(body_h)
            }
        }
        Some(DetailContent::SingleCol(lines)) => {
            wrapped_line_count(lines, inner_est.width).saturating_sub(usize::from(inner_est.height))
        }
        None => 0,
    };
    let clamped_scroll = state.detail_scroll.min(max_scroll);
    let scroll_badge = if clamped_scroll > 0 {
        format!(" {}{clamped_scroll} ", up_arrow(state))
    } else {
        String::new()
    };

    let mut block = Block::default()
        .title(Span::styled(
            title,
            Style::default()
                .fg(if is_overlay { t.accent } else { t.text_muted })
                .add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(border_type(state))
        .border_style(t.border_style(is_overlay))
        .style(Style::default().fg(t.text).bg(panel_bg))
        .padding(Padding::horizontal(1));
    if !scroll_badge.is_empty() {
        block = block.title(
            Line::from(Span::styled(scroll_badge, Style::default().fg(t.info))).right_aligned(),
        );
    }
    let inner = block.inner(area);
    block.render(area, buf);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let Some(content) = built else {
        let lines = vec![
            Line::from(Span::styled(
                "No package selected",
                Style::default().fg(t.text).add_modifier(Modifier::BOLD),
            )),
            Line::raw(""),
            Line::from(Span::styled(
                "Select a package to inspect description, version, sizes, metadata, and dependencies.",
                t.muted_style(),
            )),
            Line::raw(""),
            Line::from(vec![
                Span::styled("Theme   ", t.muted_style()),
                Span::styled(&state.theme.display_name, Style::default().fg(t.info)),
            ]),
            Line::from(vec![
                Span::styled("Motion  ", t.muted_style()),
                Span::styled(
                    if state.reduced_motion {
                        "reduced"
                    } else {
                        "standard"
                    },
                    Style::default().fg(t.text),
                ),
            ]),
        ];
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .render(inner, buf);
        return;
    };

    let scroll_y = clamped_scroll.min(u16::MAX as usize) as u16;
    match content {
        DetailContent::TwoCol {
            header_lines,
            header_h,
            meta_lines,
            dep_lines,
            ..
        } => {
            let split = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(header_h), Constraint::Min(0)])
                .split(inner);
            Paragraph::new(header_lines)
                .wrap(Wrap { trim: false })
                .render(split[0], buf);
            if split[1].height > 0 {
                if let Some(deps) = dep_lines {
                    let cols = Layout::default()
                        .direction(Direction::Horizontal)
                        .constraints([
                            Constraint::Percentage(52),
                            Constraint::Length(2),
                            Constraint::Percentage(48),
                        ])
                        .split(split[1]);
                    Paragraph::new(meta_lines)
                        .wrap(Wrap { trim: false })
                        .scroll((scroll_y, 0))
                        .render(cols[0], buf);
                    Paragraph::new(deps)
                        .wrap(Wrap { trim: false })
                        .scroll((scroll_y, 0))
                        .render(cols[2], buf);
                } else {
                    Paragraph::new(meta_lines)
                        .wrap(Wrap { trim: false })
                        .scroll((scroll_y, 0))
                        .render(split[1], buf);
                }
            }
        }
        DetailContent::SingleCol(lines) => {
            Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .scroll((scroll_y, 0))
                .render(inner, buf);
        }
    }
}

pub(super) fn render_detail_overlay(state: &AppState, popup: Rect, buf: &mut Buffer) {
    Clear.render(popup, buf);
    render_detail_pane(state, popup, buf, true);
}
