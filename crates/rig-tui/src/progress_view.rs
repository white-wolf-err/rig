use std::collections::VecDeque;

use ratatui_core::buffer::Buffer;
use ratatui_core::layout::{Constraint, Direction, Layout, Rect};
use ratatui_core::style::{Modifier, Style};
use ratatui_core::text::{Line, Span};
use ratatui_core::widgets::Widget;
use ratatui_widgets::block::{Block, Padding};
use ratatui_widgets::borders::{BorderType, Borders};
use ratatui_widgets::clear::Clear;
use ratatui_widgets::paragraph::{Paragraph, Wrap};
use rig_core::{
    AppliedChange, BackendId, ByteSize, IconMode, PhaseStatus, PkgStep, ProgressSignal, TxOp,
    format_bytes_iec,
};
use unicode_width::UnicodeWidthStr;

use crate::state::{ExecCompletion, ExecModalState};
use crate::term_pane::TermPaneWidget;
use crate::theme::{IconSet, ResolvedTheme};

/// Formats a strict sub-cell horizontal progress bar (`▏▎▍▌▋▊▉█`) from an observed
/// `0.0..=1.0` ratio. Never advances without observed progress (`no-fake-data`).
/// Fractions strictly below `1.0` never render as completely full.
#[must_use]
pub fn format_subcell_bar(fraction: f64, width: usize, icons: &IconSet) -> String {
    if width == 0 {
        return String::new();
    }
    let clamped = fraction.clamp(0.0, 1.0);
    let max_eighths = width * 8;
    let total_eighths = if clamped >= 1.0 {
        max_eighths
    } else {
        ((clamped * max_eighths as f64).floor() as usize).min(max_eighths.saturating_sub(1))
    };
    let full_cells = total_eighths / 8;
    let rem_eighths = total_eighths % 8;

    let mut out = String::with_capacity(width * 3);
    for _ in 0..full_cells.min(width) {
        out.push_str(icons.bar_chars[7]);
    }
    if full_cells < width && rem_eighths > 0 {
        out.push_str(icons.bar_chars[rem_eighths - 1]);
    }
    let filled = full_cells + usize::from(full_cells < width && rem_eighths > 0);
    for _ in filled..width {
        out.push(if icons.kind == IconMode::Ascii {
            '-'
        } else {
            '─'
        });
    }
    out
}

/// Computes an honest `(fraction, display_percent)` pair for `done / total`.
/// Strictly caps values below `100.0%` (`99.9%`) whenever `done < total` so incomplete
/// work never displays `100.0%`.
fn honest_progress(done: u64, total: u64) -> (f64, f64) {
    debug_assert!(total > 0);
    if done >= total {
        return (1.0, 100.0);
    }
    let raw = done as f64 / total as f64;
    let floored_tenths = ((raw * 1000.0).floor() / 10.0).min(99.9);
    let bar_frac = raw.min(f64::from_bits(1.0f64.to_bits() - 1));
    (bar_frac, floored_tenths)
}

/// Formats observed `bytes_per_sec` samples into a sparkline (`▁▂▃▄▅▆▇█`).
/// Returns an empty string when no samples have been observed (`no-fake-data`).
#[must_use]
pub fn format_speed_sparkline(
    samples: &VecDeque<u64>,
    width: usize,
    icons: &IconSet,
) -> (String, u64) {
    if samples.is_empty() || width == 0 {
        return (String::new(), 0);
    }
    let start = samples.len().saturating_sub(width);
    let peak = samples.iter().skip(start).copied().max().unwrap_or(0);
    let mut out = String::with_capacity(samples.len().min(width) * 3);
    for &val in samples.iter().skip(start) {
        let level = if peak == 0 {
            0
        } else {
            ((val as f64 / peak as f64) * 7.0).round().clamp(0.0, 7.0) as usize
        };
        out.push_str(icons.spark_chars[level]);
    }
    (out, peak)
}

pub(crate) fn format_signed_bytes_iec(delta: i64) -> String {
    if delta == 0 {
        "0 B".to_owned()
    } else if delta > 0 {
        format!("+{}", format_bytes_iec(ByteSize(delta.unsigned_abs())))
    } else {
        format!("-{}", format_bytes_iec(ByteSize(delta.unsigned_abs())))
    }
}

fn clamp_exec_header_height(header_lines_len: u16, inner_height: u16) -> u16 {
    header_lines_len.min(inner_height.saturating_sub(5).max(1))
}

pub(crate) fn exec_header_height(
    exec: &ExecModalState,
    theme: &crate::theme::ResolvedTheme,
    icons: &IconSet,
    reduced_motion: bool,
    viewport: (u16, u16),
) -> u16 {
    if viewport.0 == 0 || viewport.1 == 0 {
        return 1;
    }
    let popup = exec_popup_rect(Rect::new(0, 0, viewport.0, viewport.1));
    let inner_w = popup.width.saturating_sub(4);
    let inner_h = popup.height.saturating_sub(2);
    let lines = build_progress_header_lines(exec, theme, icons, reduced_motion, inner_w);
    clamp_exec_header_height(lines.len() as u16, inner_h)
}

/// Computes the exact inner PTY `(cols, rows)` for the embedded terminal pane given `viewport`
/// and the computed progress header height `header_h`.
/// Safely clamps on tiny viewports without ever returning dimensions larger than `viewport`.
#[must_use]
pub fn exec_term_inner_size_for(viewport: (u16, u16), header_h: u16) -> (u16, u16) {
    if viewport.0 == 0 || viewport.1 == 0 {
        return (0, 0);
    }
    let area = Rect::new(0, 0, viewport.0, viewport.1);
    let popup = exec_popup_rect(area);
    let inner = Rect::new(
        popup.x.saturating_add(2),
        popup.y.saturating_add(1),
        popup.width.saturating_sub(4),
        popup.height.saturating_sub(2),
    );
    let clamped_header_h = clamp_exec_header_height(header_h, inner.height);
    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(clamped_header_h), // progress stepper + status header
            Constraint::Min(1),                   // live VT pane
            Constraint::Length(1),                // footer hints
        ])
        .split(inner);
    let term_box = sections[1];
    let cols = term_box.width.saturating_sub(4).max(1).min(viewport.0);
    let rows = term_box.height.saturating_sub(2).max(1).min(viewport.1);
    (cols, rows)
}

/// Computes the exact inner PTY `(cols, rows)` for the embedded terminal pane given `viewport`.
#[must_use]
pub fn exec_term_inner_size(viewport: (u16, u16)) -> (u16, u16) {
    exec_term_inner_size_for(viewport, 3)
}

fn exec_popup_rect(area: Rect) -> Rect {
    let vert = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage(6),
            Constraint::Percentage(88),
            Constraint::Percentage(6),
        ])
        .split(area);
    let horiz = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage(5),
            Constraint::Percentage(90),
            Constraint::Percentage(5),
        ])
        .split(vert[1]);
    horiz[1]
}

fn build_phase_stepper_line<'a>(
    exec: &ExecModalState,
    theme: &crate::theme::ResolvedTheme,
    icons: &IconSet,
    reduced_motion: bool,
) -> Line<'a> {
    let sep = if icons.kind == IconMode::Ascii {
        " -> "
    } else {
        " → "
    };
    let mut spans = Vec::with_capacity(exec.progress.phases.len() * 3);
    for (idx, phase) in exec.progress.phases.iter().enumerate() {
        if idx > 0 {
            spans.push(Span::styled(sep, Style::default().fg(theme.border_ui)));
        }
        let (icon, style) = match &phase.status {
            PhaseStatus::Done => (icons.installed, Style::default().fg(theme.success)),
            PhaseStatus::Active(_) => {
                let busy = if reduced_motion {
                    icons.reduced_motion_busy
                } else {
                    icons.spinner_frames[exec.spinner_frame % icons.spinner_frames.len()]
                };
                (
                    busy,
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                )
            }
            PhaseStatus::Failed => (
                icons.failed,
                Style::default()
                    .fg(theme.danger)
                    .add_modifier(Modifier::BOLD),
            ),
            PhaseStatus::Pending => (icons.pending, theme.muted_style()),
        };
        spans.push(Span::styled(
            format!("{icon} {}", phase.kind.label()),
            style,
        ));
    }
    Line::from(spans)
}

fn format_applied_summary(applied: &[AppliedChange]) -> Option<String> {
    if applied.is_empty() {
        return None;
    }
    let mut inst = 0usize;
    let mut upg = 0usize;
    let mut rem = 0usize;
    let mut other = 0usize;
    for ch in applied {
        match ch.op {
            TxOp::Install => inst += 1,
            TxOp::Upgrade => upg += 1,
            TxOp::Remove | TxOp::Purge => rem += 1,
            TxOp::Downgrade | TxOp::Reinstall => other += 1,
        }
    }
    let mut parts = Vec::new();
    if inst > 0 {
        parts.push(format!("{inst} installed"));
    }
    if upg > 0 {
        parts.push(format!("{upg} upgraded"));
    }
    if rem > 0 {
        parts.push(format!("{rem} removed"));
    }
    if other > 0 {
        parts.push(format!("{other} updated"));
    }
    Some(parts.join(", "))
}

fn completion_status_color(
    done: &ExecCompletion,
    theme: &ResolvedTheme,
) -> ratatui_core::style::Color {
    if done.success {
        theme.success
    } else if done.interrupted {
        theme.warning
    } else {
        theme.danger
    }
}

fn build_completion_banner(
    done: &ExecCompletion,
    elapsed_secs: u64,
    theme: &ResolvedTheme,
    icons: &IconSet,
    width: u16,
    full_log: bool,
) -> Line<'static> {
    let dot = if icons.kind == IconMode::Ascii {
        "|"
    } else {
        "·"
    };
    let (status_icon, status_color, status_text) = if done.success {
        (icons.installed, theme.success, "SUCCEEDED".to_owned())
    } else if done.interrupted {
        (icons.warning, theme.warning, "INTERRUPTED".to_owned())
    } else {
        (
            icons.failed,
            theme.danger,
            format!("FAILED (exit {})", done.exit_code.unwrap_or(-1)),
        )
    };
    let mut text = format!(
        " {status_icon} {status_text}  {dot}  {:02}:{:02}",
        elapsed_secs / 60,
        elapsed_secs % 60
    );
    if let Some(summary) = format_applied_summary(&done.applied) {
        text.push_str(&format!("  {dot}  {summary}"));
    }
    if full_log {
        text.push_str(&format!("  {dot}  Full Log"));
    }
    let text_w = UnicodeWidthStr::width(text.as_str());
    let target_w = usize::from(width);
    if text_w < target_w {
        text.push_str(&" ".repeat(target_w - text_w));
    }
    Line::from(Span::styled(
        text,
        Style::default()
            .fg(status_color)
            .add_modifier(Modifier::BOLD | Modifier::REVERSED),
    ))
}

fn build_progress_header_lines(
    exec: &ExecModalState,
    theme: &ResolvedTheme,
    icons: &IconSet,
    reduced_motion: bool,
    width: u16,
) -> Vec<Line<'static>> {
    if !exec.running
        && exec.full_log_view
        && let Some(done) = &exec.completion
    {
        return vec![build_completion_banner(
            done,
            exec.progress.elapsed.as_secs(),
            theme,
            icons,
            width,
            true,
        )];
    }

    let dot = if icons.kind == IconMode::Ascii {
        "|"
    } else {
        "·"
    };
    let active_signal = exec.progress.phases.iter().find_map(|p| match &p.status {
        PhaseStatus::Active(sig) => Some((p.kind, sig)),
        _ => None,
    });

    if let Some(done) = &exec.completion {
        let mut lines = Vec::with_capacity(3);
        lines.push(build_completion_banner(
            done,
            exec.progress.elapsed.as_secs(),
            theme,
            icons,
            width,
            false,
        ));
        lines.push(build_phase_stepper_line(exec, theme, icons, reduced_motion));

        let mut metrics = Vec::new();
        if let Some(total) = exec.progress.total_pkgs {
            metrics.push(format!(
                "Packages: {} / {total}",
                exec.progress.finished_pkgs
            ));
        } else if exec.progress.finished_pkgs > 0 {
            metrics.push(format!(
                "Packages processed: {}",
                exec.progress.finished_pkgs
            ));
        }
        if done.success {
            if let Some(dl) = done.download_size {
                metrics.push(format!("Download: {}", format_bytes_iec(dl)));
            }
            if let Some(net) = done.net_size_delta {
                metrics.push(format!("Net size: {}", format_signed_bytes_iec(net)));
            }
        }
        let failed_cnt = exec
            .progress
            .pkgs
            .values()
            .filter(|&&s| s == PkgStep::Failed)
            .count();
        if failed_cnt > 0 {
            metrics.push(format!("Failed: {failed_cnt}"));
        }
        if !metrics.is_empty() {
            lines.push(Line::from(Span::styled(
                metrics.join(&format!("  {dot}  ")),
                theme.muted_style(),
            )));
        }
        return lines;
    }

    let mut lines = Vec::with_capacity(5);
    lines.push(build_phase_stepper_line(exec, theme, icons, reduced_motion));

    match active_signal {
        Some((
            kind,
            ProgressSignal::Determinate {
                done,
                total,
                bytes_done,
                bytes_total,
                speed_bps,
                eta_secs,
            },
        )) => {
            let bar_w = usize::from(width).saturating_sub(36).clamp(10, 36);
            let mut rendered_bar = false;
            // Separate overall package progress bar when both finished and total_pkgs are observed.
            if let Some(pkg_total) = exec.progress.total_pkgs
                && pkg_total > 0
            {
                let (pkg_frac, pkg_pct) = honest_progress(exec.progress.finished_pkgs, pkg_total);
                let pkg_bar = format_subcell_bar(pkg_frac, bar_w, icons);
                lines.push(Line::from(vec![
                    Span::styled(
                        "Packages: ",
                        Style::default()
                            .fg(theme.accent_alt)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(pkg_bar, Style::default().fg(theme.accent_alt)),
                    Span::styled(
                        format!(
                            " {:>5.1}% ({}/{pkg_total})",
                            pkg_pct,
                            exec.progress.finished_pkgs.min(pkg_total)
                        ),
                        Style::default().fg(theme.text),
                    ),
                ]));
                rendered_bar = true;
            }

            // Byte-level bar when both bytes_done and bytes_total are observed; otherwise item bar when total > 0.
            if let (Some(bd), Some(bt)) = (bytes_done, bytes_total)
                && *bt > 0
            {
                let (byte_frac, byte_pct) = honest_progress(*bd, *bt);
                let bar = format_subcell_bar(byte_frac, bar_w, icons);
                lines.push(Line::from(vec![
                    Span::styled(
                        format!("{}: ", kind.label()),
                        Style::default()
                            .fg(theme.accent)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(bar, Style::default().fg(theme.accent)),
                    Span::styled(
                        format!(
                            " {:>5.1}% ({} / {})",
                            byte_pct,
                            format_bytes_iec(ByteSize((*bd).min(*bt))),
                            format_bytes_iec(ByteSize(*bt))
                        ),
                        Style::default().fg(theme.text),
                    ),
                ]));
                rendered_bar = true;
            } else if *total > 0
                && (exec.progress.total_pkgs.is_none()
                    || *total != exec.progress.total_pkgs.unwrap_or(0))
            {
                let (frac, pct) = honest_progress(*done, *total);
                let bar = format_subcell_bar(frac, bar_w, icons);
                lines.push(Line::from(vec![
                    Span::styled(
                        format!("{}: ", kind.label()),
                        Style::default()
                            .fg(theme.accent)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(bar, Style::default().fg(theme.accent)),
                    Span::styled(
                        format!(" {:>5.1}% ({}/{total})", pct, (*done).min(*total)),
                        Style::default().fg(theme.text),
                    ),
                ]));
                rendered_bar = true;
            }

            let speed_txt = speed_bps.map_or_else(
                || "unknown".to_owned(),
                |bps| format!("{}/s", format_bytes_iec(ByteSize(bps))),
            );
            let eta_txt = eta_secs.map_or_else(|| "unknown".to_owned(), |s| format!("{s}s"));

            if !rendered_bar {
                // Treat `total == 0` (with no valid package or byte totals) as indeterminate, never `0.0% (0/0)`.
                let spinner = if reduced_motion {
                    icons.reduced_motion_busy
                } else {
                    icons.spinner_frames[exec.spinner_frame % icons.spinner_frames.len()]
                };
                lines.push(Line::from(vec![
                    Span::styled(
                        format!("{spinner} "),
                        Style::default().fg(theme.info).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("{}: working (indeterminate)", kind.label()),
                        Style::default().fg(theme.text),
                    ),
                ]));
                lines.push(Line::from(Span::styled(
                    format!("Progress: indeterminate   Speed: {speed_txt}   ETA: {eta_txt}"),
                    theme.muted_style(),
                )));
            } else {
                lines.push(Line::from(Span::styled(
                    format!("Speed: {speed_txt}   ETA: {eta_txt}"),
                    theme.muted_style(),
                )));
            }
        }
        Some((_, ProgressSignal::Indeterminate { .. })) | None => {
            let spinner = if reduced_motion {
                icons.reduced_motion_busy
            } else {
                icons.spinner_frames[exec.spinner_frame % icons.spinner_frames.len()]
            };
            let label_text = active_signal
                .and_then(|(_, s)| match s {
                    ProgressSignal::Indeterminate { label } => Some(label.as_str()),
                    _ => None,
                })
                .unwrap_or("Working (no structured progress stream; live PTY below)");

            lines.push(Line::from(vec![
                Span::styled(
                    format!("{spinner} "),
                    Style::default().fg(theme.info).add_modifier(Modifier::BOLD),
                ),
                Span::styled(label_text.to_owned(), Style::default().fg(theme.text)),
            ]));
            lines.push(Line::from(Span::styled(
                "Progress: indeterminate   Speed / ETA: unknown".to_owned(),
                theme.muted_style(),
            )));
        }
    }

    // Real speed_history sparkline — omitted completely when no speed samples exist.
    if exec.completion.is_none() && !exec.progress.speed_history.is_empty() {
        let spark_w = usize::from(width).saturating_sub(28).clamp(8, 48);
        let (spark, peak) = format_speed_sparkline(&exec.progress.speed_history, spark_w, icons);
        if !spark.is_empty() {
            lines.push(Line::from(vec![
                Span::styled("Throughput: ", theme.muted_style()),
                Span::styled(spark, Style::default().fg(theme.info)),
                Span::styled(
                    format!("  peak {}/s", format_bytes_iec(ByteSize(peak))),
                    theme.muted_style(),
                ),
            ]));
        }
    }

    lines
}

pub fn render_exec_modal(
    exec: &ExecModalState,
    theme: &crate::theme::ResolvedTheme,
    icons: &IconSet,
    reduced_motion: bool,
    area: Rect,
    buf: &mut Buffer,
) {
    let popup = exec_popup_rect(area);
    Clear.render(popup, buf);

    let border_ty = if icons.kind == IconMode::Ascii {
        BorderType::Plain
    } else {
        BorderType::Rounded
    };

    let elapsed_secs = exec.progress.elapsed.as_secs();
    let mins = elapsed_secs / 60;
    let secs = elapsed_secs % 60;
    let status_badge = match &exec.completion {
        None => format!("elapsed {mins:02}:{secs:02}"),
        Some(done) if done.success => {
            format!("{} Succeeded ({mins:02}:{secs:02})", icons.installed)
        }
        Some(done) if done.interrupted => {
            format!("{} Interrupted ({mins:02}:{secs:02})", icons.warning)
        }
        Some(done) => format!(
            "{} Failed (exit {}) ({mins:02}:{secs:02})",
            icons.failed,
            done.exit_code.unwrap_or(-1)
        ),
    };

    let is_ascii = icons.kind == IconMode::Ascii;
    let dot = if is_ascii { "|" } else { "·" };
    let dash = if is_ascii { "-" } else { "—" };
    let up = if is_ascii { "^" } else { "↑" };
    let outer_border_style = match &exec.completion {
        None => theme.border_style(true),
        Some(done) => Style::default()
            .fg(completion_status_color(done, theme))
            .add_modifier(theme.focus_modifiers),
    };
    let title = format!(" {} {dash} {} ", exec.command_label, status_badge);
    let block = Block::default()
        .title(Span::styled(
            title,
            Style::default()
                .fg(match &exec.completion {
                    None => theme.accent,
                    Some(d) => completion_status_color(d, theme),
                })
                .add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(border_ty)
        .border_style(outer_border_style)
        .style(theme.surface_style())
        .padding(Padding::horizontal(1));
    let inner = block.inner(popup);
    block.render(popup, buf);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let header_lines = build_progress_header_lines(exec, theme, icons, reduced_motion, inner.width);
    let header_h = clamp_exec_header_height(header_lines.len() as u16, inner.height);

    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(header_h),
            Constraint::Min(4),
            Constraint::Length(1),
        ])
        .split(inner);

    Paragraph::new(header_lines)
        .wrap(Wrap { trim: false })
        .render(sections[0], buf);

    if exec.term_expanded {
        let finished = exec.completion.is_some();
        let term_title = match &exec.term_snapshot {
            Some(snap) => {
                let mut label = if !exec.running && exec.full_log_view {
                    format!(" Full Log ({}x{}", snap.cols, snap.rows)
                } else if finished {
                    format!(" Output ({}x{} {dot} finished", snap.cols, snap.rows)
                } else {
                    format!(" Live Terminal ({}x{}", snap.cols, snap.rows)
                };
                if snap.scroll_offset > 0 {
                    label.push_str(&format!(" {dot} {up}{}", snap.scroll_offset));
                }
                label.push(')');
                if exec.interactive && exec.running {
                    label.push_str(" [INTERACTIVE]");
                }
                if !exec.running && exec.full_log_view {
                    label.push_str(" [l Summary] ");
                } else if finished {
                    label.push_str(" [t Summary] ");
                } else {
                    label.push_str(" [t Hide] ");
                }
                label
            }
            None if !exec.running && exec.full_log_view => " Full Log [l Summary] ".to_owned(),
            None if finished => " Output (finished) [t Summary] ".to_owned(),
            None => " Live Terminal [t Hide] ".to_owned(),
        };
        let term_title_color = if exec.interactive && exec.running {
            theme.warning
        } else if finished {
            theme.text_muted
        } else {
            theme.accent_alt
        };
        let term_block = Block::default()
            .title(Span::styled(
                term_title,
                Style::default()
                    .fg(term_title_color)
                    .add_modifier(Modifier::BOLD),
            ))
            .borders(Borders::ALL)
            .border_type(border_ty)
            .border_style(theme.border_style(exec.interactive && exec.running))
            .style(theme.surface_style())
            .padding(Padding::horizontal(1));
        let term_inner = term_block.inner(sections[1]);
        term_block.render(sections[1], buf);

        if let Some(snap) = &exec.term_snapshot {
            TermPaneWidget::new(snap, theme)
                .show_cursor(exec.running)
                .render(term_inner, buf);
        } else {
            Paragraph::new(Line::from(Span::styled(
                if finished {
                    "No terminal output captured."
                } else {
                    "Waiting for terminal output..."
                },
                theme.muted_style(),
            )))
            .render(term_inner, buf);
        }
    } else if let Some(done) = &exec.completion {
        let failed_pkgs: Vec<String> = exec
            .progress
            .pkgs
            .iter()
            .filter(|&(_, &s)| s == PkgStep::Failed)
            .map(|(k, _)| format!("{}/{}", k.repo, k.name))
            .collect();
        let hint = if !done.success {
            lock_failure_hint(exec, &done.tail_lines)
        } else {
            None
        };

        let mut summary_block = Block::default()
            .title(Span::styled(
                format!(" Recent Output [t Output {dot} l Full Log] "),
                theme.muted_style().add_modifier(Modifier::BOLD),
            ))
            .borders(Borders::ALL)
            .border_type(border_ty)
            .border_style(theme.border_style(false))
            .style(theme.surface_style())
            .padding(Padding::horizontal(1));

        let body_inner = summary_block.inner(sections[1]);
        let reserved = usize::from(!failed_pkgs.is_empty()) * 2 + usize::from(hint.is_some()) * 2;
        let max_tail = usize::from(body_inner.height)
            .saturating_sub(reserved)
            .max(1);
        let tail_start = done.tail_lines.len().saturating_sub(max_tail);
        let shown_tail = &done.tail_lines[tail_start..];
        if tail_start > 0 {
            summary_block = summary_block.title(
                Line::from(Span::styled(
                    format!(
                        " last {} of {} lines ",
                        shown_tail.len(),
                        done.tail_lines.len()
                    ),
                    theme.muted_style(),
                ))
                .right_aligned(),
            );
        }
        summary_block.render(sections[1], buf);

        let mut lines: Vec<Line<'_>> = Vec::new();
        if !failed_pkgs.is_empty() {
            lines.push(Line::from(Span::styled(
                format!(
                    "Failed packages ({}): {}",
                    failed_pkgs.len(),
                    failed_pkgs.join(", ")
                ),
                Style::default()
                    .fg(theme.danger)
                    .add_modifier(Modifier::BOLD),
            )));
            lines.push(Line::raw(""));
        }

        if shown_tail.is_empty() {
            if failed_pkgs.is_empty() {
                lines.push(Line::from(Span::styled(
                    "No trailing output captured. Press t to inspect output or l for full log.",
                    theme.muted_style(),
                )));
            }
        } else {
            for tail in shown_tail {
                let lower = tail.to_ascii_lowercase();
                let style = if !done.success
                    && (lower.contains("error:")
                        || lower.contains("failed")
                        || lower.starts_with("e:")
                        || lower.contains("unable to lock"))
                {
                    Style::default().fg(theme.danger)
                } else {
                    theme.muted_style()
                };
                lines.push(Line::from(Span::styled(tail.as_str(), style)));
            }
        }

        if let Some(hint_text) = hint {
            lines.push(Line::raw(""));
            lines.push(Line::from(Span::styled(
                hint_text,
                Style::default().fg(theme.warning),
            )));
        }

        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .render(body_inner, buf);
    } else {
        Paragraph::new(vec![Line::from(Span::styled(
            if is_ascii {
                "Live terminal collapsed - press t to expand."
            } else {
                "Live terminal collapsed — press t to expand."
            },
            theme.muted_style(),
        ))])
        .wrap(Wrap { trim: false })
        .render(sections[1], buf);
    }

    let footer_line = build_exec_footer_line(exec, theme, is_ascii);
    Paragraph::new(footer_line).render(sections[2], buf);
}

fn build_exec_footer_line(
    exec: &ExecModalState,
    theme: &ResolvedTheme,
    is_ascii: bool,
) -> Line<'static> {
    if exec.running && exec.interactive {
        let text = if is_ascii {
            "Interactive PTY input active | Ctrl+] Leave Interactive  PgUp/PgDn Scroll  Ctrl+C Signal"
        } else {
            "Interactive PTY input active · Ctrl+] Leave Interactive  PgUp/PgDn Scroll  Ctrl+C Signal"
        };
        return Line::from(Span::styled(text, theme.muted_style()));
    }
    if exec.running && exec.confirm_cancel {
        return Line::from(Span::styled(
            "Cancel running transaction? [y/c] Confirm  [any other key/Esc] Keep running",
            Style::default()
                .fg(theme.warning)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if exec.running {
        return Line::from(Span::styled(
            "t Toggle Terminal  i Interactive Mode  PgUp/PgDn Scroll  c Cancel",
            theme.muted_style(),
        ));
    }

    let can_retry =
        exec.completion.as_ref().is_some_and(|c| !c.success) && exec.origin_plan.is_some();
    let close_color = exec
        .completion
        .as_ref()
        .map_or(theme.text, |d| completion_status_color(d, theme));
    let mut spans = Vec::new();
    let push_hint = |spans: &mut Vec<Span<'static>>, key: &'static str, label: &'static str| {
        if !spans.is_empty() {
            spans.push(Span::raw("  "));
        }
        spans.push(Span::styled(key, theme.keycap_style(false)));
        spans.push(Span::styled(format!(" {label}"), theme.muted_style()));
    };

    if can_retry {
        push_hint(&mut spans, "r", "Retry Interactively");
    }
    if exec.full_log_view {
        push_hint(&mut spans, "l", "Summary");
        push_hint(&mut spans, "PgUp/PgDn", "Scroll");
    } else if exec.term_expanded {
        push_hint(&mut spans, "l", "Full Log");
        push_hint(&mut spans, "t", "Summary");
        push_hint(&mut spans, "PgUp/PgDn", "Scroll");
    } else {
        push_hint(&mut spans, "l", "Full Log");
        push_hint(&mut spans, "t", "Output");
    }

    if !spans.is_empty() {
        spans.push(Span::raw("  "));
    }
    spans.push(Span::styled(
        "Enter/Esc Close",
        Style::default()
            .fg(close_color)
            .add_modifier(Modifier::BOLD),
    ));
    Line::from(spans)
}

fn lock_failure_hint(exec: &ExecModalState, tail_lines: &[String]) -> Option<&'static str> {
    let lower_tail: Vec<String> = tail_lines.iter().map(|l| l.to_ascii_lowercase()).collect();
    let tail_has = |needle: &str| lower_tail.iter().any(|l| l.contains(needle));

    let has_db_lck = tail_has("db.lck");
    let has_apt_lock = tail_has("dpkg/lock")
        || tail_has("could not get lock")
        || tail_has("unable to acquire the dpkg")
        || tail_has("waiting for cache lock");
    let has_dnf_lock = tail_has("rpmtransaction.lock")
        || tail_has("waiting for process with pid")
        || tail_has("failed to acquire lock");
    let has_generic_lock = has_db_lck
        || has_apt_lock
        || has_dnf_lock
        || tail_has("unable to lock")
        || tail_has("could not lock")
        || tail_has("locked by another process");
    if !has_generic_lock {
        return None;
    }

    let cmd = exec.command_label.to_ascii_lowercase();
    let is_arch_cmd = cmd.contains("pacman") || cmd.contains("paru") || cmd.contains("yay");
    let is_apt_cmd =
        cmd.contains("apt-get") || cmd.contains("apt ") || cmd == "apt" || cmd.contains("dpkg");
    let is_dnf_cmd = cmd.contains("dnf") || cmd.contains("rpm");

    let plan_backends = |backend_match: fn(BackendId) -> bool| -> bool {
        exec.origin_plan.as_ref().is_some_and(|p| {
            p.to_install
                .iter()
                .chain(p.to_upgrade.iter())
                .chain(p.to_remove.iter())
                .any(|k| backend_match(k.backend))
        })
    };
    let can_retry = exec.origin_plan.is_some();

    if has_apt_lock
        || is_apt_cmd
        || (!is_arch_cmd && !is_dnf_cmd && plan_backends(|b| b == BackendId::Apt))
    {
        return Some(if can_retry {
            "Next step: check running apt/dpkg (ps -C apt,dpkg) and /var/lib/dpkg/lock-frontend, then press r."
        } else {
            "Next step: check running apt/dpkg (ps -C apt,dpkg) and /var/lib/dpkg/lock-frontend."
        });
    }

    if has_dnf_lock || is_dnf_cmd || (!is_arch_cmd && plan_backends(|b| b == BackendId::Dnf)) {
        return Some(if can_retry {
            "Next step: check running dnf/rpm (ps -C dnf,dnf5,rpm) and /run/dnf/rpmtransaction.lock, then press r."
        } else {
            "Next step: check running dnf/rpm (ps -C dnf,dnf5,rpm) and /run/dnf/rpmtransaction.lock."
        });
    }

    if is_arch_cmd || has_db_lck {
        return Some(if can_retry {
            "Next step: check running package managers (ps -C pacman), remove stale db.lck manually, then press r."
        } else {
            "Next step: check running package managers (ps -C pacman) and remove stale db.lck manually."
        });
    }

    Some(if can_retry {
        "Next step: wait for any other running package manager to finish, then press r."
    } else {
        "Next step: wait for any other running package manager to finish before retrying."
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::ExecCompletion;
    use crate::theme::{ColorDepth, detect_icon_mode, resolve_theme};
    use rig_core::{PkgKey, PkgScope, TxPlan};

    #[test]
    fn subcell_bar_and_percent_never_show_full_before_completion() {
        let icons = detect_icon_mode(
            IconMode::Unicode,
            Some("xterm-256color"),
            Some("C.UTF-8"),
            None,
        );
        let almost_full = format_subcell_bar(0.9999, 20, &icons);
        assert!(
            almost_full.chars().count() == 20 && !almost_full.chars().all(|c| c == '█'),
            "expected incomplete bar for 0.9999, got {almost_full:?}"
        );
        let full = format_subcell_bar(1.0, 20, &icons);
        assert!(full.chars().all(|c| c == '█'));

        let (_, pct) = honest_progress(9999, 10000);
        assert_eq!(format!("{pct:>5.1}%"), " 99.9%");
        let (_, done_pct) = honest_progress(10000, 10000);
        assert_eq!(format!("{done_pct:>5.1}%"), "100.0%");
    }

    #[test]
    fn determinate_zero_total_renders_indeterminate_never_zero_of_zero() {
        let theme = resolve_theme(&rig_core::ThemeId::TokyoNight, ColorDepth::Truecolor);
        let icons = detect_icon_mode(
            IconMode::Unicode,
            Some("xterm-256color"),
            Some("C.UTF-8"),
            None,
        );
        let mut exec = ExecModalState::new("apt-get upgrade".into(), false);
        exec.progress.phases[1].status = PhaseStatus::Active(ProgressSignal::Determinate {
            done: 0,
            total: 0,
            bytes_done: None,
            bytes_total: None,
            speed_bps: None,
            eta_secs: None,
        });
        let lines = build_progress_header_lines(&exec, &theme, &icons, false, 100);
        let joined: String = lines
            .iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!joined.contains("0/0"), "got:\n{joined}");
        assert!(joined.contains("indeterminate"), "got:\n{joined}");
    }

    #[test]
    fn exec_term_inner_size_for_clamps_tiny_viewports_and_header_height() {
        assert_eq!(exec_term_inner_size_for((0, 0), 3), (0, 0));
        let (tc, tr) = exec_term_inner_size_for((10, 5), 3);
        assert!(tc <= 10 && tr <= 5 && tc >= 1 && tr >= 1);
        let (tc2, tr2) = exec_term_inner_size_for((30, 10), 10);
        assert!(tc2 <= 30 && tr2 <= 10 && tc2 >= 1 && tr2 >= 1);

        let (_, rows_3) = exec_term_inner_size_for((120, 40), 3);
        let (_, rows_5) = exec_term_inner_size_for((120, 40), 5);
        assert_eq!(rows_3 - rows_5, 2);
        assert_eq!(
            exec_term_inner_size((120, 40)),
            exec_term_inner_size_for((120, 40), 3)
        );
    }

    #[test]
    fn lock_failure_hint_is_strictly_backend_scoped() {
        let make_exec = |cmd: &str, backend: Option<BackendId>, tail: &str| {
            let mut exec = ExecModalState::new(cmd.into(), false);
            exec.running = false;
            exec.origin_plan = backend.map(|b| TxPlan {
                to_install: vec![PkgKey::new(b, "repo", PkgScope::System, "pkg")],
                ..TxPlan::default()
            });
            exec.completion = Some(ExecCompletion {
                exit_code: Some(1),
                interrupted: false,
                success: false,
                tail_lines: vec![tail.into()],
                applied: Vec::new(),
                download_size: None,
                net_size_delta: None,
            });
            exec
        };

        let apt = make_exec(
            "apt-get install curl",
            Some(BackendId::Apt),
            "E: Could not get lock /var/lib/dpkg/lock-frontend",
        );
        let apt_hint = lock_failure_hint(
            &apt,
            &["E: Could not get lock /var/lib/dpkg/lock-frontend".into()],
        )
        .unwrap();
        assert!(apt_hint.contains("dpkg") && apt_hint.contains("/var/lib/dpkg/lock-frontend"));
        assert!(!apt_hint.contains("db.lck") && !apt_hint.contains("pacman"));

        let dnf = make_exec(
            "dnf5 install curl",
            Some(BackendId::Dnf),
            "Failed to acquire lock /run/dnf/rpmtransaction.lock",
        );
        let dnf_hint = lock_failure_hint(
            &dnf,
            &["Failed to acquire lock /run/dnf/rpmtransaction.lock".into()],
        )
        .unwrap();
        assert!(dnf_hint.contains("rpm") && dnf_hint.contains("/run/dnf/rpmtransaction.lock"));
        assert!(!dnf_hint.contains("db.lck") && !dnf_hint.contains("pacman"));

        let arch = make_exec(
            "pacman -S curl",
            Some(BackendId::Arch),
            "error: unable to lock database",
        );
        let arch_hint =
            lock_failure_hint(&arch, &["error: unable to lock database".into()]).unwrap();
        assert!(arch_hint.contains("ps -C pacman") && arch_hint.contains("db.lck"));

        let unknown = make_exec(
            "custom-pm install curl",
            None,
            "error: unable to lock database",
        );
        let unknown_hint =
            lock_failure_hint(&unknown, &["error: unable to lock database".into()]).unwrap();
        assert!(!unknown_hint.contains("db.lck") && !unknown_hint.contains("pacman"));
    }

    #[test]
    fn completion_hides_cursor_omits_unknown_total_and_shows_last_tail_lines() {
        use rig_core::TermCell;

        let theme = resolve_theme(&rig_core::ThemeId::TokyoNight, ColorDepth::Truecolor);
        let icons = detect_icon_mode(
            IconMode::Unicode,
            Some("xterm-256color"),
            Some("C.UTF-8"),
            None,
        );

        // TermPaneWidget hides the reversed cursor block when show_cursor(false).
        let mut snap = rig_core::TermSnapshot::empty(10, 2);
        snap.cursor.visible = true;
        snap.cursor.row = 0;
        snap.cursor.col = 3;
        snap.cells[3] = TermCell {
            ch: 'X',
            width: 1,
            ..Default::default()
        };
        let mut buf_on = Buffer::empty(Rect::new(0, 0, 10, 2));
        TermPaneWidget::new(&snap, &theme)
            .show_cursor(true)
            .render(Rect::new(0, 0, 10, 2), &mut buf_on);
        assert!(buf_on[(3, 0)].modifier.contains(Modifier::REVERSED));

        let mut buf_off = Buffer::empty(Rect::new(0, 0, 10, 2));
        TermPaneWidget::new(&snap, &theme)
            .show_cursor(false)
            .render(Rect::new(0, 0, 10, 2), &mut buf_off);
        assert!(!buf_off[(3, 0)].modifier.contains(Modifier::REVERSED));

        // Completion header omits "unknown" total when total_pkgs is None and renders banner.
        let mut exec = ExecModalState::new("apt-get -y upgrade".into(), false);
        exec.running = false;
        exec.term_expanded = false;
        exec.progress.finished_pkgs = 136;
        exec.progress.total_pkgs = None;
        exec.completion = Some(ExecCompletion {
            exit_code: Some(0),
            interrupted: false,
            success: true,
            tail_lines: (1..=40).map(|i| format!("line-{i:02}")).collect(),
            applied: Vec::new(),
            download_size: None,
            net_size_delta: None,
        });
        let lines = build_progress_header_lines(&exec, &theme, &icons, false, 90);
        let joined: String = lines
            .iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("SUCCEEDED"), "got:\n{joined}");
        assert!(joined.contains("Packages processed: 136"), "got:\n{joined}");
        assert!(!joined.contains("unknown"), "got:\n{joined}");

        // Summary modal displays the most recent tail lines (line-40), not only line-01..10.
        let mut modal_buf = Buffer::empty(Rect::new(0, 0, 120, 30));
        render_exec_modal(
            &exec,
            &theme,
            &icons,
            false,
            Rect::new(0, 0, 120, 30),
            &mut modal_buf,
        );
        let rendered = (0..30)
            .map(|y| {
                (0..120)
                    .map(|x| modal_buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            rendered.contains("line-40"),
            "expected trailing line:\n{rendered}"
        );
        assert!(
            !rendered.contains("line-01"),
            "should show tail, not head:\n{rendered}"
        );
        assert!(
            rendered.contains("last "),
            "expected tail count label:\n{rendered}"
        );
    }
}
