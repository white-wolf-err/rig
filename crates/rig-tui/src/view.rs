use ratatui_core::buffer::Buffer;
use ratatui_core::layout::{Constraint, Direction, Layout, Rect};
use ratatui_core::style::{Color, Modifier, Style};
use ratatui_core::terminal::Frame;
use ratatui_core::text::{Line, Span};
use ratatui_core::widgets::Widget;
use ratatui_widgets::block::{Block, Padding};
use ratatui_widgets::borders::{BorderType, Borders};
use ratatui_widgets::clear::Clear;
use ratatui_widgets::paragraph::{Paragraph, Wrap};
use rig_core::{BackendId, FilterTerm, IconMode, PkgKey, Tab, format_bytes_iec};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::keymap::Action;
use crate::progress_view::{format_signed_bytes_iec, render_exec_modal};
use crate::state::{
    AppState, ChipFilter, ConfirmModalState, FocusPane, ModalState, PasswordModalState,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabHit {
    pub tab: Tab,
    pub rect: Rect,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChipHit {
    pub index: usize,
    pub rect: Rect,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HitTarget {
    Tab(Tab),
    Chip(usize),
    Search,
    PackageRow(usize),
    Detail,
    None,
}

/// Pure computed layout geometry shared by `view()` and mouse `hit_test()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutRects {
    pub breakpoint: LayoutBreakpoint,
    pub header: Rect,
    pub tabs: Vec<TabHit>,
    pub search: Rect,
    pub filter_bar: Rect,
    pub chips: Vec<ChipHit>,
    pub body: Rect,
    pub list_area: Rect,
    pub list_rows_area: Rect,
    pub list_scroll_start: usize,
    pub detail_area: Rect,
    pub detail_overlay_area: Rect,
    pub selected_area: Rect,
    pub footer: Rect,
}

impl LayoutRects {
    #[must_use]
    pub fn compute(state: &AppState, area: Rect) -> Self {
        let breakpoint = LayoutBreakpoint::from_width(area.width);
        let has_filter_row =
            !state.parsed_query.filters.is_empty() || !state.parsed_query.diagnostics.is_empty();
        let search_h = if has_filter_row { 4 } else { 3 };
        let side_by_side_top = area.width >= 100;
        let top_bar_h = if side_by_side_top {
            search_h
        } else if area.height >= 26 {
            search_h + 3
        } else {
            // Keep compact 1-row borderless filter strip on short terminals (`80x24`, `64x20`).
            search_h + 1
        };

        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),         // Clean single-line header
                Constraint::Length(top_bar_h), // Search [/] + Filter [h/l]
                Constraint::Min(3),            // Main workspace
                Constraint::Length(1),         // Context-sensitive footer bar
            ])
            .split(area);

        let header = rows[0];
        let tabs = compute_header_tabs(state, breakpoint, header);

        let (search, filter_bar, filter_bordered) = if side_by_side_top {
            let search_w = compute_side_by_side_search_width(state, rows[1].width);
            let cols = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Length(search_w), Constraint::Min(10)])
                .split(rows[1]);
            (cols[0], cols[1], true)
        } else if rows[1].height > search_h + 1 {
            let top_rows = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(search_h), Constraint::Length(3)])
                .split(rows[1]);
            (top_rows[0], top_rows[1], true)
        } else {
            let top_rows = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(search_h), Constraint::Length(1)])
                .split(rows[1]);
            (top_rows[0], top_rows[1], false)
        };

        let chips = compute_filter_chip_hits(state, filter_bar, filter_bordered);

        let body = rows[2];
        let (list_area, detail_area, selected_area) = match breakpoint {
            LayoutBreakpoint::Wide => {
                let detail_w = (body.width.saturating_mul(36) / 100).clamp(42, 56);
                let cols = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([Constraint::Min(50), Constraint::Length(detail_w)])
                    .split(body);
                let sel_h = if cols[1].height < 22 { 5 } else { 7 };
                let right_rows = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([Constraint::Min(8), Constraint::Length(sel_h)])
                    .split(cols[1]);
                (cols[0], right_rows[0], right_rows[1])
            }
            LayoutBreakpoint::Medium | LayoutBreakpoint::Narrow => {
                if body.height >= 12 {
                    let max_detail_h = if body.height >= 32 { 18 } else { 15 };
                    let detail_h = (body.height.saturating_mul(45) / 100)
                        .clamp(7, max_detail_h)
                        .min(body.height.saturating_sub(6));
                    let body_rows = Layout::default()
                        .direction(Direction::Vertical)
                        .constraints([Constraint::Min(6), Constraint::Length(detail_h)])
                        .split(body);
                    (body_rows[0], body_rows[1], Rect::default())
                } else {
                    (body, Rect::default(), Rect::default())
                }
            }
        };

        let list_inner = rect_inner_padded(list_area, 1);
        let list_rows_area = if list_inner.height > 2 {
            Rect::new(
                list_inner.x,
                list_inner.y + 2,
                list_inner.width,
                list_inner.height - 2,
            )
        } else {
            Rect::default()
        };
        let list_scroll_start = compute_list_scroll_start(
            state.filtered.len(),
            state.selected_idx.unwrap_or(0),
            usize::from(list_rows_area.height),
        );

        let detail_overlay_area = centered_rect(86, 20, body);

        Self {
            breakpoint,
            header,
            tabs,
            search,
            filter_bar,
            chips,
            body,
            list_area,
            list_rows_area,
            list_scroll_start,
            detail_area,
            detail_overlay_area,
            selected_area,
            footer: rows[3],
        }
    }
}

fn rect_inner_padded(area: Rect, h_pad: u16) -> Rect {
    Rect::new(
        area.x.saturating_add(1 + h_pad),
        area.y.saturating_add(1),
        area.width.saturating_sub(2 + h_pad * 2),
        area.height.saturating_sub(2),
    )
}

fn rect_contains(rect: Rect, col: u16, row: u16) -> bool {
    rect.width > 0
        && rect.height > 0
        && col >= rect.x
        && col < rect.x.saturating_add(rect.width)
        && row >= rect.y
        && row < rect.y.saturating_add(rect.height)
}

/// Pure mouse hit-testing against the exact geometry drawn by `view()`.
/// Never clicks through an active modal into the background UI.
#[must_use]
pub fn hit_test(state: &AppState, col: u16, row: u16) -> HitTarget {
    if state.modal.is_some() || state.viewport.0 == 0 || state.viewport.1 == 0 {
        return HitTarget::None;
    }
    let layout = LayoutRects::compute(state, Rect::new(0, 0, state.viewport.0, state.viewport.1));

    for tab_hit in &layout.tabs {
        if rect_contains(tab_hit.rect, col, row) {
            return HitTarget::Tab(tab_hit.tab);
        }
    }
    for chip_hit in &layout.chips {
        if rect_contains(chip_hit.rect, col, row) {
            return HitTarget::Chip(chip_hit.index);
        }
    }
    if rect_contains(layout.search, col, row) {
        return HitTarget::Search;
    }
    if rect_contains(layout.list_rows_area, col, row) {
        let dy = usize::from(row - layout.list_rows_area.y);
        let row_pos = layout.list_scroll_start.saturating_add(dy);
        if row_pos < state.filtered.len() {
            return HitTarget::PackageRow(row_pos);
        }
    }
    if rect_contains(layout.detail_area, col, row) {
        return HitTarget::Detail;
    }
    HitTarget::None
}

/// Pure helper returning whether `(col, row)` is inside the visible detail pane.
#[must_use]
pub fn point_in_detail_pane(state: &AppState, col: u16, row: u16) -> bool {
    if state.viewport.0 == 0 || state.viewport.1 == 0 {
        return false;
    }
    let layout = LayoutRects::compute(state, Rect::new(0, 0, state.viewport.0, state.viewport.1));
    rect_contains(layout.detail_area, col, row)
}

fn compute_list_scroll_start(total: usize, selected: usize, rows_avail: usize) -> usize {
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

fn compute_header_tabs(state: &AppState, bp: LayoutBreakpoint, area: Rect) -> Vec<TabHit> {
    let prefix = format!(" rig · {}   ", state.distro_label);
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

fn compute_side_by_side_search_width(state: &AppState, width: u16) -> u16 {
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
    let prefix_w = if bordered { 0usize } else { 7usize }; // " h/l  "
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

fn compute_filter_chip_hits(state: &AppState, area: Rect, bordered: bool) -> Vec<ChipHit> {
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

    frame.buffer_mut().set_style(area, state.theme.bg_style());

    let layout = LayoutRects::compute(state, area);
    let bp = layout.breakpoint;
    let has_filter_row =
        !state.parsed_query.filters.is_empty() || !state.parsed_query.diagnostics.is_empty();
    let search_h = if has_filter_row { 4 } else { 3 };
    let side_by_side_top = area.width >= 100;
    let filter_bordered = side_by_side_top || (area.height >= 26 && !side_by_side_top);

    render_header(state, bp, layout.header, frame.buffer_mut());
    render_search(state, bp, layout.search, frame.buffer_mut());
    render_filter_bar(
        state,
        layout.filter_bar,
        filter_bordered,
        frame.buffer_mut(),
    );
    let _ = search_h;
    render_body_with_layout(state, &layout, frame.buffer_mut());
    render_footer(state, bp, layout.footer, frame.buffer_mut());

    if let Some(modal) = &state.modal {
        match modal {
            ModalState::Help => render_help_modal(state, area, frame.buffer_mut()),
            ModalState::DetailOverlay => {
                if bp != LayoutBreakpoint::Wide {
                    render_detail_overlay(state, layout.detail_overlay_area, frame.buffer_mut());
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

fn is_ascii(state: &AppState) -> bool {
    state.icons.kind == IconMode::Ascii
}

fn hrule_char(state: &AppState) -> &'static str {
    if is_ascii(state) { "-" } else { "─" }
}

fn fmt_count(n: usize) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let len = bytes.len();
    if len <= 3 {
        return s;
    }
    let mut out = String::with_capacity(len + (len - 1) / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (len - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

fn render_header(state: &AppState, bp: LayoutBreakpoint, area: Rect, buf: &mut Buffer) {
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
            format!(" · {}", state.distro_label),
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
                    format!("{busy} syncing · "),
                    Style::default().fg(t.info).bg(t.surface),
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

fn render_search(state: &AppState, _bp: LayoutBreakpoint, area: Rect, buf: &mut Buffer) {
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
            pad_trunc(val, avail_w)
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
            let warn = format!("{} {} — {}", state.icons.warning, diag.token, diag.message);
            let w = warn.width();
            if used + w > budget {
                let short = pad_trunc(&warn, budget.saturating_sub(used));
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
fn render_filter_bar(state: &AppState, area: Rect, bordered: bool, buf: &mut Buffer) {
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

fn render_body_with_layout(state: &AppState, layout: &LayoutRects, buf: &mut Buffer) {
    render_package_list(state, layout.breakpoint, layout.list_area, buf);
    if layout.detail_area.width > 0 && layout.detail_area.height > 0 {
        render_detail_pane(state, layout.detail_area, buf, false);
    }
    if layout.selected_area.width > 0 && layout.selected_area.height > 0 {
        render_selected_packages_pane(state, layout.selected_area, buf);
    }
}

fn render_selected_packages_pane(state: &AppState, area: Rect, buf: &mut Buffer) {
    let t = &state.theme;
    let right_badge = if state.marked.is_empty() {
        " empty ".to_owned()
    } else {
        match state.queue_size_cache {
            Some(sz) => format!(" {} · {} ", state.marked.len(), format_bytes_iec(sz)),
            None => format!(" {} ", state.marked.len()),
        }
    };
    let block = Block::default()
        .title(Span::styled(
            " Selected Packages ",
            Style::default()
                .fg(if state.marked.is_empty() {
                    t.text_muted
                } else {
                    t.accent_alt
                })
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
        .border_style(t.border_style(false))
        .style(t.bg_style())
        .padding(Padding::horizontal(1));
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
        let mut out = Vec::with_capacity(max_rows);
        for key in state
            .marked
            .iter()
            .take(max_rows.saturating_sub(usize::from(state.marked.len() > max_rows)))
        {
            out.push(Line::from(vec![
                Span::styled(format!("{}/", key.repo), t.repo_badge_style(&key.repo)),
                Span::styled(
                    key.name.as_str(),
                    Style::default().fg(t.text).add_modifier(Modifier::BOLD),
                ),
            ]));
        }
        if state.marked.len() > out.len() {
            out.push(Line::from(Span::styled(
                format!(
                    "(+{} more — Enter to review plan)",
                    state.marked.len() - out.len()
                ),
                t.muted_style(),
            )));
        }
        out
    };

    Paragraph::new(lines).render(inner, buf);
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
        .map(|r| r.repo.len())
        .max()
        .unwrap_or(10);
    let cols = column_widths(bp, inner_w, max_repo_len);

    let header_style = Style::default()
        .fg(t.text_muted)
        .bg(t.bg)
        .add_modifier(Modifier::BOLD);
    let header_line = match bp {
        LayoutBreakpoint::Wide | LayoutBreakpoint::Medium => {
            let mut h = vec![
                Span::styled(" S ", header_style),
                Span::styled(pad_trunc("REPO", cols.repo), header_style),
                Span::styled(" ", header_style),
                Span::styled(pad_trunc("PACKAGE", cols.name), header_style),
            ];
            if cols.desc > 0 {
                h.push(Span::styled(" ", header_style));
                h.push(Span::styled(
                    pad_trunc("DESCRIPTION", cols.desc),
                    header_style,
                ));
            }
            h.push(Span::styled(" ", header_style));
            h.push(Span::styled(pad_trunc("VERSION", cols.ver), header_style));
            h.push(Span::styled(" ", header_style));
            h.push(Span::styled(pad_left("SIZE", cols.size), header_style));
            Line::from(h)
        }
        LayoutBreakpoint::Narrow => Line::from(vec![
            Span::styled(" S ", header_style),
            Span::styled(pad_trunc("REPO", cols.repo), header_style),
            Span::styled(" ", header_style),
            Span::styled(pad_trunc("PACKAGE", cols.name), header_style),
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

        if matches!(state.active_chip, ChipFilter::Aur) {
            lines.push(Line::from(vec![
                Span::styled(
                    format!("  {} ", state.icons.pending),
                    Style::default().fg(t.repo_aur),
                ),
                Span::styled(
                    "AUR packages are queried on demand (not eagerly preloaded).",
                    Style::default().fg(t.text),
                ),
            ]));
            lines.push(Line::raw(""));
            lines.push(Line::from(Span::styled(
                "    Run: rig search --aur <query>   (or select 'local' for installed foreign packages)",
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
            Tab::Updates => "System is up to date — 0 pending updates matching filters.",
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
                    format!("{} — {}", diag.token, diag.message),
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
                "    AUR is queried on demand — try is:foreign or run: rig search --aur <query>",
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

    let rows_avail = usize::from(inner.height).saturating_sub(2);
    let scroll_start = compute_list_scroll_start(total, selected, rows_avail);

    let mut lines = Vec::with_capacity(rows_avail + 2);
    lines.push(header_line);
    lines.push(divider_line);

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

            let (st_glyph, st_color) = if is_marked {
                (if is_ascii(state) { "*" } else { "◆" }, t.accent_alt)
            } else if pkg.has_update {
                (state.icons.upgradable, t.warning)
            } else if pkg.installed {
                (if is_ascii(state) { "+" } else { "●" }, t.success)
            } else {
                (" ", t.text_muted)
            };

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
                    .add_modifier(Modifier::REVERSED)
            } else {
                Style::default().fg(st_color).bg(row_bg)
            };
            let muted_row = if rev_sel {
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

            let repo_label = format!("[{}]", pkg.key.repo);
            let mut row_spans = Vec::with_capacity(14);
            row_spans.push(Span::styled(
                if is_selected { rail_sel } else { " " },
                rail_style,
            ));
            row_spans.push(Span::styled(st_glyph, st_style));
            row_spans.push(Span::styled(" ", plain_row_style));
            row_spans.push(Span::styled(pad_trunc(&repo_label, cols.repo), repo_style));
            row_spans.push(Span::styled(" ", plain_row_style));

            let name_padded = pad_trunc(pkg.key.name.as_str(), cols.name);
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
                        pad_trunc(pkg.desc.as_str(), cols.desc),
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
                    .map_or_else(|| "—".to_owned(), format_bytes_iec);

                row_spans.push(Span::styled(" ", plain_row_style));
                row_spans.push(Span::styled(pad_trunc(&ver_display, cols.ver), ver_style));
                row_spans.push(Span::styled(" ", plain_row_style));
                row_spans.push(Span::styled(pad_left(&size_display, cols.size), muted_row));
            }

            lines.push(Line::from(row_spans).style(plain_row_style));
        }
    }

    Paragraph::new(lines).render(inner, buf);

    // Draw crisp scrollbar thumb right along the panel's right border when overflowing.
    if total > rows_avail && area.height > 2 && rows_avail > 0 {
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
            let repo_w = (max_repo_len + 2).clamp(9, 14).min(avail / 5).max(7);
            let size_w = 9usize.min(avail / 6).max(7);
            let show_desc = bp == LayoutBreakpoint::Wide && inner_w >= 86;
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
                let name_w = rem.saturating_sub(ver_w).max(12);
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
            let repo_w = (max_repo_len + 2).clamp(8, 12).min(avail / 3).max(6);
            let name_w = avail.saturating_sub(repo_w).max(10);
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

fn pad_trunc(s: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let display_w = s.width();
    if display_w <= width {
        let mut out = String::with_capacity(s.len() + (width - display_w));
        out.push_str(s);
        for _ in display_w..width {
            out.push(' ');
        }
        out
    } else {
        let target = width.saturating_sub(1);
        let mut out = String::new();
        let mut cur = 0usize;
        for ch in s.chars() {
            let cw = ch.width().unwrap_or(0);
            if cur + cw > target {
                break;
            }
            out.push(ch);
            cur += cw;
        }
        out.push('…');
        for _ in (cur + 1)..width {
            out.push(' ');
        }
        out
    }
}

fn pad_left(s: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let display_w = s.width();
    if display_w >= width {
        return pad_trunc(s, width);
    }
    let mut out = String::with_capacity(s.len() + (width - display_w));
    for _ in display_w..width {
        out.push(' ');
    }
    out.push_str(s);
    out
}

fn slice_input_around_cursor(val: &str, cursor_char: usize, avail_w: usize) -> (String, String) {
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

fn highlight_spans(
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

fn push_section_header<'a>(
    lines: &mut Vec<Line<'a>>,
    label: &str,
    width: usize,
    rule_ch: &str,
    t: &crate::theme::ResolvedTheme,
) {
    let lead = format!("{label} ");
    let fill = width.saturating_sub(lead.width());
    lines.push(Line::from(vec![
        Span::styled(
            lead,
            Style::default()
                .fg(t.text_muted)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(rule_ch.repeat(fill), Style::default().fg(t.border)),
    ]));
}

fn push_kv_line<'a>(
    lines: &mut Vec<Line<'a>>,
    label: &'static str,
    value: String,
    val_style: Style,
    t: &crate::theme::ResolvedTheme,
) {
    lines.push(Line::from(vec![
        Span::styled(format!("{label:<11} "), t.muted_style()),
        Span::styled(value, val_style),
    ]));
}

fn format_list_preview(items: &[compact_str::CompactString], max_show: usize) -> String {
    let head: Vec<&str> = items.iter().take(max_show).map(|s| s.as_str()).collect();
    if items.len() > max_show {
        format!("{} (+{} more)", head.join(", "), items.len() - max_show)
    } else {
        head.join(", ")
    }
}

/// Estimates wrapped line count matching `Paragraph::wrap(Wrap { trim: false })` closely.
fn wrapped_line_count(lines: &[Line<'_>], width: u16) -> usize {
    let w = usize::from(width);
    if w == 0 {
        return 0;
    }
    let mut total = 0usize;
    for line in lines {
        let lw = line.width();
        if lw == 0 {
            total += 1;
            continue;
        }
        // Simple width-aware word wrapping matching Ratatui Wrap { trim: false }.
        let mut row_w = 0usize;
        let mut rows = 1usize;
        for span in &line.spans {
            for ch in span.content.chars() {
                if ch == '\n' {
                    rows += 1;
                    row_w = 0;
                    continue;
                }
                let cw = ch.width().unwrap_or(0);
                if row_w + cw > w && row_w > 0 {
                    rows += 1;
                    row_w = cw;
                } else {
                    row_w += cw;
                }
            }
        }
        total += rows;
    }
    total
}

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
    if !pkg.installed {
        statuses.push((format!("{} available", state.icons.pending), t.text_muted));
    }
    for (idx, (label, color)) in statuses.into_iter().enumerate() {
        ver_row.push(Span::styled(
            if idx == 0 { "  " } else { " · " },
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

    if !pkg.desc.is_empty() {
        lines.push(Line::from(Span::styled(
            pkg.desc.as_str(),
            Style::default().fg(t.text),
        )));
        if !two_col {
            lines.push(Line::raw(""));
        }
    }

    let dl_bytes = state
        .detail_cache
        .get(&pkg.key)
        .and_then(|d| d.download_size)
        .or(pkg.download_size);
    let inst_bytes = state
        .detail_cache
        .get(&pkg.key)
        .and_then(|d| d.installed_size)
        .or(pkg.installed_size);
    let dl_str = dl_bytes.map_or_else(|| "unknown".to_owned(), format_bytes_iec);
    let inst_str = inst_bytes.map_or_else(|| "unknown".to_owned(), format_bytes_iec);

    let detail_opt = state.detail_cache.get(&pkg.key);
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
                        out.push(Line::from(vec![
                            Span::styled(format!("  {} ", dep.trim()), Style::default().fg(t.text)),
                            Span::styled(note.trim().to_owned(), t.muted_style()),
                        ]));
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

fn render_detail_pane(state: &AppState, area: Rect, buf: &mut Buffer, is_overlay: bool) {
    let t = &state.theme;
    let title = if is_overlay {
        " Package Info [j/k Scroll · Esc Close] "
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
        format!(" ↑{clamped_scroll} ")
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

fn render_footer(state: &AppState, _bp: LayoutBreakpoint, area: Rect, buf: &mut Buffer) {
    let t = &state.theme;
    buf.set_style(area, t.surface_style());

    let (right_text, right_style) = if let Some(notice) = &state.status_notice {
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
            Some(sz) => format!(" {n} queued · {} ", format_bytes_iec(sz)),
            None => format!(" {n} queued "),
        };
        (txt, t.pill_style(t.accent_alt))
    } else {
        (
            "0 queued ".to_owned(),
            Style::default().fg(t.text_muted).bg(t.surface),
        )
    };

    let right_w = (right_text.width() as u16).min(area.width / 2);
    let left_budget = area.width.saturating_sub(right_w.saturating_add(2));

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

    let hints: Vec<(String, &'static str)> =
        if state.focus == FocusPane::Search && state.modal.is_none() {
            vec![
                ("Enter".to_owned(), "apply"),
                (key_or(Action::BackOut, "Esc"), "list"),
                ("Ctrl+W".to_owned(), "del word"),
                ("Ctrl+U".to_owned(), "clear"),
                (key_or(Action::NextTab, "Tab"), "tab"),
                (key_or(Action::ToggleHelp, "?"), "help"),
            ]
        } else {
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
                (key_or(Action::ToggleHelp, "?"), "help"),
                (key_or(Action::Quit, "q"), "quit"),
            ]
        };

    let mut spans = vec![Span::styled(" ", t.surface_style())];
    let mut used_w: usize = 1;
    for (idx, (key, label)) in hints.iter().enumerate() {
        let sep_w = usize::from(idx > 0) * 2;
        let item_w = sep_w + key.width() + 1 + label.width();
        if used_w + item_w > usize::from(left_budget) {
            break;
        }
        if idx > 0 {
            spans.push(Span::styled("  ", t.surface_style()));
        }
        spans.push(Span::styled(key.clone(), t.keycap_style(true)));
        spans.push(Span::styled(
            format!(" {label}"),
            Style::default().fg(t.text_muted).bg(t.surface),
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
        Paragraph::new(Line::from(Span::styled(right_text, right_style))).render(cols[2], buf);
    } else {
        Paragraph::new(left_line).render(area, buf);
    }
}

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
    lines.push(Line::raw(""));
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

/// Computes the maximum vertical scroll offset for an open `ConfirmModalState`.
#[must_use]
pub fn confirm_max_scroll(state: &AppState, confirm: &ConfirmModalState) -> usize {
    if state.viewport.0 == 0 || state.viewport.1 == 0 {
        return 0;
    }
    let area = Rect::new(0, 0, state.viewport.0, state.viewport.1);
    let popup = centered_rect(82, 18, area);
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
    let body_lines = build_confirm_body_lines(state, confirm);
    wrapped_line_count(&body_lines, inner.width).saturating_sub(body_h)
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
    let is_danger = confirm.requires_confirm_word() || !confirm.plan.conflicts.is_empty();
    let body_lines = build_confirm_body_lines(state, confirm);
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
        let scroll_badge = format!(" ↑{clamped_scroll} · j/k scroll ");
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
        footer_lines.push(Line::from(vec![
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
        if max_scroll > 0 {
            hints.push(Span::styled("↑/↓", t.keycap_style(false)));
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

    let bullet = if is_ascii(state) { '*' } else { '●' };
    let total = pw.input.char_count();
    let cur = pw.input.cursor().min(total);
    let max_vis = usize::from(inner.width).saturating_sub(12);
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
    lines.push(Line::from(Span::styled(
        "Password stays in memory only for the sudo askpass socket and is never logged:",
        t.muted_style(),
    )));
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

fn render_detail_overlay(state: &AppState, popup: Rect, buf: &mut Buffer) {
    Clear.render(popup, buf);
    render_detail_pane(state, popup, buf, true);
}

fn render_help_modal(state: &AppState, area: Rect, buf: &mut Buffer) {
    let popup = centered_rect(90, 26, area);
    Clear.render(popup, buf);

    let t = &state.theme;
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
            Span::styled("pacman, aur, apt, dnf", Style::default().fg(t.text)),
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

    if inner.width >= 82 {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Percentage(49),
                Constraint::Length(2),
                Constraint::Percentage(49),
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
        right_lines.push(Line::raw(""));
        right_lines.extend(filter_lines);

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
        lines.extend(filter_lines);
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .render(inner, buf);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
