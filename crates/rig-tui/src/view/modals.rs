use super::*;

fn build_confirm_body_lines<'a>(state: &AppState, confirm: &'a ConfirmModalState) -> Vec<Line<'a>> {
    let t = &state.theme;
    let mut lines = Vec::new();
    if !confirm.protected_targets.is_empty() {
        lines.push(Line::from(Span::styled(
            format!("{} PROTECTED PACKAGE WARNING", state.icons.warning),
            t.pill_style(t.danger),
        )));
        let names =
            format_pkg_key_list(&confirm.protected_targets, confirm.protected_targets.len());
        lines.push(Line::from(Span::styled(
            format!("Protected target(s): {names}"),
            Style::default().fg(t.warning),
        )));
        lines.push(Line::raw(""));
    }

    if !confirm.plan.conflicts.is_empty() {
        for c in &confirm.plan.conflicts {
            lines.push(Line::from(Span::styled(
                c.as_str(),
                Style::default().fg(t.danger),
            )));
        }
        lines.push(Line::raw(""));
    }

    if !confirm.plan.warnings.is_empty() {
        for w in &confirm.plan.warnings {
            lines.push(Line::from(Span::styled(
                format!("{} {w}", state.icons.warning),
                Style::default().fg(t.warning),
            )));
        }
        lines.push(Line::raw(""));
    }

    let push_section =
        |out: &mut Vec<Line<'a>>, label: String, color: Color, keys: &'a [PkgKey]| {
            if keys.is_empty() {
                return;
            }
            if keys.len() <= 8 {
                out.push(Line::from(vec![
                    Span::styled(label, t.pill_style(color)),
                    Span::styled(
                        format_pkg_key_list(keys, keys.len()),
                        Style::default().fg(t.text),
                    ),
                ]));
            } else {
                out.push(Line::from(Span::styled(label, t.pill_style(color))));
                for k in keys {
                    out.push(Line::from(vec![
                        Span::styled(format!("  {}/", k.repo), t.repo_badge_style(&k.repo)),
                        Span::styled(k.name.as_str(), Style::default().fg(t.text)),
                    ]));
                }
            }
        };

    push_section(
        &mut lines,
        format!("Install ({}): ", confirm.plan.to_install.len()),
        t.success,
        &confirm.plan.to_install,
    );
    push_section(
        &mut lines,
        format!("Upgrade ({}): ", confirm.plan.to_upgrade.len()),
        t.warning,
        &confirm.plan.to_upgrade,
    );
    push_section(
        &mut lines,
        format!("Remove ({}):  ", confirm.plan.to_remove.len()),
        t.danger,
        &confirm.plan.to_remove,
    );

    let dl_txt = confirm
        .plan
        .download_size
        .map_or_else(|| "unknown".to_owned(), format_bytes_iec);
    if lines.last().is_some_and(|l| l.width() > 0) {
        lines.push(Line::raw(""));
    }
    let mut size_spans = vec![
        Span::styled("Download size  ", t.muted_style()),
        Span::styled(
            dl_txt,
            Style::default().fg(t.info).add_modifier(Modifier::BOLD),
        ),
    ];
    if let Some(delta) = confirm.plan.installed_size_delta {
        let delta_color = if delta > 0 {
            t.warning
        } else if delta < 0 {
            t.success
        } else {
            t.text_muted
        };
        size_spans.push(Span::styled("    Net size  ", t.muted_style()));
        size_spans.push(Span::styled(
            format_signed_bytes_iec(delta),
            Style::default()
                .fg(delta_color)
                .add_modifier(Modifier::BOLD),
        ));
    }
    lines.push(Line::from(size_spans));
    lines
}

fn confirm_popup_rect(body_lines: &[Line<'_>], confirm: &ConfirmModalState, area: Rect) -> Rect {
    let est_w = centered_rect(82, 18, area).width.saturating_sub(4).max(1);
    let body_rows = wrapped_line_count(body_lines, est_w);
    let footer_h = if confirm.requires_confirm_word() {
        5u16
    } else {
        3u16
    };
    let min_h = if confirm.requires_confirm_word() {
        10u16
    } else {
        8u16
    };
    let desired_h = (body_rows as u16)
        .saturating_add(footer_h)
        .saturating_add(2)
        .clamp(min_h, 18);
    centered_rect(82, desired_h, area)
}

/// Computes the maximum vertical scroll offset for an open `ConfirmModalState`.
#[must_use]
pub fn confirm_max_scroll(state: &AppState, confirm: &ConfirmModalState) -> usize {
    if state.viewport.0 == 0 || state.viewport.1 == 0 {
        return 0;
    }
    let area = Rect::new(0, 0, state.viewport.0, state.viewport.1);
    let body_lines = build_confirm_body_lines(state, confirm);
    let popup = confirm_popup_rect(&body_lines, confirm, area);
    let inner = rect_inner_padded(popup, 1);
    if inner.width == 0 || inner.height == 0 {
        return 0;
    }
    let footer_h = if confirm.requires_confirm_word() {
        5u16
    } else {
        3u16
    };
    let body_h = usize::from(inner.height.saturating_sub(footer_h));
    if body_h == 0 {
        return 0;
    }
    wrapped_line_count(&body_lines, inner.width).saturating_sub(body_h)
}

pub(super) fn render_confirm_modal(
    state: &AppState,
    confirm: &ConfirmModalState,
    area: Rect,
    buf: &mut Buffer,
) {
    let body_lines = build_confirm_body_lines(state, confirm);
    let popup = confirm_popup_rect(&body_lines, confirm, area);
    Clear.render(popup, buf);

    let t = &state.theme;
    let total_ops = confirm.plan.to_install.len()
        + confirm.plan.to_upgrade.len()
        + confirm.plan.to_remove.len();
    let noun = if total_ops == 1 {
        "package"
    } else {
        "packages"
    };
    let is_danger = confirm.requires_confirm_word() || !confirm.plan.conflicts.is_empty();
    let inner_est = rect_inner_padded(popup, 1);
    let footer_h = if confirm.requires_confirm_word() {
        5u16
    } else {
        3u16
    };
    let body_h_est = usize::from(inner_est.height.saturating_sub(footer_h));
    let max_scroll = if body_h_est > 0 {
        wrapped_line_count(&body_lines, inner_est.width).saturating_sub(body_h_est)
    } else {
        0
    };
    let clamped_scroll = confirm.scroll_offset.min(max_scroll);

    let title = format!(" Confirm Transaction Plan ({total_ops} {noun}) ");
    let mut block = Block::default()
        .title(Span::styled(
            title,
            Style::default()
                .fg(if is_danger { t.danger } else { t.accent })
                .add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(border_type(state))
        .border_style(if is_danger {
            Style::default().fg(t.danger)
        } else {
            t.border_style(true)
        })
        .style(t.surface_style())
        .padding(Padding::horizontal(1));
    if max_scroll > 0 {
        let scroll_hint = if confirm.requires_confirm_word() {
            if is_ascii(state) {
                "Up/Down scroll"
            } else {
                "↑/↓ scroll"
            }
        } else {
            "j/k scroll"
        };
        let scroll_badge = format!(
            " {}{clamped_scroll} {} {scroll_hint} ",
            up_arrow(state),
            sep_dot(state)
        );
        block = block.title(
            Line::from(Span::styled(scroll_badge, Style::default().fg(t.info))).right_aligned(),
        );
    }
    let inner = block.inner(popup);
    block.render(popup, buf);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(1),
            Constraint::Length(footer_h.min(inner.height)),
        ])
        .split(inner);

    Paragraph::new(body_lines)
        .wrap(Wrap { trim: false })
        .scroll((clamped_scroll.min(u16::MAX as usize) as u16, 0))
        .render(sections[0], buf);

    let rule_ch = hrule_char(state);
    let mut footer_lines = Vec::new();
    if confirm.requires_confirm_word() {
        footer_lines.push(Line::raw(""));
        let prompt = if inner.width < 52 {
            "Type CONFIRM: "
        } else {
            "Type exact CONFIRM to enable removal: "
        };
        let rem = usize::from(inner.width).saturating_sub(prompt.width());
        let mut confirm_spans = vec![Span::styled(
            prompt,
            Style::default().fg(t.warning).add_modifier(Modifier::BOLD),
        )];
        if rem > 0 {
            let cursor_glyph = "_";
            let (before, after) = slice_input_around_cursor(
                confirm.confirm_input.value(),
                confirm.confirm_input.cursor(),
                rem.saturating_sub(cursor_glyph.width()),
            );
            let mut shown = before;
            shown.push_str(cursor_glyph);
            shown.push_str(&after);
            confirm_spans.push(Span::styled(
                shown,
                Style::default().fg(t.text).add_modifier(Modifier::BOLD),
            ));
        }
        footer_lines.push(Line::from(confirm_spans));
    }
    footer_lines.push(Line::raw(""));
    footer_lines.push(Line::from(Span::styled(
        rule_ch.repeat(usize::from(inner.width)),
        Style::default().fg(t.border),
    )));
    if !confirm.plan.conflicts.is_empty() {
        footer_lines.push(Line::from(vec![
            Span::styled("Blocked by conflicts", t.pill_style(t.danger)),
            Span::styled("   ", t.surface_style()),
            Span::styled("Esc", t.keycap_style(false)),
            Span::styled(" Cancel", t.muted_style()),
        ]));
    } else if confirm.can_confirm() {
        let enter_label = if confirm.default_interactive {
            " Confirm (interactive)   "
        } else {
            " Confirm   "
        };
        let mut hints = vec![
            Span::styled("Enter", t.keycap_style(true)),
            Span::styled(enter_label, t.muted_style()),
            Span::styled("i", t.keycap_style(false)),
            Span::styled(" Interactive PTY   ", t.muted_style()),
        ];
        let has_aur = confirm
            .plan
            .to_install
            .iter()
            .chain(confirm.plan.to_upgrade.iter())
            .chain(confirm.plan.explicit_targets.iter())
            .any(|k| k.backend == BackendId::Aur);
        if state.pkgbuild_review && has_aur {
            hints.push(Span::styled("v", t.keycap_style(false)));
            hints.push(Span::styled(" PKGBUILD   ", t.muted_style()));
        }
        if max_scroll > 0 {
            let arrow_lbl = if is_ascii(state) {
                "Up/Down"
            } else {
                "↑/↓"
            };
            hints.push(Span::styled(arrow_lbl, t.keycap_style(false)));
            hints.push(Span::styled(" Scroll   ", t.muted_style()));
        }
        hints.push(Span::styled("Esc", t.keycap_style(false)));
        hints.push(Span::styled(" Cancel", t.muted_style()));
        footer_lines.push(Line::from(hints));
    } else {
        footer_lines.push(Line::from(vec![
            Span::styled("Type CONFIRM to unlock", t.pill_style(t.warning)),
            Span::styled("   ", t.surface_style()),
            Span::styled("Esc", t.keycap_style(false)),
            Span::styled(" Cancel", t.muted_style()),
        ]));
    }

    Paragraph::new(footer_lines)
        .wrap(Wrap { trim: false })
        .render(sections[1], buf);
}

fn format_pkg_key_list(keys: &[PkgKey], max_show: usize) -> String {
    let mut parts: Vec<String> = keys
        .iter()
        .take(max_show)
        .map(|k| format!("{}/{}", k.repo, k.name))
        .collect();
    if keys.len() > max_show {
        parts.push(format!("(+{} more)", keys.len() - max_show));
    }
    parts.join(", ")
}

pub(super) fn render_password_modal(
    state: &AppState,
    pw: &PasswordModalState,
    area: Rect,
    buf: &mut Buffer,
) {
    let t = &state.theme;
    let explanation = "Authentication required (kept in memory only and never logged):";
    let est_inner_w = centered_rect(64, 10, area).width.saturating_sub(4).max(1);
    let mut measure_lines = Vec::new();
    if let Some(err) = &pw.error_banner {
        measure_lines.push(Line::from(err.as_str()));
    }
    measure_lines.push(Line::from(explanation));
    measure_lines.push(Line::raw(""));
    measure_lines.push(Line::from("Password  _"));
    measure_lines.push(Line::raw(""));
    measure_lines.push(Line::from("Enter Submit   Esc Cancel"));
    let popup_h = (wrapped_line_count(&measure_lines, est_inner_w) as u16).saturating_add(2);

    let popup = centered_rect(64, popup_h, area);
    Clear.render(popup, buf);

    let block = Block::default()
        .title(Span::styled(
            format!(" {} ", pw.prompt_title),
            Style::default().fg(t.warning).add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(border_type(state))
        .border_style(t.border_style(true))
        .style(t.surface_style())
        .padding(Padding::horizontal(1));
    let inner = block.inner(popup);
    block.render(popup, buf);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let bullet = if is_ascii(state) { '*' } else { '●' };
    let total = pw.input.char_count();
    let cur = pw.input.cursor().min(total);
    let max_vis = usize::from(inner.width).saturating_sub(11);
    let win_start = cur.saturating_sub(max_vis);
    let win_end = (win_start + max_vis).min(total);
    let before_n = cur.saturating_sub(win_start);
    let after_n = win_end.saturating_sub(cur);
    let before: String = std::iter::repeat_n(bullet, before_n).collect();
    let after: String = std::iter::repeat_n(bullet, after_n).collect();
    let cursor_glyph = if is_ascii(state) { "_" } else { "▏" };
    let mut lines = Vec::new();
    if let Some(err) = &pw.error_banner {
        lines.push(Line::from(Span::styled(
            err.as_str(),
            Style::default().fg(t.danger),
        )));
    }
    lines.push(Line::from(Span::styled(explanation, t.muted_style())));
    lines.push(Line::raw(""));
    lines.push(Line::from(vec![
        Span::styled("Password  ", Style::default().fg(t.accent)),
        Span::styled(before, Style::default().fg(t.text)),
        Span::styled(
            cursor_glyph,
            Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
        ),
        Span::styled(after, Style::default().fg(t.text)),
    ]));
    lines.push(Line::raw(""));
    lines.push(Line::from(vec![
        Span::styled("Enter", t.keycap_style(true)),
        Span::styled(" Submit   ", t.muted_style()),
        Span::styled("Esc", t.keycap_style(false)),
        Span::styled(" Cancel", t.muted_style()),
    ]));

    Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .render(inner, buf);
}

pub(super) fn render_help_modal(state: &AppState, area: Rect, buf: &mut Buffer) {
    let t = &state.theme;
    let sections = state.keymap.help_sections();
    let format_binding = |b: &&crate::keymap::ResolvedKeyBinding| -> Line<'_> {
        Line::from(vec![
            Span::styled(
                format!("{:<15}", b.keys_label),
                Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
            ),
            Span::styled(b.description, Style::default().fg(t.text)),
        ])
    };

    let filter_lines = vec![
        Line::from(Span::styled(
            "Search Filters (case-insensitive, - to negate)",
            Style::default()
                .fg(t.accent_alt)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(vec![
            Span::styled(
                format!("{:<16}", "repo:<name>"),
                Style::default().fg(t.info).add_modifier(Modifier::BOLD),
            ),
            Span::styled("Exact repo (e.g. repo:extra)", Style::default().fg(t.text)),
        ]),
        Line::from(vec![
            Span::styled(
                format!("{:<16}", "is:<state>"),
                Style::default().fg(t.info).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "installed, explicit, dep, orphan,",
                Style::default().fg(t.text),
            ),
        ]),
        Line::from(vec![
            Span::styled(format!("{:<16}", ""), t.surface_style()),
            Span::styled("update, foreign", Style::default().fg(t.text_muted)),
        ]),
        Line::from(vec![
            Span::styled(
                format!("{:<16}", "source:<id>"),
                Style::default().fg(t.info).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "pacman, aur, apt, dnf, zypper,",
                Style::default().fg(t.text),
            ),
        ]),
        Line::from(vec![
            Span::styled(format!("{:<16}", ""), t.surface_style()),
            Span::styled("apk, flatpak, snap", Style::default().fg(t.text_muted)),
        ]),
        Line::from(vec![
            Span::styled(
                format!("{:<16}", "size:<op>N<u>"),
                Style::default().fg(t.info).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "ops > >= < <= =  units B K/KiB",
                Style::default().fg(t.text),
            ),
        ]),
        Line::from(vec![
            Span::styled(format!("{:<16}", ""), t.surface_style()),
            Span::styled(
                "M/MiB G/GiB  (e.g. size:>50MiB)",
                Style::default().fg(t.text_muted),
            ),
        ]),
        Line::from(vec![
            Span::styled(
                format!("{:<16}", "-<filter>"),
                Style::default().fg(t.info).add_modifier(Modifier::BOLD),
            ),
            Span::styled("Negate (e.g. -is:orphan)", Style::default().fg(t.text)),
        ]),
        Line::from(vec![
            Span::styled(
                format!("{:<16}", "\"phrase\""),
                Style::default().fg(t.info).add_modifier(Modifier::BOLD),
            ),
            Span::styled("Quoted multi-word text", Style::default().fg(t.text)),
        ]),
    ];

    let edit_mouse_lines = vec![
        Line::from(Span::styled(
            "Search Editing & Mouse",
            Style::default()
                .fg(t.accent_alt)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(vec![
            Span::styled(
                format!("{:<16}", "Ctrl+W / Ctrl+U"),
                Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "Delete word / clear search line",
                Style::default().fg(t.text),
            ),
        ]),
        Line::from(vec![
            Span::styled(
                format!("{:<16}", "Ctrl+A / Ctrl+E"),
                Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
            ),
            Span::styled("Jump to start / end of search", Style::default().fg(t.text)),
        ]),
        Line::from(vec![
            Span::styled(
                format!("{:<16}", "Click / Wheel"),
                Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "Select tab/chip/row; scroll pane",
                Style::default().fg(t.text),
            ),
        ]),
    ];

    let exec_lines = vec![
        Line::from(Span::styled(
            "Transaction / Exec",
            Style::default()
                .fg(t.accent_alt)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(vec![
            Span::styled(
                format!("{:<15}", "t"),
                Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
            ),
            Span::styled("Toggle live terminal pane", Style::default().fg(t.text)),
        ]),
        Line::from(vec![
            Span::styled(
                format!("{:<15}", "i"),
                Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
            ),
            Span::styled("Enter interactive PTY input", Style::default().fg(t.text)),
        ]),
        Line::from(vec![
            Span::styled(
                format!("{:<15}", "Ctrl+]"),
                Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
            ),
            Span::styled("Leave interactive PTY input", Style::default().fg(t.text)),
        ]),
        Line::from(vec![
            Span::styled(
                format!("{:<15}", "c"),
                Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
            ),
            Span::styled("Cancel running tx (confirm)", Style::default().fg(t.text)),
        ]),
        Line::from(vec![
            Span::styled(
                format!("{:<15}", "l"),
                Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
            ),
            Span::styled("Toggle full log (finished)", Style::default().fg(t.text)),
        ]),
        Line::from(vec![
            Span::styled(
                format!("{:<15}", "r"),
                Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
            ),
            Span::styled("Retry failed tx interactively", Style::default().fg(t.text)),
        ]),
    ];

    let mut left_lines = Vec::new();
    for (ctx, bindings) in [&sections[0], &sections[2]] {
        left_lines.push(Line::from(Span::styled(
            ctx.section_title(),
            Style::default()
                .fg(t.accent_alt)
                .add_modifier(Modifier::BOLD),
        )));
        for b in bindings {
            left_lines.push(format_binding(b));
        }
        left_lines.push(Line::raw(""));
    }
    left_lines.extend(filter_lines.clone());
    left_lines.push(Line::raw(""));
    left_lines.extend(edit_mouse_lines.clone());

    let mut right_lines = Vec::new();
    let (ctx_right, bindings_right) = &sections[1];
    right_lines.push(Line::from(Span::styled(
        ctx_right.section_title(),
        Style::default()
            .fg(t.accent_alt)
            .add_modifier(Modifier::BOLD),
    )));
    for b in bindings_right {
        right_lines.push(format_binding(b));
    }
    right_lines.push(Line::raw(""));
    right_lines.extend(exec_lines.clone());

    let est_w = centered_rect(90, 10, area).width.saturating_sub(4);
    let desired_h = if est_w >= 82 {
        (left_lines.len().max(right_lines.len()) as u16).saturating_add(2)
    } else {
        (left_lines.len() + right_lines.len() + 1) as u16
    };
    let popup = centered_rect(90, desired_h.clamp(10, 38), area);
    Clear.render(popup, buf);

    let block = Block::default()
        .title(Span::styled(
            " Help & Keybindings [Esc Close] ",
            Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(border_type(state))
        .border_style(t.border_style(true))
        .style(t.surface_style())
        .padding(Padding::horizontal(1));
    let inner = block.inner(popup);
    block.render(popup, buf);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    if inner.width >= 82 {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Percentage(49),
                Constraint::Length(2),
                Constraint::Percentage(49),
            ])
            .split(inner);

        Paragraph::new(left_lines)
            .wrap(Wrap { trim: false })
            .render(cols[0], buf);
        Paragraph::new(right_lines)
            .wrap(Wrap { trim: false })
            .render(cols[2], buf);
    } else {
        let mut lines = Vec::new();
        for (ctx, bindings) in sections {
            lines.push(Line::from(Span::styled(
                ctx.section_title(),
                Style::default()
                    .fg(t.accent_alt)
                    .add_modifier(Modifier::BOLD),
            )));
            for b in bindings {
                lines.push(format_binding(&b));
            }
        }
        lines.push(Line::raw(""));
        lines.extend(exec_lines);
        lines.push(Line::raw(""));
        lines.extend(filter_lines);
        lines.push(Line::raw(""));
        lines.extend(edit_mouse_lines);
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .render(inner, buf);
    }
}

pub(super) fn render_missing_source_modal(
    state: &AppState,
    prompt: &MissingSourceModalState,
    area: Rect,
    buf: &mut Buffer,
) {
    let t = &state.theme;
    let desired_h = match prompt.kind {
        rig_core::MissingSourceKind::AurHelper => 11,
        rig_core::MissingSourceKind::Flatpak => 10,
    };
    let popup = centered_rect(72, desired_h, area);
    Clear.render(popup, buf);
    let block = Block::default()
        .title(Span::styled(
            format!(" {} Not Installed ", prompt.kind.display_name()),
            Style::default().fg(t.warning).add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(border_type(state))
        .border_style(Style::default().fg(t.warning))
        .style(t.surface_style())
        .padding(Padding::horizontal(1));
    let inner = block.inner(popup);
    block.render(popup, buf);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let mut lines = Vec::new();
    match prompt.kind {
        rig_core::MissingSourceKind::AurHelper => {
            lines.push(Line::from(Span::styled(
                "No AUR helper (paru or yay) is currently installed.",
                Style::default().fg(t.text),
            )));
            lines.push(Line::from(Span::styled(
                "You can install one now if you want AUR packages, skip for now,",
                Style::default().fg(t.text_muted),
            )));
            lines.push(Line::from(Span::styled(
                "or ignore permanently so rig stops asking.",
                Style::default().fg(t.text_muted),
            )));
            lines.push(Line::raw(""));
            let paru_style = if prompt.selected_helper == 0 {
                Style::default()
                    .fg(t.selection_fg)
                    .bg(t.selection_bg)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(t.text_muted)
            };
            let yay_style = if prompt.selected_helper == 1 {
                Style::default()
                    .fg(t.selection_fg)
                    .bg(t.selection_bg)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(t.text_muted)
            };
            lines.push(Line::from(vec![
                Span::styled("Helper [h/l]: ", Style::default().fg(t.text)),
                Span::styled(" paru ", paru_style),
                Span::raw("  "),
                Span::styled(" yay ", yay_style),
            ]));
            let repo_note = if prompt.aur_in_repo {
                "Found in your enabled repos (will show a normal install plan first)."
            } else {
                "Not in enabled repos (will build from the official AUR git repo, if you confirm)."
            };
            lines.push(Line::from(Span::styled(
                repo_note,
                Style::default().fg(t.info),
            )));
        }
        rig_core::MissingSourceKind::Flatpak => {
            lines.push(Line::from(Span::styled(
                "Flatpak is not currently installed on this system.",
                Style::default().fg(t.text),
            )));
            lines.push(Line::from(Span::styled(
                "Install it now if you want Flatpak apps, skip for now,",
                Style::default().fg(t.text_muted),
            )));
            lines.push(Line::from(Span::styled(
                "or ignore permanently so rig stops asking.",
                Style::default().fg(t.text_muted),
            )));
            lines.push(Line::raw(""));
            lines.push(Line::from(Span::styled(
                "Installing Flatpak always shows a plan before changing anything.",
                Style::default().fg(t.info),
            )));
        }
    }
    lines.push(Line::raw(""));
    lines.push(Line::from(vec![
        Span::styled(
            "[y/Enter] Install",
            Style::default().fg(t.success).add_modifier(Modifier::BOLD),
        ),
        Span::raw("   "),
        Span::styled("[n/Esc] Not now", Style::default().fg(t.text)),
        Span::raw("   "),
        Span::styled(
            "[i] Ignore (don't ask again)",
            Style::default().fg(t.warning),
        ),
    ]));
    Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .render(inner, buf);
}

pub(super) fn render_add_repo_modal(
    state: &AppState,
    repo: &AddRepoModalState,
    area: Rect,
    buf: &mut Buffer,
) {
    let t = &state.theme;
    let examples = rig_core::repo_examples_for(&state.repo_caps);
    let height = (examples.len() as u16).saturating_add(11).min(area.height);
    let width = 76u16.min(area.width);
    let popup = centered_rect(width, height, area);
    Clear.render(popup, buf);

    let block = Block::default()
        .title(Span::styled(
            " Add Custom Repository ",
            Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(border_type(state))
        .border_style(t.border_style(true))
        .style(t.surface_style())
        .padding(Padding::horizontal(1));
    let inner = block.inner(popup);
    block.render(popup, buf);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let inner_w = usize::from(inner.width);
    let ascii = is_ascii(state);
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(examples.len() + 8);
    lines.push(Line::from(Span::styled(
        "Paste a repository URL, COPR slug, PPA, or 'flathub':",
        Style::default().fg(t.text),
    )));

    // Input line with horizontal cursor window.
    let prompt = "> ";
    let avail = inner_w.saturating_sub(prompt.len());
    let (visible, _cursor_col) =
        slice_input_around_cursor(repo.input.value(), repo.input.visual_cursor(), avail.max(4));
    let padded_input = format!("{prompt}{visible}");
    lines.push(Line::from(Span::styled(
        pad_trunc_mode(&padded_input, inner_w, ascii),
        Style::default()
            .fg(t.text)
            .bg(t.surface_alt)
            .add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::raw(""));

    match &repo.preview {
        Ok(planned) => {
            let priv_note = if planned.needs_root {
                "requires sudo/doas"
            } else {
                "user scope · no root"
            };
            lines.push(Line::from(vec![
                Span::styled(
                    format!("{} {} ", state.icons.installed, planned.summary),
                    Style::default().fg(t.success).add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!("({priv_note})"), t.muted_style()),
            ]));
            let cmd_txt = format!("  $ {}", planned.display_line());
            lines.push(Line::from(Span::styled(
                pad_trunc_mode(&cmd_txt, inner_w, ascii),
                Style::default().fg(t.info),
            )));
        }
        Err(reason) => {
            let msg = if repo.input.value().trim().is_empty() {
                format!("  {reason}")
            } else {
                format!("  {} {reason}", state.icons.warning)
            };
            let style = if repo.input.value().trim().is_empty() {
                t.muted_style()
            } else {
                Style::default().fg(t.warning)
            };
            lines.push(Line::from(Span::styled(
                pad_trunc_mode(&msg, inner_w, ascii),
                style,
            )));
            lines.push(Line::raw(""));
        }
    }

    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled(
        "Supported on this system:",
        t.muted_style().add_modifier(Modifier::BOLD),
    )));
    for ex in &examples {
        lines.push(Line::from(Span::styled(
            pad_trunc_mode(&format!("  {ex}"), inner_w, ascii),
            t.muted_style(),
        )));
    }
    lines.push(Line::raw(""));
    let enter_hint = if repo.preview.is_ok() {
        "[Enter] Run in PTY   [Esc] Cancel"
    } else {
        "[Esc] Cancel"
    };
    lines.push(Line::from(Span::styled(
        enter_hint,
        Style::default().fg(if repo.preview.is_ok() {
            t.accent
        } else {
            t.text_muted
        }),
    )));
    Paragraph::new(lines).render(inner, buf);
}

fn format_cache_ttl_hours(hours: u32) -> String {
    if hours > 0 && hours.is_multiple_of(24) {
        format!("{}d", hours / 24)
    } else {
        format!("{hours}h")
    }
}

fn format_setting_value(state: &AppState, id: SettingId) -> String {
    match id {
        SettingId::Theme => state.theme.display_name.clone(),
        SettingId::Color => match state.color_mode {
            rig_core::ColorMode::Auto => "auto",
            rig_core::ColorMode::Always => "always",
            rig_core::ColorMode::Never => "never",
        }
        .to_owned(),
        SettingId::Icons => match state.icon_mode {
            IconMode::Auto => "auto",
            IconMode::Unicode => "unicode",
            IconMode::Ascii => "ascii",
            IconMode::Nerd => "nerd",
        }
        .to_owned(),
        SettingId::ReducedMotion => on_off(state.reduced_motion).to_owned(),
        SettingId::ShowTerminalPane => on_off(state.show_terminal_pane).to_owned(),
        SettingId::DefaultExecMode => match state.default_exec_mode {
            ExecMode::NonInteractive => "non-interactive",
            ExecMode::Interactive => "interactive",
        }
        .to_owned(),
        SettingId::PrivilegeEscalator => match state.privilege_escalator {
            rig_core::EscalatorMode::Auto => "auto",
            rig_core::EscalatorMode::Sudo => "sudo",
            rig_core::EscalatorMode::Doas => "doas",
        }
        .to_owned(),
        SettingId::SudoAskpassMode => match state.sudo_askpass_mode {
            rig_core::AskpassMode::Pty => "pty",
            rig_core::AskpassMode::Socket => "socket",
        }
        .to_owned(),
        SettingId::SudoLoop => on_off(state.sudo_loop).to_owned(),
        SettingId::AurHelper => state.source_status.aur_mode.as_str().to_owned(),
        SettingId::AurFetchPolicy => state.aur_fetch_policy.as_str().to_owned(),
        SettingId::AurEagerPreload => on_off(state.aur_eager_preload).to_owned(),
        SettingId::PkgbuildReview => on_off(state.pkgbuild_review).to_owned(),
        SettingId::IgnoreMissingAurHelper => {
            on_off(state.source_status.ignore_missing_aur_helper).to_owned()
        }
        SettingId::FlatpakFetchPolicy => state.flatpak_fetch_policy.as_str().to_owned(),
        SettingId::FlatpakDefaultScope => state.flatpak_default_scope.as_str().to_owned(),
        SettingId::IgnoreMissingFlatpak => {
            on_off(state.source_status.ignore_missing_flatpak).to_owned()
        }
        SettingId::SnapFetchPolicy => state.snap_fetch_policy.as_str().to_owned(),
        SettingId::CacheTtlHours => format_cache_ttl_hours(state.cache_ttl_hours),
        SettingId::UpdateSchedule => state.update_schedule.as_str().to_owned(),
        SettingId::UpdateGuidedChecklist => on_off(state.update_guided_checklist).to_owned(),
        SettingId::UpdateBackgroundWarmup => on_off(state.update_background_warmup).to_owned(),
        SettingId::TerminalProgress => on_off(state.terminal_progress).to_owned(),
        SettingId::TerminalOsc52 => on_off(state.terminal_osc52).to_owned(),
        SettingId::ScrollbackRows => format_count_plain(state.scrollback_rows),
        SettingId::SearchSmartCase => on_off(state.search_config.smart_case).to_owned(),
        SettingId::SearchNormalizeLatin => on_off(state.search_config.normalize_latin).to_owned(),
    }
}

const fn on_off(v: bool) -> &'static str {
    if v { "on" } else { "off" }
}

fn format_count_plain(n: usize) -> String {
    fmt_count(n)
}

pub(super) fn render_settings_modal(
    state: &AppState,
    settings: &SettingsModalState,
    area: Rect,
    buf: &mut Buffer,
) {
    let t = &state.theme;
    let items = SettingId::visible_for_status(&state.source_status);
    let height = (items.len() as u16).saturating_add(5).min(area.height);
    let width = 76u16.min(area.width);
    let popup = centered_rect(width, height, area);
    Clear.render(popup, buf);

    let sel_idx = settings.selected.min(items.len().saturating_sub(1));
    let est_inner_h = popup.height.saturating_sub(2) as usize;
    let body_h = est_inner_h.saturating_sub(3).max(1);
    let scroll_start = if items.len() <= body_h {
        0
    } else {
        sel_idx.saturating_sub(body_h / 2).min(items.len() - body_h)
    };
    let scroll_end = (scroll_start + body_h).min(items.len());

    let mut block = Block::default()
        .title(Span::styled(
            " Settings (saved to config.toml) ",
            Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(border_type(state))
        .border_style(t.border_style(true))
        .style(t.surface_style())
        .padding(Padding::horizontal(1));
    if items.len() > body_h {
        let badge = format!(" {}/{} ", sel_idx + 1, items.len());
        block = block
            .title(Line::from(Span::styled(badge, Style::default().fg(t.info))).right_aligned());
    }
    let inner = block.inner(popup);
    block.render(popup, buf);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let inner_w = usize::from(inner.width);
    let label_w = 26usize.min(inner_w.saturating_sub(14)).max(12);
    let value_w = inner_w.saturating_sub(label_w + 4);
    let ascii = is_ascii(state);

    let mut lines: Vec<Line<'static>> = Vec::with_capacity(body_h + 3);
    for (idx, &item) in items
        .iter()
        .enumerate()
        .skip(scroll_start)
        .take(scroll_end - scroll_start)
    {
        let selected = idx == sel_idx;
        let marker = if selected {
            state.icons.selected_marker
        } else {
            " "
        };
        let raw_val = format_setting_value(state, item);
        let val_text = if selected {
            if ascii {
                format!("< {raw_val} >")
            } else {
                format!("‹ {raw_val} ›")
            }
        } else {
            raw_val
        };
        let row_style = if selected {
            t.selection_style()
        } else {
            Style::default().fg(t.text)
        };
        let val_style = if selected {
            row_style
        } else {
            Style::default().fg(t.info)
        };
        lines.push(Line::from(vec![
            Span::styled(format!("{marker} {:<label_w$} ", item.label()), row_style),
            Span::styled(pad_trunc_mode(&val_text, value_w, ascii), val_style),
        ]));
    }

    lines.push(Line::raw(""));
    if let Some(&active) = items.get(sel_idx) {
        lines.push(Line::from(Span::styled(
            pad_trunc_mode(active.description(), inner_w, ascii),
            t.muted_style(),
        )));
    }
    lines.push(Line::from(Span::styled(
        pad_trunc_mode(
            "[j/k] Move   [Space/h/l/Enter] Change   [R] Reload   [Esc/,] Close",
            inner_w,
            ascii,
        ),
        Style::default().fg(t.text_muted),
    )));
    Paragraph::new(lines).render(inner, buf);
}

pub(super) fn render_aur_helper_picker_modal(
    state: &AppState,
    picker: &AurHelperPickerState,
    area: Rect,
    buf: &mut Buffer,
) {
    let t = &state.theme;
    let popup = centered_rect(58, 8, area);
    Clear.render(popup, buf);
    let block = Block::default()
        .title(Span::styled(
            " Choose AUR Helper (saved to config) ",
            Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(border_type(state))
        .border_style(t.border_style(true))
        .style(t.surface_style())
        .padding(Padding::horizontal(1));
    let inner = block.inner(popup);
    block.render(popup, buf);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let ss = &state.source_status;
    let rows = [
        (
            rig_core::AurHelperMode::Auto,
            "auto",
            "Prefer paru if installed, else yay",
        ),
        (
            rig_core::AurHelperMode::Paru,
            "paru",
            if ss.has_paru {
                "installed"
            } else {
                "not installed"
            },
        ),
        (
            rig_core::AurHelperMode::Yay,
            "yay",
            if ss.has_yay {
                "installed"
            } else {
                "not installed"
            },
        ),
        (
            rig_core::AurHelperMode::None,
            "none",
            "Disable AUR integration",
        ),
    ];

    let mut lines = Vec::new();
    for (idx, (mode, name, note)) in rows.iter().enumerate() {
        let selected = idx == picker.selected;
        let current = *mode == ss.aur_mode;
        let marker = if current { "*" } else { " " };
        let style = if selected {
            Style::default()
                .fg(t.selection_fg)
                .bg(t.selection_bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(t.text)
        };
        let note_style = if selected {
            style
        } else if *note == "not installed" {
            Style::default().fg(t.warning)
        } else {
            Style::default().fg(t.text_muted)
        };
        let note_w = usize::from(inner.width).saturating_sub(10);
        lines.push(Line::from(vec![
            Span::styled(format!(" {marker} {name:<6} "), style),
            Span::styled(pad_trunc_mode(note, note_w, is_ascii(state)), note_style),
        ]));
    }
    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled(
        "[j/k] Move   [Enter] Save   [Esc] Cancel",
        Style::default().fg(t.text_muted),
    )));
    Paragraph::new(lines).render(inner, buf);
}

/// Splits styled code spans across visual lines of at most `body_w` display columns,
/// keeping the line-number prefix glued to the first chunk and indenting continuations
/// so line numbers are never orphaned on their own row.
fn push_prefixed_wrapped(
    out: &mut Vec<Line<'static>>,
    prefix: String,
    prefix_style: Style,
    segments: Vec<(String, Style)>,
    max_w: usize,
) {
    let prefix_w = prefix.width();
    let cont_prefix = " ".repeat(prefix_w);
    let body_w = max_w.saturating_sub(prefix_w).max(8);

    let mut cur_spans = vec![Span::styled(prefix, prefix_style)];
    let mut cur_w = 0usize;
    let mut has_any_text = false;

    for (text, style) in segments {
        if text.is_empty() {
            continue;
        }
        has_any_text = true;
        let mut chunk = String::new();
        for ch in text.chars() {
            let cw = ch.width().unwrap_or(0);
            if cur_w + cw > body_w && (cur_w > 0 || !chunk.is_empty()) {
                if !chunk.is_empty() {
                    cur_spans.push(Span::styled(std::mem::take(&mut chunk), style));
                }
                out.push(Line::from(cur_spans));
                cur_spans = vec![Span::styled(cont_prefix.clone(), prefix_style)];
                cur_w = 0;
            }
            chunk.push(ch);
            cur_w += cw;
        }
        if !chunk.is_empty() {
            cur_spans.push(Span::styled(chunk, style));
        }
    }

    if !has_any_text || cur_spans.len() > 1 || out.is_empty() {
        out.push(Line::from(cur_spans));
    }
}

fn build_pkgbuild_lines(
    state: &AppState,
    pb: &PkgbuildModalState,
    max_w: u16,
) -> Vec<Line<'static>> {
    let t = &state.theme;
    let max_cols = usize::from(max_w.max(16));
    let Some(content) = pb.content.as_deref() else {
        return Vec::new();
    };
    if pb.show_diff {
        let Some(prev) = pb.previous.as_deref() else {
            let mut out = vec![Line::raw("")];
            push_prefixed_wrapped(
                &mut out,
                String::new(),
                Style::default(),
                vec![(
                    format!(
                        "No previously saved PKGBUILD baseline for '{}'.",
                        pb.pkg_name
                    ),
                    Style::default().fg(t.warning),
                )],
                max_cols,
            );
            push_prefixed_wrapped(
                &mut out,
                String::new(),
                Style::default(),
                vec![(
                    "Press [a] to save this version as the baseline for future diffs, or [d] for full source.".to_owned(),
                    t.muted_style(),
                )],
                max_cols,
            );
            return out;
        };
        let diff = crate::pkgbuild::compute_unified_diff(prev, content, 3);
        if diff.lines.is_empty() {
            let mut out = vec![Line::raw("")];
            push_prefixed_wrapped(
                &mut out,
                String::new(),
                Style::default(),
                vec![(
                    "No changes since last saved PKGBUILD baseline.".to_owned(),
                    Style::default().fg(t.success),
                )],
                max_cols,
            );
            push_prefixed_wrapped(
                &mut out,
                String::new(),
                Style::default(),
                vec![(
                    "Press [d] to view the full PKGBUILD source.".to_owned(),
                    t.muted_style(),
                )],
                max_cols,
            );
            return out;
        }
        let mut out = Vec::with_capacity(diff.lines.len() + 2);
        let summary = if diff.truncated {
            format!(
                "+{} / -{} lines (large file: replacement block)",
                diff.added, diff.removed
            )
        } else {
            format!(
                "+{} / -{} lines vs saved baseline",
                diff.added, diff.removed
            )
        };
        push_prefixed_wrapped(
            &mut out,
            String::new(),
            Style::default(),
            vec![(summary, Style::default().fg(t.info))],
            max_cols,
        );
        out.push(Line::raw(""));
        for dl in diff.lines {
            match dl.kind {
                crate::pkgbuild::DiffLineKind::HunkHeader => {
                    out.push(Line::from(Span::styled(
                        dl.text,
                        Style::default().fg(t.info).add_modifier(Modifier::BOLD),
                    )));
                }
                crate::pkgbuild::DiffLineKind::Added => {
                    let ln = dl
                        .new_lineno
                        .map_or_else(|| "    ".to_owned(), |n| format!("{n:>4}"));
                    push_prefixed_wrapped(
                        &mut out,
                        format!("    {ln} "),
                        t.muted_style(),
                        vec![(format!("+{}", dl.text), Style::default().fg(t.success))],
                        max_cols,
                    );
                }
                crate::pkgbuild::DiffLineKind::Removed => {
                    let ln = dl
                        .old_lineno
                        .map_or_else(|| "    ".to_owned(), |n| format!("{n:>4}"));
                    push_prefixed_wrapped(
                        &mut out,
                        format!("{ln}      "),
                        t.muted_style(),
                        vec![(format!("-{}", dl.text), Style::default().fg(t.danger))],
                        max_cols,
                    );
                }
                crate::pkgbuild::DiffLineKind::Context => {
                    let oln = dl
                        .old_lineno
                        .map_or_else(|| "    ".to_owned(), |n| format!("{n:>4}"));
                    let nln = dl
                        .new_lineno
                        .map_or_else(|| "    ".to_owned(), |n| format!("{n:>4}"));
                    push_prefixed_wrapped(
                        &mut out,
                        format!("{oln} {nln} "),
                        t.muted_style(),
                        vec![(format!(" {}", dl.text), Style::default().fg(t.text))],
                        max_cols,
                    );
                }
            }
        }
        return out;
    }

    let mut out = Vec::new();
    for (idx, raw_line) in content.lines().enumerate() {
        let lineno = format!("{:>4} ", idx + 1);
        let trimmed = raw_line.trim_start();
        let segments = if trimmed.starts_with('#') {
            vec![(raw_line.to_owned(), t.muted_style())]
        } else if (trimmed.contains("()") && trimmed.ends_with('{'))
            || matches!(
                trimmed.split('(').next(),
                Some("prepare" | "build" | "check" | "package" | "pkgver")
            ) && trimmed.contains("()")
        {
            vec![(
                raw_line.to_owned(),
                Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
            )]
        } else if let Some((k, v)) = raw_line.split_once('=')
            && !k.is_empty()
            && !k.trim().contains(' ')
            && k.trim()
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            vec![
                (format!("{k}="), Style::default().fg(t.info)),
                (v.to_owned(), Style::default().fg(t.text)),
            ]
        } else {
            vec![(raw_line.to_owned(), Style::default().fg(t.text))]
        };
        push_prefixed_wrapped(&mut out, lineno, t.muted_style(), segments, max_cols);
    }
    out
}

fn pkgbuild_popup_rect(area: Rect) -> Rect {
    let h = area.height.saturating_sub(2).clamp(10, 36);
    centered_rect(92, h, area)
}

/// Computes the maximum vertical scroll offset for an open `PkgbuildModalState`.
#[must_use]
pub fn pkgbuild_max_scroll(state: &AppState, pb: &PkgbuildModalState) -> usize {
    if state.viewport.0 == 0 || state.viewport.1 == 0 {
        return 0;
    }
    let area = Rect::new(0, 0, state.viewport.0, state.viewport.1);
    let popup = pkgbuild_popup_rect(area);
    let inner = rect_inner_padded(popup, 1);
    if inner.width == 0 || inner.height <= 4 {
        return 0;
    }
    let header_h = if pb.content.is_some() { 2u16 } else { 0u16 };
    let body_h = usize::from(inner.height.saturating_sub(header_h + 2));
    if body_h == 0 {
        return 0;
    }
    let lines = build_pkgbuild_lines(state, pb, inner.width);
    lines.len().saturating_sub(body_h)
}

pub(super) fn render_pkgbuild_modal(
    state: &AppState,
    pb: &PkgbuildModalState,
    area: Rect,
    buf: &mut Buffer,
) {
    let popup = pkgbuild_popup_rect(area);
    Clear.render(popup, buf);

    let t = &state.theme;
    let mode_lbl = if pb.show_diff { "DIFF" } else { "SOURCE" };
    let multi_lbl = if pb.aur_targets.len() > 1 {
        format!(" [{}/{}]", pb.target_idx + 1, pb.aur_targets.len())
    } else {
        String::new()
    };
    let title = format!(" PKGBUILD: {}{multi_lbl} [{mode_lbl}] ", pb.pkg_name);
    let block = Block::default()
        .title(Span::styled(
            title,
            Style::default().fg(t.repo_aur).add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(border_type(state))
        .border_style(t.border_style(true))
        .style(t.surface_style())
        .padding(Padding::horizontal(1));
    let inner = block.inner(popup);
    block.render(popup, buf);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let footer_h = 2u16.min(inner.height);
    let header_h = if pb.content.is_some() && inner.height > 4 {
        2u16
    } else {
        0u16
    };
    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(header_h),
            Constraint::Min(1),
            Constraint::Length(footer_h),
        ])
        .split(inner);

    if header_h > 0
        && let Some(content) = pb.content.as_deref()
    {
        let notes = crate::pkgbuild::scan_pkgbuild_notes(content);
        let mut top_spans = vec![Span::styled(
            format!(
                "{} Review carefully {} PKGBUILDs run shell code as your user.",
                state.icons.warning,
                em_dash(state)
            ),
            Style::default().fg(t.warning),
        )];
        if pb.baseline_saved {
            top_spans.push(Span::styled(
                "   [baseline saved]",
                Style::default().fg(t.success).add_modifier(Modifier::BOLD),
            ));
        }
        let note_line = if notes.is_empty() {
            Line::from(Span::styled(
                "No flagged shell patterns matched (still review manually).",
                t.muted_style(),
            ))
        } else {
            let preview: Vec<String> = notes
                .iter()
                .take(4)
                .map(|n| format!("L{}: {}", n.lineno, n.label))
                .collect();
            let extra = if notes.len() > 4 {
                format!(" (+{} more)", notes.len() - 4)
            } else {
                String::new()
            };
            Line::from(Span::styled(
                format!(
                    "Review notes ({}): {}{extra}",
                    notes.len(),
                    preview.join(", ")
                ),
                Style::default().fg(t.danger),
            ))
        };
        Paragraph::new(vec![Line::from(top_spans), note_line]).render(sections[0], buf);
    }

    if pb.loading {
        let spinner = if state.reduced_motion {
            state.icons.reduced_motion_busy
        } else {
            state.icons.spinner_frames[state.spinner_frame % state.icons.spinner_frames.len()]
        };
        Paragraph::new(vec![
            Line::raw(""),
            Line::from(vec![
                Span::styled(format!(" {spinner} "), Style::default().fg(t.info)),
                Span::styled(
                    format!("Fetching PKGBUILD for '{}'...", pb.pkg_name),
                    Style::default().fg(t.text),
                ),
            ]),
        ])
        .render(sections[1], buf);
    } else if let Some(err) = &pb.error {
        Paragraph::new(vec![
            Line::raw(""),
            Line::from(Span::styled(
                format!("{} {err}", state.icons.warning),
                Style::default().fg(t.danger),
            )),
            Line::from(Span::styled(
                "Press [r] to retry or [Esc] to close.",
                t.muted_style(),
            )),
        ])
        .wrap(Wrap { trim: false })
        .render(sections[1], buf);
    } else {
        let lines = build_pkgbuild_lines(state, pb, sections[1].width);
        let body_h = usize::from(sections[1].height);
        let max_scroll = lines.len().saturating_sub(body_h);
        let scroll = pb.scroll_offset.min(max_scroll);
        Paragraph::new(lines)
            .scroll((scroll.min(u16::MAX as usize) as u16, 0))
            .render(sections[1], buf);
    }

    let rule_ch = hrule_char(state);
    let mut hints = Vec::new();
    if pb.pending_exec_interactive.is_some() {
        let label = if pb.target_idx + 1 < pb.aur_targets.len() {
            " Approve & next  "
        } else {
            " Approve & run  "
        };
        hints.push(Span::styled("Enter", t.keycap_style(true)));
        hints.push(Span::styled(label, t.muted_style()));
    }
    hints.extend([
        Span::styled("j/k", t.keycap_style(false)),
        Span::styled(" Scroll  ", t.muted_style()),
        Span::styled("d", t.keycap_style(false)),
        Span::styled(
            if pb.show_diff { " Source  " } else { " Diff  " },
            t.muted_style(),
        ),
        Span::styled("a", t.keycap_style(false)),
        Span::styled(" Save baseline  ", t.muted_style()),
        Span::styled("r", t.keycap_style(false)),
        Span::styled(" Refetch  ", t.muted_style()),
        Span::styled("y", t.keycap_style(false)),
        Span::styled(" Copy  ", t.muted_style()),
    ]);
    if pb.aur_targets.len() > 1 && pb.pending_exec_interactive.is_none() {
        hints.push(Span::styled("[/]", t.keycap_style(false)));
        hints.push(Span::styled(" Pkg  ", t.muted_style()));
    }
    hints.push(Span::styled("Esc", t.keycap_style(false)));
    hints.push(Span::styled(
        if pb.return_confirm.is_some() {
            " Back"
        } else {
            " Close"
        },
        t.muted_style(),
    ));
    let footer_lines = vec![
        Line::from(Span::styled(
            rule_ch.repeat(usize::from(sections[2].width)),
            Style::default().fg(t.border),
        )),
        Line::from(hints),
    ];
    Paragraph::new(footer_lines).render(sections[2], buf);
}

pub(super) fn render_status_modal(
    state: &AppState,
    status: &StatusModalState,
    area: Rect,
    buf: &mut Buffer,
) {
    let popup = centered_rect(76, 22, area);
    Clear.render(popup, buf);

    let t = &state.theme;
    let block = Block::default()
        .title(Span::styled(
            " System Status & Package Metrics ",
            Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(border_type(state))
        .border_style(t.border_style(true))
        .style(t.surface_style())
        .padding(Padding::horizontal(1));
    let inner = block.inner(popup);
    block.render(popup, buf);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(2)])
        .split(inner);

    let mut lines: Vec<Line<'_>> = Vec::new();
    if status.loading && status.snapshot.is_none() {
        let spinner = if state.reduced_motion {
            state.icons.reduced_motion_busy
        } else {
            state.icons.spinner_frames[state.spinner_frame % state.icons.spinner_frames.len()]
        };
        lines.push(Line::raw(""));
        lines.push(Line::from(vec![
            Span::styled(format!(" {spinner} "), Style::default().fg(t.info)),
            Span::styled(
                "Collecting package metrics, locks, cache size, and updates...",
                Style::default().fg(t.text),
            ),
        ]));
    } else if let Some(err) = &status.error {
        lines.push(Line::raw(""));
        lines.push(Line::from(Span::styled(
            format!("{} {err}", state.icons.warning),
            Style::default().fg(t.danger),
        )));
    } else if let Some(snap) = &status.snapshot {
        let kv = |label: &'static str, value: String, color: Color| {
            Line::from(vec![
                Span::styled(format!("{label:<13}"), t.muted_style()),
                Span::styled(value, Style::default().fg(color)),
            ])
        };

        lines.push(kv("Distro", snap.distro.clone(), t.text));
        if let Some(ref k) = snap.kernel {
            lines.push(kv("Kernel", k.clone(), t.info));
        }
        lines.push(kv("Backend", snap.backend_label.clone(), t.text));
        lines.push(kv("Network", snap.network_summary.clone(), t.text_muted));
        lines.push(Line::raw(""));

        let native_val = if snap.is_arch || (snap.official > 0 && snap.foreign > 0) {
            let lbl = if snap.is_arch {
                "aur/foreign"
            } else {
                "foreign"
            };
            format!(
                "{} installed ({} official, {} {lbl})",
                snap.native_total, snap.official, snap.foreign
            )
        } else {
            format!("{} installed", snap.native_total)
        };
        lines.push(kv("Native", native_val, t.text));
        let orphan_txt = if snap.orphans > 0 {
            format!("{} orphan(s)", snap.orphans)
        } else {
            "0 orphans".to_owned()
        };
        let breakdown = if !snap.is_arch && snap.explicit == 0 && snap.deps == snap.native_total {
            orphan_txt
        } else {
            format!(
                "{} explicit, {} deps, {orphan_txt}",
                snap.explicit, snap.deps
            )
        };
        lines.push(kv(
            "Breakdown",
            breakdown,
            if snap.orphans > 0 { t.warning } else { t.text },
        ));
        if let (Some(sys), Some(usr)) = (snap.flatpak_apps_system, snap.flatpak_apps_user) {
            let mut fp = format!("{} apps ({sys} system, {usr} user)", sys + usr);
            if let Some(rt) = snap.flatpak_runtimes
                && rt > 0
            {
                fp.push_str(&format!(" · {rt} runtimes"));
            }
            lines.push(kv("Flatpak", fp, t.text));
        }
        if let Some(sn) = snap.snap_installed {
            lines.push(kv("Snap", format!("{sn} installed"), t.text));
        }
        if let Some(bytes) = snap.installed_bytes {
            let mut sz = format_bytes_iec(rig_core::ByteSize(bytes));
            if snap.measured_size_count < snap.native_total {
                sz.push_str(&format!(
                    " ({}/{} measured)",
                    snap.measured_size_count, snap.native_total
                ));
            }
            lines.push(kv("Installed Sz", sz, t.info));
        }
        if !snap.top_largest.is_empty() {
            let top: Vec<String> = snap
                .top_largest
                .iter()
                .take(3)
                .map(|(n, b)| format!("{n} ({})", format_bytes_iec(rig_core::ByteSize(*b))))
                .collect();
            lines.push(kv("Top Largest", top.join(", "), t.text_muted));
        }
        lines.push(Line::raw(""));

        let upd_val = if status.loading {
            "refreshing...".to_owned()
        } else if snap.updates_checked {
            let total = snap.updates_native.unwrap_or(0)
                + snap.updates_aur.unwrap_or(0)
                + snap.updates_flatpak.unwrap_or(0)
                + snap.updates_snap.unwrap_or(0);
            let mut parts = Vec::new();
            if let Some(n) = snap.updates_native {
                parts.push(format!("native {n}"));
            }
            if let Some(n) = snap.updates_aur {
                parts.push(format!("aur {n}"));
            }
            if let Some(n) = snap.updates_flatpak {
                parts.push(format!("flatpak {n}"));
            }
            if let Some(n) = snap.updates_snap {
                parts.push(format!("snap {n}"));
            }
            format!("{total} ({})", parts.join(", "))
        } else {
            "not checked (offline or tool unavailable)".to_owned()
        };
        let upd_color = if !snap.updates_checked || status.loading {
            t.text_muted
        } else if snap.updates_native.unwrap_or(0)
            + snap.updates_aur.unwrap_or(0)
            + snap.updates_flatpak.unwrap_or(0)
            + snap.updates_snap.unwrap_or(0)
            > 0
        {
            t.warning
        } else {
            t.success
        };
        lines.push(kv("Updates", upd_val, upd_color));
        lines.push(kv(
            "Locks",
            snap.locks_summary.clone(),
            if snap.locks_summary.starts_with("all unlocked") {
                t.success
            } else {
                t.danger
            },
        ));
        if let Some(ref cache) = snap.cache_label {
            lines.push(kv("Pkg Cache", cache.clone(), t.info));
        }
        if let Some((ref kind, count)) = snap.config_drift {
            lines.push(kv(
                "Config Drift",
                if count > 0 {
                    format!("{count} {kind} file(s) in /etc")
                } else {
                    format!("none ({kind})")
                },
                if count > 0 { t.warning } else { t.success },
            ));
        }
        if let Some(ref reb) = snap.reboot_note {
            lines.push(kv(
                "Reboot",
                reb.clone(),
                if reb.starts_with("ok") || reb.starts_with("not required") {
                    t.success
                } else {
                    t.warning
                },
            ));
        }
        if let Some(ref tx) = snap.last_tx {
            lines.push(kv("Last Tx", tx.clone(), t.text_muted));
        }
    }

    Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .render(sections[0], buf);

    let rule_ch = hrule_char(state);
    let footer_lines = vec![
        Line::from(Span::styled(
            rule_ch.repeat(usize::from(sections[1].width)),
            Style::default().fg(t.border),
        )),
        Line::from(vec![
            Span::styled("r", t.keycap_style(false)),
            Span::styled(" Refresh  ", t.muted_style()),
            Span::styled("c", t.keycap_style(false)),
            Span::styled(" Clean  ", t.muted_style()),
            Span::styled("S / Esc / q", t.keycap_style(false)),
            Span::styled(" Close", t.muted_style()),
        ]),
    ];
    Paragraph::new(footer_lines).render(sections[1], buf);
}

pub(super) fn render_clean_modal(
    state: &AppState,
    clean: &CleanModalState,
    area: Rect,
    buf: &mut Buffer,
) {
    let popup = centered_rect(78, 22, area);
    Clear.render(popup, buf);

    let t = &state.theme;
    let block = Block::default()
        .title(Span::styled(
            " Maintenance & Cleanup ",
            Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(border_type(state))
        .border_style(t.border_style(true))
        .style(t.surface_style())
        .padding(Padding::horizontal(1));
    let inner = block.inner(popup);
    block.render(popup, buf);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(2)])
        .split(inner);

    let mut lines: Vec<Line<'_>> = Vec::new();
    if clean.loading && clean.report.is_none() {
        let spinner = if state.reduced_motion {
            state.icons.reduced_motion_busy
        } else {
            state.icons.spinner_frames[state.spinner_frame % state.icons.spinner_frames.len()]
        };
        lines.push(Line::raw(""));
        lines.push(Line::from(vec![
            Span::styled(format!(" {spinner} "), Style::default().fg(t.info)),
            Span::styled(
                "Measuring caches, orphans, and reclaimable files...",
                Style::default().fg(t.text),
            ),
        ]));
    } else if let Some(err) = &clean.error {
        lines.push(Line::raw(""));
        lines.push(Line::from(Span::styled(
            format!("{} {err}", state.icons.warning),
            Style::default().fg(t.danger),
        )));
    } else if let Some(rep) = &clean.report {
        for (idx, item) in rep.items.iter().enumerate() {
            let is_sel = idx == clean.selected;
            let is_checked = clean.checked.contains(&item.id);
            let box_str = if !item.available {
                "[-]"
            } else if is_checked {
                "[x]"
            } else {
                "[ ]"
            };
            let size_str = match (item.reclaimable_bytes, item.exact_reclaimable) {
                (Some(b), true) => format_bytes_iec(rig_core::ByteSize(b)),
                (Some(b), false) => format!("{} dir", format_bytes_iec(rig_core::ByteSize(b))),
                (None, _) => "unknown".to_owned(),
            };
            let size_col = format!(
                "{size_str}{}",
                item.item_count.map_or(String::new(), |c| format!(" ({c})"))
            );
            let root_tag = if item.needs_root { " root" } else { " user" };
            let row_style = if is_sel {
                t.selection_style()
            } else if item.available {
                Style::default().fg(t.text)
            } else {
                t.muted_style()
            };
            let size_color = if is_sel {
                t.selection_fg
            } else if item.available {
                t.warning
            } else {
                t.text_muted
            };
            lines.push(Line::from(vec![
                Span::styled(format!(" {box_str} "), row_style),
                Span::styled(format!("{:<28}", item.label), row_style),
                Span::styled(format!("{size_col:<18}"), Style::default().fg(size_color)),
                Span::styled(root_tag, if is_sel { row_style } else { t.muted_style() }),
            ]));
            if is_sel && let Some(ref note) = item.note {
                lines.push(Line::from(vec![
                    Span::styled("     ", t.muted_style()),
                    Span::styled(note.clone(), t.muted_style()),
                ]));
            }
        }
        if let Some(ref sn) = rep.snap_note {
            lines.push(Line::raw(""));
            lines.push(Line::from(Span::styled(sn.clone(), t.muted_style())));
        }
    }

    Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .render(sections[0], buf);

    let rule_ch = hrule_char(state);
    let footer_lines = vec![
        Line::from(Span::styled(
            rule_ch.repeat(usize::from(sections[1].width)),
            Style::default().fg(t.border),
        )),
        Line::from(vec![
            Span::styled("Space", t.keycap_style(false)),
            Span::styled(" Toggle  ", t.muted_style()),
            Span::styled("a", t.keycap_style(false)),
            Span::styled(" All  ", t.muted_style()),
            Span::styled("Enter", t.keycap_style(false)),
            Span::styled(" Clean  ", t.muted_style()),
            Span::styled("r", t.keycap_style(false)),
            Span::styled(" Refresh  ", t.muted_style()),
            Span::styled("Esc", t.keycap_style(false)),
            Span::styled(" Close", t.muted_style()),
        ]),
    ];
    Paragraph::new(footer_lines).render(sections[1], buf);
}
