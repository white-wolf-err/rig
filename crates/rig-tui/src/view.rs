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
use rig_core::Tab;
use unicode_width::UnicodeWidthStr;

use crate::keymap::{footer_hints, help_sections};
use crate::progress_view::render_exec_modal;
use crate::state::{AppState, FocusPane, ModalState};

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
    if state.icons.kind == rig_core::IconMode::Ascii {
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
            format!(
                "{} · {} pkgs",
                state.distro_label,
                state.catalog.packages.len()
            )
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
    let right_chip = match bp {
        LayoutBreakpoint::Wide => {
            if state.parsed_query.is_empty() {
                format!("[0 / {} pkgs]", state.catalog.packages.len())
            } else {
                format!("[{} filters · 0 matches]", state.parsed_query.filters.len())
            }
        }
        LayoutBreakpoint::Medium | LayoutBreakpoint::Narrow => {
            format!("[{} pkgs]", state.catalog.packages.len())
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
    let title = format!(" {} ", state.active_tab.title());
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

    let header_line = match bp {
        LayoutBreakpoint::Wide | LayoutBreakpoint::Medium => Line::from(vec![
            Span::styled("ST ", t.muted_style()),
            Span::styled("PACKAGE            ", t.muted_style()),
            Span::styled("VERSION       ", t.muted_style()),
            Span::styled("SIZE      ", t.muted_style()),
            Span::styled("REPO", t.muted_style()),
        ]),
        LayoutBreakpoint::Narrow => Line::from(vec![
            Span::styled("ST ", t.muted_style()),
            Span::styled("PACKAGE        ", t.muted_style()),
            Span::styled("REPO", t.muted_style()),
        ]),
    };

    let empty_hint = match state.active_tab {
        Tab::Install => {
            "No packages loaded yet. Backend sync arrives in M2 (pacman) / M4 (apt) / M5 (dnf)."
        }
        Tab::Remove => "No installed packages loaded yet. Backend query arrives in M2.",
        Tab::Updates => "No update check performed yet. Backend sync arrives in M2.",
    };

    let lines = vec![
        header_line,
        Line::from(Span::styled(
            "─".repeat(usize::from(inner.width).min(120)),
            Style::default().fg(t.border),
        )),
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
    ];

    Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .render(inner, buf);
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
    let popup = centered_rect(84, 14, area);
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
