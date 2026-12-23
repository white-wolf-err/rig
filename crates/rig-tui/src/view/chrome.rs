use super::*;

fn tab_display_label(state: &AppState, bp: LayoutBreakpoint, tab: Tab) -> String {
    let active = tab == state.active_tab;
    match bp {
        LayoutBreakpoint::Narrow => {
            if active {
                format!("{} {}", tab.number(), tab.title())
            } else {
                format!("{}", tab.number())
            }
        }
        LayoutBreakpoint::Medium | LayoutBreakpoint::Wide => {
            if tab == Tab::Updates && state.counts.updates > 0 {
                format!(
                    "{} {} ({})",
                    tab.number(),
                    tab.title(),
                    state.counts.updates
                )
            } else {
                format!("{} {}", tab.number(), tab.title())
            }
        }
    }
}

pub(super) fn compute_header_tabs(
    state: &AppState,
    bp: LayoutBreakpoint,
    area: Rect,
) -> Vec<TabHit> {
    let prefix = format!(" rig {} {}   ", sep_dot(state), state.distro_label);
    let mut x = area.x.saturating_add(prefix.width() as u16);
    let max_x = area.x.saturating_add(area.width);
    let mut hits = Vec::with_capacity(Tab::ALL.len());
    for tab in Tab::ALL {
        let label = tab_display_label(state, bp, tab);
        let w = label.width() as u16;
        if x < max_x && w > 0 {
            let clipped_w = w.min(max_x - x);
            hits.push(TabHit {
                tab,
                rect: Rect::new(x, area.y, clipped_w, 1),
            });
        }
        x = x.saturating_add(w).saturating_add(3);
    }
    hits
}

pub(super) fn compute_side_by_side_search_width(state: &AppState, width: u16) -> u16 {
    let total = usize::from(width);
    let search_min = 24usize;
    let search_default = (total * 24 / 100).clamp(24, 34);
    let roomy_filter_w = filter_bar_total_width(state, false) + 4;
    let compact_filter_w = filter_bar_total_width(state, true) + 4;

    (if total >= roomy_filter_w + search_min {
        (total - roomy_filter_w).min(search_default).max(search_min)
    } else if total >= compact_filter_w + search_min {
        (total - compact_filter_w)
            .min(search_default)
            .max(search_min)
    } else {
        search_default
    }) as u16
}

struct ChipWindow {
    start_idx: usize,
    end_idx: usize,
    active_idx: usize,
    compact_mode: bool,
}

fn compute_chip_window(state: &AppState, inner_width: u16, bordered: bool) -> ChipWindow {
    let chips = &state.available_chips;
    if chips.is_empty() {
        return ChipWindow {
            start_idx: 0,
            end_idx: 0,
            active_idx: 0,
            compact_mode: false,
        };
    }
    let active_idx = chips
        .iter()
        .position(|c| c == &state.active_chip)
        .unwrap_or(0);
    let prefix_w = if bordered { 0usize } else { 6usize }; // " h/l " + " "
    let avail = usize::from(inner_width).saturating_sub(prefix_w);

    let roomy_total = filter_bar_total_width(state, false);
    let compact_mode = roomy_total > avail;
    let sep = if compact_mode { 1usize } else { 2usize };
    let total_w = if compact_mode {
        filter_bar_total_width(state, true)
    } else {
        roomy_total
    };

    let item_width =
        |idx: usize| -> usize { chips[idx].label().width() + usize::from(idx == active_idx) * 2 };

    let (start_idx, end_idx) = if total_w <= avail {
        (0, chips.len())
    } else {
        let win_budget = avail.saturating_sub(4);
        let mut s = active_idx;
        let mut e = active_idx + 1;
        let mut used = item_width(active_idx);
        while e < chips.len() {
            let next_w = sep + item_width(e);
            if used + next_w > win_budget {
                break;
            }
            used += next_w;
            e += 1;
        }
        while s > 0 {
            let prev_w = sep + item_width(s - 1);
            if used + prev_w > win_budget {
                break;
            }
            used += prev_w;
            s -= 1;
        }
        (s, e)
    };
    ChipWindow {
        start_idx,
        end_idx,
        active_idx,
        compact_mode,
    }
}

pub(super) fn compute_filter_chip_hits(
    state: &AppState,
    area: Rect,
    bordered: bool,
) -> Vec<ChipHit> {
    let inner = if bordered {
        rect_inner_padded(area, 1)
    } else {
        area
    };
    if inner.width == 0 || inner.height == 0 || state.available_chips.is_empty() {
        return Vec::new();
    }
    let win = compute_chip_window(state, inner.width, bordered);
    let sep = if win.compact_mode { 1u16 } else { 2u16 };
    let mut x = inner.x;
    if !bordered {
        x = x.saturating_add(6); // " h/l " + " "
    }
    if win.start_idx > 0 {
        x = x.saturating_add(2); // "‹ " or "< "
    }
    let max_x = inner.x.saturating_add(inner.width);
    let mut hits = Vec::with_capacity(win.end_idx - win.start_idx);
    for (idx, chip) in state
        .available_chips
        .iter()
        .enumerate()
        .take(win.end_idx)
        .skip(win.start_idx)
    {
        if idx > win.start_idx {
            x = x.saturating_add(sep);
        }
        let w = (chip.label().width() + usize::from(idx == win.active_idx) * 2) as u16;
        if x < max_x && w > 0 {
            hits.push(ChipHit {
                index: idx,
                rect: Rect::new(x, inner.y, w.min(max_x - x), 1),
            });
        }
        x = x.saturating_add(w);
    }
    hits
}

pub(super) fn render_header(state: &AppState, bp: LayoutBreakpoint, area: Rect, buf: &mut Buffer) {
    let t = &state.theme;
    buf.set_style(area, t.surface_style());

    let top_row = Rect::new(area.x, area.y, area.width, 1);

    let mut left_spans = vec![
        Span::styled(
            " rig",
            Style::default()
                .fg(t.accent)
                .bg(t.surface)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" {} {}", sep_dot(state), state.distro_label),
            Style::default().fg(t.text_muted).bg(t.surface),
        ),
        Span::styled("   ", t.surface_style()),
    ];

    for tab in Tab::ALL {
        let active = tab == state.active_tab;
        let label = tab_display_label(state, bp, tab);
        left_spans.push(Span::styled(label, t.tab_style(active)));
        left_spans.push(Span::styled("   ", t.surface_style()));
    }

    let right_spans = match bp {
        LayoutBreakpoint::Wide | LayoutBreakpoint::Medium => {
            let mut spans = Vec::new();
            if state.catalog_loading {
                let busy = if state.reduced_motion {
                    state.icons.reduced_motion_busy
                } else {
                    state.icons.spinner_frames
                        [state.spinner_frame % state.icons.spinner_frames.len()]
                };
                spans.push(Span::styled(
                    format!("{busy} syncing {} ", sep_dot(state)),
                    Style::default().fg(t.info).bg(t.surface),
                ));
            }
            if let Some((label, is_missing)) = state.source_status.aur_badge() {
                let color = if is_missing { t.warning } else { t.text_muted };
                spans.push(Span::styled(
                    format!("{label} {} ", sep_dot(state)),
                    Style::default().fg(color).bg(t.surface),
                ));
            }
            if let Some((label, is_missing)) = state.source_status.flatpak_badge() {
                let color = if is_missing { t.warning } else { t.text_muted };
                spans.push(Span::styled(
                    format!("{label} {} ", sep_dot(state)),
                    Style::default().fg(color).bg(t.surface),
                ));
            }
            if let Some((label, _)) = state.source_status.snap_badge() {
                spans.push(Span::styled(
                    format!("{label} {} ", sep_dot(state)),
                    Style::default().fg(t.text_muted).bg(t.surface),
                ));
            }
            spans.push(Span::styled(
                format!("{} pkgs ", fmt_count(state.counts.total)),
                Style::default().fg(t.text_muted).bg(t.surface),
            ));
            spans
        }
        LayoutBreakpoint::Narrow => Vec::new(),
    };

    let left_line = Line::from(left_spans);
    let right_line = Line::from(right_spans);
    let left_w = left_line.width() as u16;
    let right_w = right_line.width() as u16;

    if right_w > 0 && top_row.width > left_w + right_w + 1 {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(1), Constraint::Length(right_w)])
            .split(top_row);
        Paragraph::new(left_line).render(cols[0], buf);
        Paragraph::new(right_line).render(cols[1], buf);
    } else {
        Paragraph::new(left_line).render(top_row, buf);
    }
}

fn filter_bar_total_width(state: &AppState, compact: bool) -> usize {
    let sep = if compact { 1usize } else { 2usize };
    let labels_w: usize = state
        .available_chips
        .iter()
        .map(|c| c.label().width())
        .sum();
    let gaps = state.available_chips.len().saturating_sub(1) * sep;
    let active_pad = 2usize;
    labels_w + gaps + active_pad
}

pub(super) fn render_search(state: &AppState, _bp: LayoutBreakpoint, area: Rect, buf: &mut Buffer) {
    let t = &state.theme;
    let focused = state.focus == FocusPane::Search && state.modal.is_none();
    let has_diags = !state.parsed_query.diagnostics.is_empty();
    let border_style = if has_diags && !focused {
        Style::default().fg(t.warning)
    } else {
        t.border_style(focused)
    };
    let block = Block::default()
        .title(Span::styled(
            " Search [/] ",
            Style::default()
                .fg(if focused { t.accent } else { t.text_muted })
                .add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(border_type(state))
        .border_style(border_style)
        .style(t.bg_style())
        .padding(Padding::horizontal(1));
    let inner = block.inner(area);
    block.render(area, buf);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let input_row = Rect::new(inner.x, inner.y, inner.width, 1);
    let val = state.search_input.value();
    // Use char index (not display width) so wide/CJK characters keep the cursor aligned.
    let cursor_pos = state.search_input.cursor();
    let running_tag = if state.search_running {
        if state.reduced_motion {
            format!(" {}", state.icons.reduced_motion_busy)
        } else {
            format!(
                " {}",
                state.icons.spinner_frames[state.spinner_frame % state.icons.spinner_frames.len()]
            )
        }
    } else {
        String::new()
    };

    let (right_text, right_color) = if has_diags {
        let d_n = state.parsed_query.diagnostics.len();
        let word = if d_n == 1 { "issue" } else { "issues" };
        (format!("{d_n} {word}{running_tag}"), t.warning)
    } else if !running_tag.is_empty() {
        (running_tag.trim().to_owned(), t.info)
    } else {
        (String::new(), t.text_muted)
    };

    let right_w = (right_text.width() as u16).min(input_row.width / 2);
    let input_area = if right_w > 0 {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Min(1),
                Constraint::Length(1),
                Constraint::Length(right_w),
            ])
            .split(input_row);
        Paragraph::new(Line::from(Span::styled(
            right_text,
            Style::default().fg(right_color).bg(t.bg),
        )))
        .render(cols[2], buf);
        cols[0]
    } else {
        input_row
    };

    let mut left_spans = vec![Span::styled("> ", t.keycap_style(focused))];

    if val.is_empty() && !focused {
        let avail_p = usize::from(input_area.width).saturating_sub(2);
        let placeholder = if avail_p >= 27 {
            "type / to search packages..."
        } else if avail_p >= 19 {
            "type / to search..."
        } else {
            "search..."
        };
        left_spans.push(Span::styled(placeholder, t.muted_style()));
    } else if focused {
        let cursor_glyph = if is_ascii(state) { "_" } else { "▏" };
        let avail_w = usize::from(input_area.width).saturating_sub(3); // "> " + cursor glyph
        let (before, after) = slice_input_around_cursor(val, cursor_pos, avail_w);
        if !before.is_empty() {
            left_spans.push(Span::styled(before, Style::default().fg(t.text).bg(t.bg)));
        }
        left_spans.push(Span::styled(
            cursor_glyph,
            Style::default()
                .fg(t.accent)
                .bg(t.bg)
                .add_modifier(Modifier::BOLD),
        ));
        if !after.is_empty() {
            left_spans.push(Span::styled(after, Style::default().fg(t.text).bg(t.bg)));
        }
    } else {
        let avail_w = usize::from(input_area.width).saturating_sub(2);
        let clipped = if val.width() > avail_w {
            pad_trunc_mode(val, avail_w, is_ascii(state))
        } else {
            val.to_owned()
        };
        left_spans.push(Span::styled(clipped, Style::default().fg(t.text).bg(t.bg)));
    }

    Paragraph::new(Line::from(left_spans)).render(input_area, buf);

    // Inline active filter chips & real parser diagnostics row (only when present).
    if inner.height >= 2 {
        let chip_row = Rect::new(inner.x, inner.y + 1, inner.width, 1);
        let mut spans = Vec::new();
        let budget = usize::from(chip_row.width);
        let mut used = 0usize;

        for term in &state.parsed_query.filters {
            let fg = match term {
                FilterTerm::Repo { value, negated } => {
                    if *negated {
                        t.danger
                    } else {
                        t.repo_color(value)
                    }
                }
                FilterTerm::Status { negated, .. } => {
                    if *negated {
                        t.danger
                    } else {
                        t.success
                    }
                }
                FilterTerm::Source { negated, .. } => {
                    if *negated {
                        t.danger
                    } else {
                        t.accent
                    }
                }
                FilterTerm::Size { negated, .. } => {
                    if *negated {
                        t.danger
                    } else {
                        t.info
                    }
                }
            };
            let label = term.display_chip();
            let w = label.width() + 2;
            if used + w > budget {
                break;
            }
            spans.push(Span::styled(label, t.pill_style(fg)));
            spans.push(Span::styled("  ", t.bg_style()));
            used += w;
        }

        for diag in &state.parsed_query.diagnostics {
            let warn = format!(
                "{} {} {} {}",
                state.icons.warning,
                diag.token,
                em_dash(state),
                diag.message
            );
            let w = warn.width();
            if used + w > budget {
                let short = pad_trunc_mode(&warn, budget.saturating_sub(used), is_ascii(state));
                if !short.is_empty() {
                    spans.push(Span::styled(short, t.pill_style(t.warning)));
                }
                break;
            }
            spans.push(Span::styled(warn, t.pill_style(t.warning)));
            spans.push(Span::styled("  ", t.bg_style()));
            used += w + 2;
        }

        Paragraph::new(Line::from(spans)).render(chip_row, buf);
    }
}

/// Renders the horizontal `Filter [h/l]` chip bar with automatic windowing so the
/// active chip is always visible, with `‹` / `›` overflow hints.
pub(super) fn render_filter_bar(state: &AppState, area: Rect, bordered: bool, buf: &mut Buffer) {
    let t = &state.theme;
    let inner = if bordered {
        let block = Block::default()
            .title(Span::styled(
                " Filter [h/l] ",
                Style::default()
                    .fg(t.text_muted)
                    .add_modifier(Modifier::BOLD),
            ))
            .borders(Borders::ALL)
            .border_type(border_type(state))
            .border_style(t.border_style(false))
            .style(t.bg_style())
            .padding(Padding::horizontal(1));
        let inner = block.inner(area);
        block.render(area, buf);
        inner
    } else {
        buf.set_style(area, t.bg_style());
        area
    };

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let chips = &state.available_chips;
    if chips.is_empty() {
        return;
    }

    let win = compute_chip_window(state, inner.width, bordered);
    let active_idx = win.active_idx;
    let start_idx = win.start_idx;
    let end_idx = win.end_idx;
    let compact_mode = win.compact_mode;

    let mut spans = Vec::new();
    if !bordered {
        spans.push(Span::styled(" h/l ", t.keycap_style(false)));
        spans.push(Span::styled(" ", t.bg_style()));
    }
    if start_idx > 0 {
        let left_arrow = if is_ascii(state) { "< " } else { "‹ " };
        spans.push(Span::styled(left_arrow, t.muted_style()));
    }

    let gap_str = if compact_mode { " " } else { "  " };
    for (idx, chip) in chips.iter().enumerate().take(end_idx).skip(start_idx) {
        if idx > start_idx {
            spans.push(Span::styled(gap_str, t.bg_style()));
        }
        let is_active = idx == active_idx;
        let label = if is_active {
            format!(" {} ", chip.label())
        } else {
            chip.label().to_string()
        };
        let style = if is_active {
            if t.monochrome || t.depth == crate::theme::ColorDepth::Ansi16 {
                Style::default()
                    .fg(t.accent)
                    .add_modifier(Modifier::REVERSED | Modifier::BOLD)
            } else {
                Style::default()
                    .fg(t.surface)
                    .bg(t.accent)
                    .add_modifier(Modifier::BOLD)
            }
        } else if matches!(chip, ChipFilter::Aur) {
            Style::default().fg(t.repo_aur).bg(t.bg)
        } else if matches!(chip, ChipFilter::Flatpak | ChipFilter::Snap) {
            Style::default().fg(t.repo_thirdparty).bg(t.bg)
        } else if let ChipFilter::Repo(r) = chip {
            Style::default().fg(t.repo_color(r)).bg(t.bg)
        } else {
            Style::default().fg(t.text_muted).bg(t.bg)
        };
        spans.push(Span::styled(label, style));
    }

    if end_idx < chips.len() {
        let right_arrow = if is_ascii(state) { " >" } else { " ›" };
        spans.push(Span::styled(right_arrow, t.muted_style()));
    }

    let y_row = if inner.height >= 2 {
        Rect::new(inner.x, inner.y, inner.width, 1)
    } else {
        inner
    };
    Paragraph::new(Line::from(spans)).render(y_row, buf);
}

pub(super) fn slice_input_around_cursor(
    val: &str,
    cursor_char: usize,
    avail_w: usize,
) -> (String, String) {
    if avail_w == 0 {
        return (String::new(), String::new());
    }
    let chars: Vec<char> = val.chars().collect();
    let cur = cursor_char.min(chars.len());
    let right_reserve = if cur < chars.len() {
        chars[cur].width().unwrap_or(0).min(avail_w)
    } else {
        0
    };
    let left_budget = avail_w.saturating_sub(right_reserve);
    let mut start = cur;
    let mut left_w = 0usize;
    // Grow backward from cursor to keep the typing point visible within left_budget.
    while start > 0 {
        let cw = chars[start - 1].width().unwrap_or(0);
        if left_w + cw > left_budget {
            break;
        }
        left_w += cw;
        start -= 1;
    }
    let mut end = cur;
    let mut used_w = left_w;
    while end < chars.len() {
        let cw = chars[end].width().unwrap_or(0);
        if used_w + cw > avail_w {
            break;
        }
        used_w += cw;
        end += 1;
    }
    // If right side didn't need all reserved width, expand left back out.
    while start > 0 {
        let cw = chars[start - 1].width().unwrap_or(0);
        if used_w + cw > avail_w {
            break;
        }
        used_w += cw;
        start -= 1;
    }
    let before: String = chars[start..cur].iter().collect();
    let after: String = chars[cur..end].iter().collect();
    (before, after)
}

pub(super) fn render_footer(state: &AppState, _bp: LayoutBreakpoint, area: Rect, buf: &mut Buffer) {
    let t = &state.theme;
    buf.set_style(area, t.surface_style());

    let (right_text_raw, right_style) = if let Some(notice) = &state.status_notice {
        let lower = notice.to_ascii_lowercase();
        let color = if lower.contains("fail")
            || lower.contains("error")
            || lower.contains("locked")
            || lower.contains("cannot")
        {
            t.danger
        } else if lower.contains("warn") || lower.contains("confirm") || lower.contains("prohibit")
        {
            t.warning
        } else {
            t.info
        };
        (format!(" {notice} "), t.pill_style(color))
    } else if !state.marked.is_empty() {
        let n = state.marked.len();
        let txt = match state.queue_size_cache {
            Some(sz) => format!(" {n} queued {} {} ", sep_dot(state), format_bytes_iec(sz)),
            None => format!(" {n} queued "),
        };
        (txt, t.pill_style(t.accent_alt))
    } else {
        (
            "0 queued ".to_owned(),
            Style::default().fg(t.text_muted).bg(t.surface),
        )
    };

    let max_right_w = usize::from(area.width / 2);
    let right_text = if right_text_raw.width() > max_right_w && max_right_w >= 3 {
        let inner_trimmed = right_text_raw.trim();
        format!(
            " {} ",
            pad_trunc_mode(inner_trimmed, max_right_w - 2, is_ascii(state))
        )
    } else {
        right_text_raw
    };
    let right_w = (right_text.width() as u16).min(area.width / 2);
    let left_budget = usize::from(area.width.saturating_sub(right_w.saturating_add(2)));

    let km = &state.keymap;
    let key_or = |action: Action, default: &'static str| -> String {
        if km.has_override(action) {
            km.label_for_action(action).unwrap_or(default).to_owned()
        } else {
            default.to_owned()
        }
    };
    let pair_or = |a: Action, b: Action, default: &'static str| -> String {
        if km.has_override(a) || km.has_override(b) {
            format!(
                "{}/{}",
                km.label_for_action(a).unwrap_or("?"),
                km.label_for_action(b).unwrap_or("?")
            )
        } else {
            default.to_owned()
        }
    };

    let (leading, pinned) = if state.focus == FocusPane::Search && state.modal.is_none() {
        (
            vec![
                ("Enter".to_owned(), "apply"),
                (key_or(Action::BackOut, "Esc"), "list"),
                ("Ctrl+W".to_owned(), "del word"),
                ("Ctrl+U".to_owned(), "clear"),
                (key_or(Action::NextTab, "Tab"), "tab"),
            ],
            vec![(key_or(Action::ToggleHelp, "?"), "help")],
        )
    } else {
        (
            vec![
                (pair_or(Action::MoveDown, Action::MoveUp, "j/k"), "move"),
                (key_or(Action::FocusSearch, "/"), "search"),
                (
                    pair_or(Action::PrevFilter, Action::NextFilter, "h/l"),
                    "filter",
                ),
                (key_or(Action::ToggleMark, "Space"), "select"),
                (
                    pair_or(Action::ScrollDetailDown, Action::ScrollDetailUp, "J/K"),
                    "scroll info",
                ),
                (key_or(Action::NextTab, "Tab"), "tab"),
                (key_or(Action::SystemUpgrade, "u"), "upgrade"),
                (key_or(Action::CycleTheme, "t"), "theme"),
            ],
            vec![
                (key_or(Action::ToggleHelp, "?"), "help"),
                (key_or(Action::Quit, "q"), "quit"),
            ],
        )
    };

    // Prioritize pinned hints (`? help`, `q quit`) so narrow footers always expose help and quit.
    let hint_width = |items: &[(String, &str)], compact: bool| -> usize {
        items
            .iter()
            .enumerate()
            .map(|(i, (k, lbl))| {
                usize::from(i > 0) * 2 + k.width() + if compact { 0 } else { 1 + lbl.width() }
            })
            .sum()
    };
    let pinned_full_w = hint_width(&pinned, false);
    let pinned_compact_w = hint_width(&pinned, true);
    let (pinned_compact, pinned_w) = if pinned_full_w < left_budget {
        (false, pinned_full_w)
    } else if pinned_compact_w < left_budget {
        (true, pinned_compact_w)
    } else {
        (true, 0)
    };

    let mut chosen_leading: Vec<&(String, &str)> = Vec::new();
    let mut used_w: usize = 1;
    let leading_budget = if pinned_w > 0 {
        left_budget.saturating_sub(pinned_w + 2)
    } else {
        left_budget
    };
    for (idx, item) in leading.iter().enumerate() {
        let sep_w = usize::from(idx > 0) * 2;
        let item_w = sep_w + item.0.width() + 1 + item.1.width();
        if used_w + item_w > leading_budget {
            break;
        }
        chosen_leading.push(item);
        used_w += item_w;
    }

    let mut spans = vec![Span::styled(" ", t.surface_style())];
    let mut emitted = 0usize;
    for (key, label) in chosen_leading {
        if emitted > 0 {
            spans.push(Span::styled("  ", t.surface_style()));
        }
        spans.push(Span::styled(key.clone(), t.keycap_style(true)));
        spans.push(Span::styled(
            format!(" {label}"),
            Style::default().fg(t.text_muted).bg(t.surface),
        ));
        emitted += 1;
    }
    if pinned_w > 0 {
        for (key, label) in &pinned {
            if emitted > 0 {
                spans.push(Span::styled("  ", t.surface_style()));
            }
            spans.push(Span::styled(key.clone(), t.keycap_style(true)));
            if !pinned_compact {
                spans.push(Span::styled(
                    format!(" {label}"),
                    Style::default().fg(t.text_muted).bg(t.surface),
                ));
            }
            emitted += 1;
        }
    }

    let left_line = Line::from(spans);
    if area.width > right_w + 10 {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Min(1),
                Constraint::Length(1),
                Constraint::Length(right_w),
            ])
            .split(area);
        Paragraph::new(left_line).render(cols[0], buf);
        Paragraph::new(Line::from(Span::styled(right_text, right_style))).render(cols[2], buf);
    } else {
        Paragraph::new(left_line).render(area, buf);
    }
}
