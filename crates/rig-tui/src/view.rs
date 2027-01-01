use std::collections::VecDeque;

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
use rig_core::config::ExecMode;
use rig_core::{BackendId, FilterTerm, IconMode, Package, PkgKey, Tab, format_bytes_iec};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::keymap::Action;
use crate::progress_view::{format_signed_bytes_iec, format_subcell_bar, render_exec_modal};
use crate::state::{
    AddRepoModalState, AppState, AurCatalogState, AurHelperPickerState, ChipFilter,
    CleanModalState, ConfirmModalState, FlatpakCatalogState, FocusPane, MissingSourceModalState,
    ModalState, PasswordModalState, PkgbuildModalState, SettingId, SettingsModalState,
    SnapCatalogState, StatusModalState,
};

mod chrome;
mod detail;
mod list;
mod modals;
#[cfg(test)]
mod tests;

use chrome::{
    compute_filter_chip_hits, compute_header_tabs, compute_side_by_side_search_width,
    render_filter_bar, render_footer, render_header, render_search, slice_input_around_cursor,
};
use detail::{render_detail_overlay, render_detail_pane};
use list::{
    catalog_banner_row_count, compute_list_scroll_start, compute_wide_selected_height,
    desired_selected_pane_height, render_body_with_layout,
};
#[cfg(test)]
use list::{highlight_spans, test_column_widths};
use modals::{
    render_add_repo_modal, render_aur_helper_picker_modal, render_clean_modal,
    render_confirm_modal, render_help_modal, render_missing_source_modal, render_password_modal,
    render_pkgbuild_modal, render_settings_modal, render_status_modal,
};

pub use detail::detail_max_scroll;
pub use modals::{confirm_max_scroll, pkgbuild_max_scroll};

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
        let marked_count = state.marked.len();
        let (list_area, detail_area, selected_area) = match breakpoint {
            LayoutBreakpoint::Wide => {
                let detail_w = (body.width.saturating_mul(36) / 100).clamp(42, 56);
                let cols = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([Constraint::Min(50), Constraint::Length(detail_w)])
                    .split(body);
                let sel_h = compute_wide_selected_height(marked_count, cols[1].height);
                let right_rows = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([Constraint::Min(8), Constraint::Length(sel_h)])
                    .split(cols[1]);
                (cols[0], right_rows[0], right_rows[1])
            }
            LayoutBreakpoint::Medium | LayoutBreakpoint::Narrow => {
                if marked_count > 0 && body.width >= 76 && body.height >= 14 {
                    // Tiled side-by-side bottom row: Package Info (left) + Selected list (right).
                    let max_detail_h = if body.height >= 32 { 18 } else { 15 };
                    let base_bottom_h =
                        (body.height.saturating_mul(45) / 100).clamp(8, max_detail_h);
                    let desired_sel_h = desired_selected_pane_height(marked_count);
                    let bottom_h = base_bottom_h
                        .max(desired_sel_h)
                        .min(body.height.saturating_sub(6));
                    let body_rows = Layout::default()
                        .direction(Direction::Vertical)
                        .constraints([Constraint::Min(6), Constraint::Length(bottom_h)])
                        .split(body);
                    let sel_w = (body_rows[1].width.saturating_mul(42) / 100)
                        .clamp(32, 48)
                        .min(body_rows[1].width.saturating_sub(36));
                    let bottom_cols = Layout::default()
                        .direction(Direction::Horizontal)
                        .constraints([Constraint::Min(36), Constraint::Length(sel_w)])
                        .split(body_rows[1]);
                    (body_rows[0], bottom_cols[0], bottom_cols[1])
                } else if marked_count > 0 && body.height >= 16 {
                    let min_list_h = 6u16;
                    let min_detail_h = if body.height >= 26 { 8 } else { 6 };
                    let desired_sel_h = desired_selected_pane_height(marked_count);
                    let max_sel_h = body.height.saturating_sub(min_list_h + min_detail_h).max(3);
                    let sel_h = desired_sel_h.min(max_sel_h);
                    let rem_h = body.height.saturating_sub(sel_h);
                    let max_detail_h = if rem_h >= 30 { 16 } else { 13 };
                    let max_allowed_detail = rem_h.saturating_sub(min_list_h);
                    let detail_h = (rem_h.saturating_mul(42) / 100)
                        .clamp(min_detail_h.min(max_allowed_detail), max_detail_h)
                        .min(max_allowed_detail);
                    let body_rows = Layout::default()
                        .direction(Direction::Vertical)
                        .constraints([
                            Constraint::Min(min_list_h),
                            Constraint::Length(detail_h),
                            Constraint::Length(sel_h),
                        ])
                        .split(body);
                    (body_rows[0], body_rows[1], body_rows[2])
                } else if marked_count > 0 && body.height >= 9 {
                    let min_list_h = 6u16;
                    let max_sel_h = body.height.saturating_sub(min_list_h).max(3);
                    let sel_h = desired_selected_pane_height(marked_count).min(max_sel_h);
                    let body_rows = Layout::default()
                        .direction(Direction::Vertical)
                        .constraints([Constraint::Min(min_list_h), Constraint::Length(sel_h)])
                        .split(body);
                    (body_rows[0], Rect::default(), body_rows[1])
                } else if body.height >= 12 {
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
        let banner_h = catalog_banner_row_count(state, usize::from(list_inner.width)) as u16;
        let top_chrome = 2u16.saturating_add(banner_h);
        let list_rows_area = if list_inner.height > top_chrome {
            Rect::new(
                list_inner.x,
                list_inner.y + top_chrome,
                list_inner.width,
                list_inner.height - top_chrome,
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
    let side_by_side_top = area.width >= 100;
    let filter_bordered = side_by_side_top || area.height >= 26;

    render_header(state, bp, layout.header, frame.buffer_mut());
    render_search(state, bp, layout.search, frame.buffer_mut());
    render_filter_bar(
        state,
        layout.filter_bar,
        filter_bordered,
        frame.buffer_mut(),
    );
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
            ModalState::MissingSource(prompt) => {
                render_missing_source_modal(state, prompt, area, frame.buffer_mut());
            }
            ModalState::AurHelperPicker(picker) => {
                render_aur_helper_picker_modal(state, picker, area, frame.buffer_mut());
            }
            ModalState::Settings(settings) => {
                render_settings_modal(state, settings, area, frame.buffer_mut());
            }
            ModalState::AddRepo(repo) => {
                render_add_repo_modal(state, repo, area, frame.buffer_mut());
            }
            ModalState::Pkgbuild(pb) => {
                render_pkgbuild_modal(state, pb, area, frame.buffer_mut());
            }
            ModalState::Status(st) => {
                render_status_modal(state, st, area, frame.buffer_mut());
            }
            ModalState::Clean(cm) => {
                render_clean_modal(state, cm, area, frame.buffer_mut());
            }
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

fn sep_dot(state: &AppState) -> &'static str {
    if is_ascii(state) { "|" } else { "·" }
}

fn em_dash(state: &AppState) -> &'static str {
    if is_ascii(state) { "-" } else { "—" }
}

fn up_arrow(state: &AppState) -> &'static str {
    if is_ascii(state) { "^" } else { "↑" }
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

#[cfg(test)]
fn pad_trunc(s: &str, width: usize) -> String {
    pad_trunc_mode(s, width, false)
}

fn pad_trunc_mode(s: &str, width: usize, ascii: bool) -> String {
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
        let ell = if ascii {
            if width >= 3 { "..." } else { "." }
        } else {
            "…"
        };
        let ell_w = ell.width();
        let target = width.saturating_sub(ell_w);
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
        out.push_str(ell);
        for _ in (cur + ell_w)..width {
            out.push(' ');
        }
        out
    }
}

#[cfg(test)]
fn pad_left(s: &str, width: usize) -> String {
    pad_left_mode(s, width, false)
}

fn pad_left_mode(s: &str, width: usize, ascii: bool) -> String {
    if width == 0 {
        return String::new();
    }
    let display_w = s.width();
    if display_w >= width {
        return pad_trunc_mode(s, width, ascii);
    }
    let mut out = String::with_capacity(s.len() + (width - display_w));
    for _ in display_w..width {
        out.push(' ');
    }
    out.push_str(s);
    out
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

/// Counts rendered lines matching Ratatui `Paragraph::wrap(Wrap { trim: false })`
/// using word-boundary wrapping (breaking inside a word only when it exceeds `width`).
fn wrapped_line_count(lines: &[Line<'_>], width: u16) -> usize {
    let max_w = usize::from(width);
    if max_w == 0 {
        return 0;
    }
    let mut total = 0usize;
    let mut pending_ws: VecDeque<usize> = VecDeque::new();
    for line in lines {
        let mut line_width = 0usize;
        let mut line_has_content = false;
        let mut word_width = 0usize;
        let mut word_has_content = false;
        let mut ws_width = 0usize;
        let mut non_ws_prev = false;
        let mut emitted_rows = 0usize;
        pending_ws.clear();

        for span in &line.spans {
            for ch in span.content.chars() {
                if ch == '\n' {
                    emitted_rows += 1;
                    line_width = 0;
                    line_has_content = false;
                    word_width = 0;
                    word_has_content = false;
                    ws_width = 0;
                    non_ws_prev = false;
                    pending_ws.clear();
                    continue;
                }
                let is_ws = ch.is_whitespace() && ch != '\u{00a0}';
                let sym_w = ch.width().unwrap_or(0);
                if sym_w > max_w {
                    continue;
                }

                let word_found = non_ws_prev && is_ws;
                let untrimmed_overflow = !line_has_content && word_width + ws_width + sym_w > max_w;
                if word_found || untrimmed_overflow {
                    if !pending_ws.is_empty() {
                        line_width += ws_width;
                        line_has_content = true;
                        pending_ws.clear();
                        ws_width = 0;
                    }
                    if word_has_content {
                        line_width += word_width;
                        line_has_content = true;
                        word_width = 0;
                        word_has_content = false;
                    }
                }

                let line_full = line_width >= max_w;
                let pending_word_overflow =
                    sym_w > 0 && line_width + ws_width + word_width >= max_w;
                if line_full || pending_word_overflow {
                    let mut remaining = max_w.saturating_sub(line_width);
                    emitted_rows += 1;
                    line_width = 0;
                    line_has_content = false;
                    while let Some(&front_w) = pending_ws.front() {
                        if front_w > remaining {
                            break;
                        }
                        ws_width -= front_w;
                        remaining -= front_w;
                        pending_ws.pop_front();
                    }
                    if is_ws && pending_ws.is_empty() {
                        continue;
                    }
                }

                if is_ws {
                    ws_width += sym_w;
                    pending_ws.push_back(sym_w);
                } else {
                    word_width += sym_w;
                    word_has_content = true;
                }
                non_ws_prev = !is_ws;
            }
        }

        if line_has_content || !pending_ws.is_empty() || word_has_content || emitted_rows == 0 {
            emitted_rows += 1;
        }
        total += emitted_rows;
    }
    total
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
