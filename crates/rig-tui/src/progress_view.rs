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
    AppliedChange, ByteSize, IconMode, PhaseStatus, PkgStep, ProgressSignal, TxOp, format_bytes_iec,
};

use crate::state::ExecModalState;
use crate::term_pane::TermPaneWidget;
use crate::theme::IconSet;

/// Formats a strict sub-cell horizontal progress bar (`▏▎▍▌▋▊▉█`) from an observed
/// `0.0..=1.0` ratio. Never advances without observed progress (`no-fake-data`).
#[must_use]
pub fn format_subcell_bar(fraction: f64, width: usize, icons: &IconSet) -> String {
    if width == 0 {
        return String::new();
    }
    let clamped = fraction.clamp(0.0, 1.0);
    let total_eighths = (clamped * (width * 8) as f64).round() as usize;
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

/// Computes the exact inner PTY `(cols, rows)` for the embedded terminal pane given `viewport`.
#[must_use]
pub fn exec_term_inner_size(viewport: (u16, u16)) -> (u16, u16) {
    let area = Rect::new(0, 0, viewport.0.max(20), viewport.1.max(12));
    let popup = exec_popup_rect(area);
    let inner = Rect::new(
        popup.x + 2,
        popup.y + 1,
        popup.width.saturating_sub(4),
        popup.height.saturating_sub(2),
    );
    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3), // base stepper + status header
            Constraint::Min(4),    // live VT pane
            Constraint::Length(1), // footer hints
        ])
        .split(inner);
    let term_box = sections[1];
    (
        term_box.width.saturating_sub(4).max(20),
        term_box.height.saturating_sub(2).max(4),
    )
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

fn build_progress_header_lines(
    exec: &ExecModalState,
    theme: &crate::theme::ResolvedTheme,
    icons: &IconSet,
    reduced_motion: bool,
    width: u16,
) -> Vec<Line<'static>> {
    if !exec.running && exec.full_log_view {
        let elapsed_secs = exec.progress.elapsed.as_secs();
        let (icon, color, word) = match &exec.completion {
            Some(d) if d.success => (icons.installed, theme.success, "Completed"),
            Some(d) if d.interrupted => (icons.warning, theme.warning, "Interrupted"),
            _ => (icons.failed, theme.danger, "Failed"),
        };
        return vec![Line::from(vec![
            Span::styled(
                format!("{icon} {word}"),
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(
                    "  ·  Full Log ({:02}:{:02})",
                    elapsed_secs / 60,
                    elapsed_secs % 60
                ),
                theme.muted_style(),
            ),
        ])];
    }

    let mut lines = Vec::with_capacity(5);
    lines.push(build_phase_stepper_line(exec, theme, icons, reduced_motion));

    let active_signal = exec.progress.phases.iter().find_map(|p| match &p.status {
        PhaseStatus::Active(sig) => Some((p.kind, sig)),
        _ => None,
    });

    match (&exec.completion, active_signal) {
        (Some(done), _) => {
            let (status_icon, status_color, status_text) = if done.success {
                (icons.installed, theme.success, "Completed")
            } else if done.interrupted {
                (icons.warning, theme.warning, "Interrupted by signal")
            } else {
                (icons.failed, theme.danger, "Exited with error")
            };
            let elapsed_secs = exec.progress.elapsed.as_secs();
            let mut head = vec![
                Span::styled(format!("{status_icon} "), Style::default().fg(status_color)),
                Span::styled(
                    status_text.to_owned(),
                    Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!(
                        "  ·  elapsed {:02}:{:02}",
                        elapsed_secs / 60,
                        elapsed_secs % 60
                    ),
                    theme.muted_style(),
                ),
            ];
            if let Some(summary) = format_applied_summary(&done.applied) {
                head.push(Span::styled(
                    format!("  ·  {summary}"),
                    Style::default().fg(theme.info),
                ));
            }
            lines.push(Line::from(head));

            let mut metrics = vec![format!(
                "Packages: {} / {}",
                exec.progress.finished_pkgs,
                exec.progress
                    .total_pkgs
                    .map_or_else(|| "unknown".to_owned(), |n| n.to_string())
            )];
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
            lines.push(Line::from(Span::styled(
                metrics.join("   "),
                theme.muted_style(),
            )));
        }
        (
            None,
            Some((
                kind,
                sig @ ProgressSignal::Determinate {
                    done,
                    total,
                    bytes_done,
                    bytes_total,
                    speed_bps,
                    eta_secs,
                },
            )),
        ) => {
            let bar_w = usize::from(width).saturating_sub(36).clamp(10, 36);
            // Separate overall package progress bar when both finished and total_pkgs are observed.
            if let Some(pkg_total) = exec.progress.total_pkgs
                && pkg_total > 0
            {
                let pkg_frac =
                    (exec.progress.finished_pkgs.min(pkg_total)) as f64 / pkg_total as f64;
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
                            pkg_frac * 100.0,
                            exec.progress.finished_pkgs.min(pkg_total)
                        ),
                        Style::default().fg(theme.text),
                    ),
                ]));
            }

            // Byte-level bar when both bytes_done and bytes_total are observed; otherwise signal bar.
            if let (Some(bd), Some(bt)) = (bytes_done, bytes_total)
                && *bt > 0
            {
                let byte_frac = (*bd).min(*bt) as f64 / *bt as f64;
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
                            byte_frac * 100.0,
                            format_bytes_iec(ByteSize((*bd).min(*bt))),
                            format_bytes_iec(ByteSize(*bt))
                        ),
                        Style::default().fg(theme.text),
                    ),
                ]));
            } else if exec.progress.total_pkgs.is_none()
                || *total != exec.progress.total_pkgs.unwrap_or(0)
            {
                let frac = sig.fraction().unwrap_or(0.0);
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
                        format!(" {:>5.1}% ({done}/{total})", frac * 100.0),
                        Style::default().fg(theme.text),
                    ),
                ]));
            }

            let speed_txt = speed_bps.map_or_else(
                || "unknown".to_owned(),
                |bps| format!("{}/s", format_bytes_iec(ByteSize(bps))),
            );
            let eta_txt = eta_secs.map_or_else(|| "unknown".to_owned(), |s| format!("{s}s"));
            lines.push(Line::from(Span::styled(
                format!("Speed: {speed_txt}   ETA: {eta_txt}"),
                theme.muted_style(),
            )));
        }
        (None, Some((_, ProgressSignal::Indeterminate { .. }))) | (None, None) => {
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

    let title = format!(" {} — {} ", exec.command_label, status_badge);
    let block = Block::default()
        .title(Span::styled(
            title,
            Style::default()
                .fg(match &exec.completion {
                    None => theme.accent,
                    Some(d) if d.success => theme.success,
                    Some(_) => theme.danger,
                })
                .add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(border_ty)
        .border_style(theme.border_style(true))
        .style(theme.surface_style())
        .padding(Padding::horizontal(1));
    let inner = block.inner(popup);
    block.render(popup, buf);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let header_lines = build_progress_header_lines(exec, theme, icons, reduced_motion, inner.width);
    let header_h = (header_lines.len() as u16).min(inner.height.saturating_sub(5).max(1));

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
        let term_title = match &exec.term_snapshot {
            Some(snap) => {
                let mut label = format!(" Live Terminal ({}x{}", snap.cols, snap.rows);
                if snap.scroll_offset > 0 {
                    label.push_str(&format!(" · ↑{}", snap.scroll_offset));
                }
                label.push(')');
                if exec.interactive && exec.running {
                    label.push_str(" [INTERACTIVE]");
                }
                label.push_str(" [t Hide] ");
                label
            }
            None => " Live Terminal [t Hide] ".to_owned(),
        };
        let term_block = Block::default()
            .title(Span::styled(
                term_title,
                Style::default()
                    .fg(if exec.interactive {
                        theme.warning
                    } else {
                        theme.accent_alt
                    })
                    .add_modifier(Modifier::BOLD),
            ))
            .borders(Borders::ALL)
            .border_type(border_ty)
            .border_style(theme.border_style(exec.interactive))
            .style(theme.surface_style())
            .padding(Padding::horizontal(1));
        let term_inner = term_block.inner(sections[1]);
        term_block.render(sections[1], buf);

        if let Some(snap) = &exec.term_snapshot {
            TermPaneWidget::new(snap, theme).render(term_inner, buf);
        } else {
            Paragraph::new(Line::from(Span::styled(
                "Waiting for terminal output...",
                theme.muted_style(),
            )))
            .render(term_inner, buf);
        }
    } else {
        let msg = if let Some(done) = &exec.completion {
            let mut lines = vec![Line::from(Span::styled(
                if done.success {
                    "Command completed successfully."
                } else if done.interrupted {
                    "Command interrupted. Press t or l to inspect terminal output."
                } else {
                    "Command failed. Press t or l to inspect terminal output."
                },
                Style::default().fg(if done.success {
                    theme.success
                } else if done.interrupted {
                    theme.warning
                } else {
                    theme.danger
                }),
            ))];

            let failed_pkgs: Vec<String> = exec
                .progress
                .pkgs
                .iter()
                .filter(|&(_, &s)| s == PkgStep::Failed)
                .map(|(k, _)| format!("{}/{}", k.repo, k.name))
                .collect();
            if !failed_pkgs.is_empty() {
                lines.push(Line::raw(""));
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
            }

            if !done.tail_lines.is_empty() {
                lines.push(Line::raw(""));
                for tail in done.tail_lines.iter().take(10) {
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

            if !done.success
                && done.tail_lines.iter().any(|l| {
                    l.contains("unable to lock database") || l.contains("could not lock database")
                })
            {
                lines.push(Line::raw(""));
                lines.push(Line::from(Span::styled(
                    if exec.origin_plan.is_some() {
                        "Next step: check running package managers (ps -C pacman), remove stale db.lck manually, then press r."
                    } else {
                        "Next step: check running package managers (ps -C pacman) and remove stale db.lck manually."
                    },
                    Style::default().fg(theme.warning),
                )));
            }
            lines
        } else {
            vec![Line::from(Span::styled(
                "Live terminal collapsed — press t to expand.",
                theme.muted_style(),
            ))]
        };
        Paragraph::new(msg)
            .wrap(Wrap { trim: false })
            .render(sections[1], buf);
    }

    let (footer_text, footer_style) = if exec.running && exec.interactive {
        (
            "Interactive PTY input active · Ctrl+] Leave Interactive  PgUp/PgDn Scroll  Ctrl+C Signal",
            theme.muted_style(),
        )
    } else if exec.running && exec.confirm_cancel {
        (
            "Cancel running transaction? [y/c] Confirm  [any other key/Esc] Keep running",
            Style::default()
                .fg(theme.warning)
                .add_modifier(Modifier::BOLD),
        )
    } else if exec.running {
        (
            "t Toggle Terminal  i Interactive Mode  PgUp/PgDn Scroll  c Cancel",
            theme.muted_style(),
        )
    } else {
        let can_retry =
            exec.completion.as_ref().is_some_and(|c| !c.success) && exec.origin_plan.is_some();
        let text = match (can_retry, exec.full_log_view) {
            (true, true) => {
                "r Retry Interactively  l Summary  t Toggle Terminal  PgUp/PgDn Scroll  Enter/Esc Close"
            }
            (true, false) => {
                "r Retry Interactively  l Full Log  t Toggle Terminal  PgUp/PgDn Scroll  Enter/Esc Close"
            }
            (false, true) => "l Summary  t Toggle Terminal  PgUp/PgDn Scroll  Enter/Esc Close",
            (false, false) => "l Full Log  t Toggle Terminal  PgUp/PgDn Scroll  Enter/Esc Close",
        };
        (text, theme.muted_style())
    };
    Paragraph::new(Line::from(Span::styled(footer_text, footer_style))).render(sections[2], buf);
}
