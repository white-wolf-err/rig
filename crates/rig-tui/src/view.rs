use std::collections::BTreeSet;

use ratatui_core::buffer::Buffer;
use ratatui_core::layout::{Constraint, Direction, Layout, Rect};
use ratatui_core::style::{Modifier, Style};
use ratatui_core::terminal::Frame;
use ratatui_core::text::{Line, Span};
use ratatui_core::widgets::Widget;
use ratatui_widgets::block::{Block, Padding};
use ratatui_widgets::borders::{BorderType, Borders};
use ratatui_widgets::clear::Clear;
use ratatui_widgets::paragraph::{Paragraph, Wrap};
use rig_core::{IconMode, PkgKey, Tab, format_bytes_compact, format_bytes_iec};
use unicode_width::UnicodeWidthStr;

use crate::keymap::{footer_hints, help_sections};
use crate::progress_view::render_exec_modal;
use crate::state::{AppState, ConfirmModalState, FocusPane, ModalState, PasswordModalState};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutBreakpoint {
    Wide,
    Medium,
    Narrow,
}

impl LayoutBreakpoint {
    #[must_use]
    pub const fn from_width(width: u16) -> Self {
        if width >= 120 {
            Self::Wide
        } else if width >= 80 {
            Self::Medium
        } else {
            Self::Narrow
        }
    }
}

/// Pure immediate-mode Ratatui renderer (`view(&AppState, &mut Frame)`).
/// Never mutates state or touches filesystem/processes.
pub fn view(state: &AppState, frame: &mut Frame<'_>) {
    let area = frame.area();
    if area.width == 0 || area.height == 0 {
        return;
    }

    // Paint base background across the viewport for consistent theme surface contrast.
    frame.buffer_mut().set_style(area, state.theme.bg_style());

    let bp = LayoutBreakpoint::from_width(area.width);
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3), // Header + tabs
            Constraint::Length(3), // Always-visible search bar
            Constraint::Min(3),    // Body
            Constraint::Length(1), // Footer key hints
        ])
        .split(area);

    render_header(state, bp, rows[0], frame.buffer_mut());
    render_search(state, bp, rows[1], frame.buffer_mut());
    render_body(state, bp, rows[2], frame.buffer_mut());
    render_footer(state, bp, rows[3], frame.buffer_mut());

    if let Some(modal) = &state.modal {
        match modal {
            ModalState::Help => render_help_modal(state, rows[2], frame.buffer_mut()),
            ModalState::DetailOverlay => {
                if bp != LayoutBreakpoint::Wide {
                    render_detail_overlay(state, rows[2], frame.buffer_mut());
                }
            }
            ModalState::Confirm(confirm) => {
                render_confirm_modal(state, confirm, area, frame.buffer_mut());
            }
            ModalState::Password(pw) => {
                render_password_modal(state, pw, area, frame.buffer_mut());
            }
            ModalState::Exec(exec) => render_exec_modal(
                exec,
                &state.theme,
                &state.icons,
                state.reduced_motion,
                area,
                frame.buffer_mut(),
            ),
        }
    }
}

fn border_type(state: &AppState) -> BorderType {
    if state.icons.kind == IconMode::Ascii {
        BorderType::Plain
    } else {
        BorderType::Rounded
    }
}

fn render_header(state: &AppState, bp: LayoutBreakpoint, area: Rect, buf: &mut Buffer) {
    let t = &state.theme;
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(border_type(state))
        .border_style(t.border_style(false))
        .style(t.surface_style())
        .padding(Padding::horizontal(1));
    let inner = block.inner(area);
    block.render(area, buf);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let mut spans = vec![
        Span::styled(
            "rig v2",
            Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
        ),
        Span::styled("  ", t.surface_style()),
    ];

    for tab in Tab::ALL {
        let active = tab == state.active_tab;
        let label = match bp {
            LayoutBreakpoint::Narrow => format!("[{}]", tab.number()),
            LayoutBreakpoint::Medium | LayoutBreakpoint::Wide => {
                format!(" {} {} ", tab.number(), tab.title())
            }
        };
        let styled_label = if bp == LayoutBreakpoint::Narrow && !active {
            format!(" {} ", tab.number())
        } else {
            label
        };
        spans.push(Span::styled(styled_label, t.tab_style(active)));
        spans.push(Span::styled(" ", t.surface_style()));
    }

    let right_text = match bp {
        LayoutBreakpoint::Wide => {
            if state.catalog_loading {
                format!("{} · syncing...", state.distro_label)
            } else {
                format!(
                    "{} · {} pkgs",
                    state.distro_label,
                    state.catalog.packages.len()
                )
            }
        }
        LayoutBreakpoint::Medium => format!("{}", state.distro_label),
        LayoutBreakpoint::Narrow => String::new(),
    };

    let left_line = Line::from(spans);
    let left_w = left_line.width() as u16;

    let right_w = right_text.width() as u16;
    if !right_text.is_empty() && inner.width > left_w + right_w + 2 {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(1), Constraint::Length(right_w)])
            .split(inner);
        Paragraph::new(left_line).render(cols[0], buf);
        Paragraph::new(Span::styled(right_text, t.muted_style())).render(cols[1], buf);
    } else {
        Paragraph::new(left_line).render(inner, buf);
    }
}

fn render_search(state: &AppState, bp: LayoutBreakpoint, area: Rect, buf: &mut Buffer) {
    let t = &state.theme;
    let focused = state.focus == FocusPane::Search && state.modal.is_none();
    let block = Block::default()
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

    let prefix = if focused { "Search > / " } else { "Search: / " };
    let val = state.search_input.value();
    let running_tag = if state.search_running { " *" } else { "" };
    let right_chip = match bp {
        LayoutBreakpoint::Wide => {
            if state.parsed_query.is_empty() {
                format!(
                    "[{} / {} pkgs{running_tag}]",
                    state.filtered.len(),
                    state.catalog.packages.len()
                )
            } else {
                format!(
                    "[{} filters · {} matches{running_tag}]",
                    state.parsed_query.filters.len(),
                    state.filtered.len()
                )
            }
        }
        LayoutBreakpoint::Medium | LayoutBreakpoint::Narrow => {
            format!("[{} pkgs]", state.filtered.len())
        }
    };

    let query_span = if val.is_empty() && !focused {
        let placeholder = match bp {
            LayoutBreakpoint::Wide => {
                "type / to search packages or filters (repo:, status:, size:)"
            }
            LayoutBreakpoint::Medium => "type / to filter (repo:, status:, size:)",
            LayoutBreakpoint::Narrow => "type / to search",
        };
        Span::styled(placeholder, t.muted_style())
    } else if focused {
        Span::styled(format!("{val}_"), Style::default().fg(t.text))
    } else {
        Span::styled(val, Style::default().fg(t.text))
    };

    let chip_w = (right_chip.width() as u16).min(inner.width / 2);
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(chip_w),
        ])
        .split(inner);

    let left = Line::from(vec![
        Span::styled(
            prefix,
            Style::default()
                .fg(if focused { t.accent } else { t.text_muted })
                .add_modifier(Modifier::BOLD),
        ),
        query_span,
    ]);
    Paragraph::new(left).render(cols[0], buf);
    Paragraph::new(Line::from(Span::styled(right_chip, t.muted_style()))).render(cols[2], buf);
}

fn render_body(state: &AppState, bp: LayoutBreakpoint, area: Rect, buf: &mut Buffer) {
    match bp {
        LayoutBreakpoint::Wide => {
            let cols = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Percentage(58), Constraint::Percentage(42)])
                .split(area);
            render_package_list(state, bp, cols[0], buf);
            render_detail_pane(state, cols[1], buf, false);
        }
        LayoutBreakpoint::Medium | LayoutBreakpoint::Narrow => {
            render_package_list(state, bp, area, buf);
        }
    }
}

fn render_package_list(state: &AppState, bp: LayoutBreakpoint, area: Rect, buf: &mut Buffer) {
    let t = &state.theme;
    let focused = state.focus == FocusPane::List && state.modal.is_none();
    let title = format!(" {} ({}) ", state.active_tab.title(), state.filtered.len());
    let block = Block::default()
        .title(Span::styled(
            title,
            Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
        ))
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
        .map(|r| r.repo.len())
        .max()
        .unwrap_or(10);
    let (name_w, ver_w, size_w, repo_w) = column_widths(bp, inner_w, max_repo_len);

    let header_line = match bp {
        LayoutBreakpoint::Wide | LayoutBreakpoint::Medium => Line::from(vec![
            Span::styled("ST ", t.muted_style()),
            Span::styled(pad_trunc("PACKAGE", name_w), t.muted_style()),
            Span::styled(" ", t.muted_style()),
            Span::styled(pad_trunc("VERSION", ver_w), t.muted_style()),
            Span::styled(" ", t.muted_style()),
            Span::styled(pad_trunc("SIZE", size_w), t.muted_style()),
            Span::styled(" ", t.muted_style()),
            Span::styled(pad_trunc("REPO", repo_w), t.muted_style()),
        ]),
        LayoutBreakpoint::Narrow => Line::from(vec![
            Span::styled("ST ", t.muted_style()),
            Span::styled(pad_trunc("PACKAGE", name_w), t.muted_style()),
            Span::styled(" ", t.muted_style()),
            Span::styled(pad_trunc("REPO", repo_w), t.muted_style()),
        ]),
    };

    let divider_char = if state.icons.kind == IconMode::Ascii {
        "-"
    } else {
        "─"
    };
    let divider_line = Line::from(Span::styled(
        divider_char.repeat(inner_w.min(160)),
        Style::default().fg(t.border),
    ));

    let mut remove_chip_line: Option<Line<'_>> = None;
    if state.active_tab == Tab::Remove {
        let mut chip_spans = Vec::new();
        for filter in crate::state::RemoveFilter::ALL {
            let active = filter == state.remove_filter;
            chip_spans.push(Span::styled(
                format!(" {} ", filter.label()),
                t.tab_style(active),
            ));
            chip_spans.push(Span::styled(" ", t.bg_style()));
        }
        chip_spans.push(Span::styled("[f Filter]", t.muted_style()));
        remove_chip_line = Some(Line::from(chip_spans));
    }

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
        let mut lines = Vec::new();
        if let Some(chip) = remove_chip_line {
            lines.push(chip);
        }
        lines.extend([
            header_line,
            divider_line,
            Line::raw(""),
            Line::from(vec![
                Span::styled(
                    format!("{} ", state.icons.pending),
                    Style::default().fg(t.info),
                ),
                Span::styled(empty_hint, t.muted_style()),
            ]),
            Line::from(Span::styled(
                format!("  Active backends: {}", state.backends_label),
                t.muted_style(),
            )),
        ]);
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .render(inner, buf);
        return;
    }

    if state.filtered.is_empty() {
        let empty_msg = match state.active_tab {
            Tab::Install => "No packages match current search filters (Esc to clear).",
            Tab::Remove => "No installed packages match current filters.",
            Tab::Updates => "System is up to date (0 pending updates matching filters).",
        };
        let mut lines = Vec::new();
        if let Some(chip) = remove_chip_line {
            lines.push(chip);
        }
        lines.extend([
            header_line,
            divider_line,
            Line::raw(""),
            Line::from(vec![
                Span::styled(
                    format!("{} ", state.icons.installed),
                    Style::default().fg(t.success),
                ),
                Span::styled(empty_msg, t.muted_style()),
            ]),
        ]);
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .render(inner, buf);
        return;
    }

    let extra_header = usize::from(remove_chip_line.is_some());
    let rows_avail = usize::from(inner.height).saturating_sub(2 + extra_header);
    let mut lines = Vec::with_capacity(rows_avail + 2 + extra_header);
    if let Some(chip) = remove_chip_line {
        lines.push(chip);
    }
    lines.push(header_line);
    lines.push(divider_line);

    if rows_avail > 0 {
        let selected = state.selected_idx.unwrap_or(0);
        let total = state.filtered.len();
        let scroll_start = if selected >= rows_avail {
            selected + 1 - rows_avail
        } else {
            0
        }
        .min(total.saturating_sub(rows_avail));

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

            let (st_glyph, st_color) = if is_marked {
                ("*", t.accent_alt)
            } else if pkg.has_update {
                (state.icons.upgradable, t.warning)
            } else if pkg.installed {
                (state.icons.installed, t.success)
            } else {
                (" ", t.text_muted)
            };

            let base_style = if is_selected {
                t.selection_style()
            } else {
                t.bg_style()
            };
            let st_style = if is_selected {
                t.selection_style()
            } else {
                Style::default().fg(st_color).bg(t.bg)
            };
            let repo_style = if is_selected {
                t.selection_style()
            } else {
                t.repo_badge_style(&pkg.key.repo).bg(t.bg)
            };
            let muted_row = if is_selected {
                t.selection_style()
            } else {
                t.muted_style().bg(t.bg)
            };

            let mut row_spans = Vec::new();
            row_spans.push(Span::styled(format!("{st_glyph}  "), st_style));

            let name_padded = pad_trunc(pkg.key.name.as_str(), name_w);
            if let Some(hl) = state.match_highlights.get(&pkg_idx) {
                let hl_style = if is_selected {
                    Style::default()
                        .fg(t.accent_alt)
                        .bg(t.selection_bg)
                        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
                } else {
                    Style::default()
                        .fg(t.accent_alt)
                        .bg(t.bg)
                        .add_modifier(Modifier::BOLD)
                };
                row_spans.extend(highlight_spans(&name_padded, hl, base_style, hl_style));
            } else {
                row_spans.push(Span::styled(name_padded, base_style));
            }

            match bp {
                LayoutBreakpoint::Wide | LayoutBreakpoint::Medium => {
                    let ver_display = if pkg.has_update {
                        if let Some(iv) = &pkg.installed_version {
                            format!("{iv} -> {}", pkg.version)
                        } else {
                            pkg.version.to_string()
                        }
                    } else {
                        pkg.version.to_string()
                    };
                    let size_display = pkg
                        .installed_size
                        .or(pkg.download_size)
                        .map_or_else(|| "—".to_owned(), format_bytes_compact);
                    row_spans.push(Span::styled(" ", base_style));
                    row_spans.push(Span::styled(pad_trunc(&ver_display, ver_w), muted_row));
                    row_spans.push(Span::styled(" ", base_style));
                    row_spans.push(Span::styled(pad_trunc(&size_display, size_w), muted_row));
                    row_spans.push(Span::styled(" ", base_style));
                    row_spans.push(Span::styled(
                        pad_trunc(pkg.key.repo.as_str(), repo_w),
                        repo_style,
                    ));
                }
                LayoutBreakpoint::Narrow => {
                    row_spans.push(Span::styled(" ", base_style));
                    row_spans.push(Span::styled(
                        pad_trunc(pkg.key.repo.as_str(), repo_w),
                        repo_style,
                    ));
                }
            }

            lines.push(Line::from(row_spans).style(base_style));
        }
    }

    Paragraph::new(lines).render(inner, buf);
}

fn column_widths(
    bp: LayoutBreakpoint,
    inner_w: usize,
    max_repo_len: usize,
) -> (usize, usize, usize, usize) {
    match bp {
        LayoutBreakpoint::Wide | LayoutBreakpoint::Medium => {
            let fixed = 3 + 3; // ST + spaces
            let avail = inner_w.saturating_sub(fixed);
            let repo_w = max_repo_len.clamp(8, 18).min(avail / 3).max(6);
            let size_w = 9.min(avail / 6).max(6);
            let ver_w = 16.min(avail / 3).max(8);
            let name_w = avail.saturating_sub(repo_w + size_w + ver_w).max(10);
            (name_w, ver_w, size_w, repo_w)
        }
        LayoutBreakpoint::Narrow => {
            let fixed = 3 + 1;
            let avail = inner_w.saturating_sub(fixed);
            let repo_w = max_repo_len.clamp(6, 12).min(avail / 3).max(6);
            let name_w = avail.saturating_sub(repo_w).max(10);
            (name_w, 0, 0, repo_w)
        }
    }
}

fn pad_trunc(s: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let char_count = s.chars().count();
    if char_count > width {
        let mut out: String = s.chars().take(width.saturating_sub(1)).collect();
        out.push('…');
        out
    } else {
        let mut out = String::with_capacity(width);
        out.push_str(s);
        for _ in char_count..width {
            out.push(' ');
        }
        out
    }
}

fn highlight_spans(
    text: &str,
    indices: &[u32],
    normal: Style,
    highlighted: Style,
) -> Vec<Span<'static>> {
    let idx_set: BTreeSet<usize> = indices.iter().map(|&i| i as usize).collect();
    let mut spans = Vec::new();
    let mut chunk = String::new();
    let mut cur_hl = false;

    for (ci, ch) in text.chars().enumerate() {
        let want_hl = idx_set.contains(&ci);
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

fn render_detail_pane(state: &AppState, area: Rect, buf: &mut Buffer, is_overlay: bool) {
    let t = &state.theme;
    let title = if is_overlay {
        " Package Detail [Esc Close] "
    } else {
        " Detail "
    };
    let block = Block::default()
        .title(Span::styled(
            title,
            Style::default()
                .fg(t.accent_alt)
                .add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(border_type(state))
        .border_style(t.border_style(is_overlay))
        .style(if is_overlay {
            t.surface_style()
        } else {
            t.bg_style()
        })
        .padding(Padding::horizontal(1));
    let inner = block.inner(area);
    block.render(area, buf);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let Some((_, pkg)) = state.selected_package() else {
        let lines = vec![
            Line::from(Span::styled(
                "No package selected",
                Style::default().fg(t.text).add_modifier(Modifier::BOLD),
            )),
            Line::raw(""),
            Line::from(Span::styled(
                "Select a package once catalog sync is active to inspect version, sizes, dependencies, and status.",
                t.muted_style(),
            )),
            Line::raw(""),
            Line::from(vec![
                Span::styled("Theme: ", t.muted_style()),
                Span::styled(&state.theme.display_name, Style::default().fg(t.info)),
            ]),
            Line::from(vec![
                Span::styled("Motion: ", t.muted_style()),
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

    let mut flags = Vec::new();
    if pkg.installed {
        flags.push("installed");
    }
    if pkg.explicit {
        flags.push("explicit");
    }
    if pkg.orphan {
        flags.push("orphan");
    }
    if pkg.foreign {
        flags.push("foreign");
    }
    if pkg.has_update {
        flags.push("update");
    }
    let flags_str = if flags.is_empty() {
        "available".to_owned()
    } else {
        flags.join(", ")
    };

    let dl_str = pkg
        .download_size
        .map_or_else(|| "unknown".to_owned(), format_bytes_iec);
    let inst_str = pkg
        .installed_size
        .map_or_else(|| "unknown".to_owned(), format_bytes_iec);

    let mut lines = vec![
        Line::from(vec![
            Span::styled(
                format!("{}/", pkg.key.repo),
                t.repo_badge_style(&pkg.key.repo),
            ),
            Span::styled(
                pkg.key.name.as_str(),
                Style::default().fg(t.text).add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(vec![
            Span::styled("Version: ", t.muted_style()),
            Span::styled(
                if let Some(iv) = &pkg.installed_version {
                    if pkg.has_update {
                        format!("{iv} -> {}", pkg.version)
                    } else {
                        iv.to_string()
                    }
                } else {
                    pkg.version.to_string()
                },
                Style::default().fg(t.info),
            ),
        ]),
        Line::from(vec![
            Span::styled("State:   ", t.muted_style()),
            Span::styled(flags_str, Style::default().fg(t.text)),
        ]),
        Line::from(vec![
            Span::styled("Sizes:   ", t.muted_style()),
            Span::styled(
                format!("download {dl_str} · installed {inst_str}"),
                Style::default().fg(t.text),
            ),
        ]),
    ];

    if !pkg.desc.is_empty() {
        lines.push(Line::raw(""));
        lines.push(Line::from(Span::styled(
            pkg.desc.as_str(),
            Style::default().fg(t.text),
        )));
    }

    lines.push(Line::raw(""));
    if let Some(detail) = state.detail_cache.get(&pkg.key) {
        if let Some(lic) = &detail.license {
            lines.push(Line::from(vec![
                Span::styled("License:  ", t.muted_style()),
                Span::styled(lic.as_str(), Style::default().fg(t.text)),
            ]));
        }
        if let Some(url) = &detail.url {
            lines.push(Line::from(vec![
                Span::styled("URL:      ", t.muted_style()),
                Span::styled(url.as_str(), Style::default().fg(t.info)),
            ]));
        }
        if let Some(maint) = &detail.maintainer {
            lines.push(Line::from(vec![
                Span::styled("Packager: ", t.muted_style()),
                Span::styled(maint.as_str(), Style::default().fg(t.text)),
            ]));
        }
        if !detail.depends.is_empty() {
            let deps: Vec<&str> = detail.depends.iter().take(12).map(|s| s.as_str()).collect();
            let suffix = if detail.depends.len() > 12 {
                format!(" (+{} more)", detail.depends.len() - 12)
            } else {
                String::new()
            };
            lines.push(Line::from(vec![
                Span::styled("Depends:  ", t.muted_style()),
                Span::styled(
                    format!("{}{suffix}", deps.join(", ")),
                    Style::default().fg(t.text),
                ),
            ]));
        }
        if !detail.conflicts.is_empty() {
            let conflicts: Vec<&str> = detail.conflicts.iter().map(|s| s.as_str()).collect();
            lines.push(Line::from(vec![
                Span::styled("Conflicts:", t.muted_style()),
                Span::styled(conflicts.join(", "), Style::default().fg(t.warning)),
            ]));
        }
    } else if state.detail_loading.as_ref() == Some(&pkg.key) {
        lines.push(Line::from(Span::styled(
            "Loading package details...",
            t.muted_style(),
        )));
    }

    Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .render(inner, buf);
}

fn render_footer(state: &AppState, _bp: LayoutBreakpoint, area: Rect, buf: &mut Buffer) {
    let t = &state.theme;
    buf.set_style(area, t.surface_style());

    let right = if let Some(notice) = &state.status_notice {
        notice.clone()
    } else {
        format!("{} queued", state.marked.len())
    };
    let right_w = (right.width() as u16).min(area.width / 3);
    let left_budget = area.width.saturating_sub(right_w.saturating_add(2));

    let hints = footer_hints();
    let mut spans = Vec::new();
    let mut used_w: usize = 0;
    for binding in hints {
        let sep_w = if spans.is_empty() { 0 } else { 2 };
        let item_w = sep_w + binding.keys_label.width() + 1 + binding.short_label.width();
        if used_w + item_w > usize::from(left_budget) {
            break;
        }
        if sep_w > 0 {
            spans.push(Span::styled("  ", t.surface_style()));
        }
        spans.push(Span::styled(
            binding.keys_label,
            Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(
            format!(" {}", binding.short_label),
            t.muted_style(),
        ));
        used_w += item_w;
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
        Paragraph::new(Line::from(Span::styled(right, Style::default().fg(t.info))))
            .render(cols[2], buf);
    } else {
        Paragraph::new(left_line).render(area, buf);
    }
}

fn render_confirm_modal(
    state: &AppState,
    confirm: &ConfirmModalState,
    area: Rect,
    buf: &mut Buffer,
) {
    let popup = centered_rect(82, 18, area);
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
    let title = format!(" Confirm Transaction Plan ({total_ops} {noun}) ");
    let block = Block::default()
        .title(Span::styled(
            title,
            Style::default()
                .fg(
                    if confirm.requires_confirm_word() || !confirm.plan.conflicts.is_empty() {
                        t.danger
                    } else {
                        t.accent
                    },
                )
                .add_modifier(Modifier::BOLD),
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

    let mut lines = Vec::new();
    if !confirm.protected_targets.is_empty() {
        lines.push(Line::from(Span::styled(
            format!("{} PROTECTED PACKAGE WARNING", state.icons.warning),
            Style::default().fg(t.danger).add_modifier(Modifier::BOLD),
        )));
        let names = format_pkg_key_list(&confirm.protected_targets, 6);
        lines.push(Line::from(Span::styled(
            format!("Protected target(s): {names}"),
            Style::default().fg(t.warning),
        )));
    }

    if !confirm.plan.conflicts.is_empty() {
        for c in confirm.plan.conflicts.iter().take(4) {
            lines.push(Line::from(Span::styled(
                c.as_str(),
                Style::default().fg(t.danger),
            )));
        }
    }

    if !confirm.plan.to_install.is_empty() {
        lines.push(Line::from(vec![
            Span::styled(
                format!("Install ({}): ", confirm.plan.to_install.len()),
                Style::default().fg(t.success).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format_pkg_key_list(&confirm.plan.to_install, 8),
                Style::default().fg(t.text),
            ),
        ]));
    }
    if !confirm.plan.to_upgrade.is_empty() {
        lines.push(Line::from(vec![
            Span::styled(
                format!("Upgrade ({}): ", confirm.plan.to_upgrade.len()),
                Style::default().fg(t.warning).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format_pkg_key_list(&confirm.plan.to_upgrade, 8),
                Style::default().fg(t.text),
            ),
        ]));
    }
    if !confirm.plan.to_remove.is_empty() {
        lines.push(Line::from(vec![
            Span::styled(
                format!("Remove ({}):  ", confirm.plan.to_remove.len()),
                Style::default().fg(t.danger).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format_pkg_key_list(&confirm.plan.to_remove, 8),
                Style::default().fg(t.text),
            ),
        ]));
    }

    let dl_txt = confirm
        .plan
        .download_size
        .map_or_else(|| "unknown".to_owned(), format_bytes_iec);
    lines.push(Line::raw(""));
    lines.push(Line::from(vec![
        Span::styled("Download size: ", t.muted_style()),
        Span::styled(dl_txt, Style::default().fg(t.info)),
    ]));

    if confirm.requires_confirm_word() {
        lines.push(Line::raw(""));
        lines.push(Line::from(vec![
            Span::styled(
                "Type exact CONFIRM to enable removal: ",
                Style::default().fg(t.warning).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{}_", confirm.confirm_input.value()),
                Style::default().fg(t.text).add_modifier(Modifier::BOLD),
            ),
        ]));
    }

    lines.push(Line::raw(""));
    let confirm_hint = if !confirm.plan.conflicts.is_empty() {
        "[Blocked by conflicts]   Esc Cancel"
    } else if confirm.can_confirm() {
        "Enter Confirm   i Interactive PTY   Esc Cancel"
    } else {
        "[Confirm disabled until CONFIRM typed]   Esc Cancel"
    };
    lines.push(Line::from(Span::styled(confirm_hint, t.muted_style())));

    Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .render(inner, buf);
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

fn render_password_modal(state: &AppState, pw: &PasswordModalState, area: Rect, buf: &mut Buffer) {
    let popup = centered_rect(64, 10, area);
    Clear.render(popup, buf);

    let t = &state.theme;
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

    let bullet = if state.icons.kind == IconMode::Ascii {
        '*'
    } else {
        '●'
    };
    let masked: String = std::iter::repeat_n(bullet, pw.input.value().chars().count()).collect();
    let mut lines = Vec::new();
    if let Some(err) = &pw.error_banner {
        lines.push(Line::from(Span::styled(
            err.as_str(),
            Style::default().fg(t.danger),
        )));
    }
    lines.push(Line::from(Span::styled(
        "Password is held in memory only for sudo askpass socket and never logged:",
        t.muted_style(),
    )));
    lines.push(Line::raw(""));
    lines.push(Line::from(vec![
        Span::styled("Password: ", Style::default().fg(t.accent)),
        Span::styled(format!("{masked}_"), Style::default().fg(t.text)),
    ]));
    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled(
        "Enter Submit   Esc Cancel",
        t.muted_style(),
    )));

    Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .render(inner, buf);
}

fn centered_rect(percent_x: u16, height_rows: u16, area: Rect) -> Rect {
    let clamped_h = height_rows
        .min(area.height.saturating_sub(2))
        .max(5.min(area.height));
    let top_pad = area.height.saturating_sub(clamped_h) / 2;
    let vert = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(top_pad),
            Constraint::Length(clamped_h),
            Constraint::Min(0),
        ])
        .split(area);
    let horiz = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vert[1]);
    horiz[1]
}

fn render_detail_overlay(state: &AppState, area: Rect, buf: &mut Buffer) {
    let popup = centered_rect(84, 16, area);
    Clear.render(popup, buf);
    render_detail_pane(state, popup, buf, true);
}

fn render_help_modal(state: &AppState, area: Rect, buf: &mut Buffer) {
    let popup = centered_rect(90, 17, area);
    Clear.render(popup, buf);

    let t = &state.theme;
    let block = Block::default()
        .title(Span::styled(
            " Keybindings (single-source registry) [Esc Close] ",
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

    let sections = help_sections();
    let format_binding = |b: &&crate::keymap::KeyBinding| -> Line<'_> {
        Line::from(vec![
            Span::styled(
                format!("{:<14} ", b.keys_label),
                Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
            ),
            Span::styled(b.description, Style::default().fg(t.text)),
        ])
    };

    if inner.width >= 80 {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Percentage(50),
                Constraint::Length(2),
                Constraint::Percentage(50),
            ])
            .split(inner);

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
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .render(inner, buf);
    }
}
