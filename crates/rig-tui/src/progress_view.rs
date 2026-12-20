use ratatui_core::buffer::Buffer;
use ratatui_core::layout::{Constraint, Direction, Layout, Rect};
use ratatui_core::style::{Modifier, Style};
use ratatui_core::text::{Line, Span};
use ratatui_core::widgets::Widget;
use ratatui_widgets::block::{Block, Padding};
use ratatui_widgets::borders::{BorderType, Borders};
use ratatui_widgets::clear::Clear;
use ratatui_widgets::paragraph::{Paragraph, Wrap};
use rig_core::{IconMode, PhaseStatus, ProgressSignal};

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
            '░'
        });
    }
    out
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
            Constraint::Length(3), // status / progress header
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
        Some(done) if done.success => format!("✓ Succeeded ({mins:02}:{secs:02})"),
        Some(done) if done.interrupted => format!("▲ Interrupted ({mins:02}:{secs:02})"),
        Some(done) => format!(
            "✗ Failed (exit {}) ({mins:02}:{secs:02})",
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

    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(4),
            Constraint::Length(1),
        ])
        .split(inner);

    render_progress_header(exec, theme, icons, reduced_motion, sections[0], buf);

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
                } else {
                    "Command failed. Press t to inspect terminal output."
                },
                Style::default().fg(if done.success {
                    theme.success
                } else {
                    theme.danger
                }),
            ))];
            for tail in done.tail_lines.iter().take(6) {
                lines.push(Line::from(Span::styled(tail.as_str(), theme.muted_style())));
            }
            if !done.success
                && done.tail_lines.iter().any(|l| {
                    l.contains("unable to lock database") || l.contains("could not lock database")
                })
            {
                lines.push(Line::raw(""));
                lines.push(Line::from(Span::styled(
                    "Next step: check running package managers (ps -C pacman), remove stale db.lck manually, then press r.",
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

    let footer_text = if exec.running && exec.interactive {
        "Interactive PTY input active · Ctrl+] Leave Interactive  PgUp/PgDn Scroll  Ctrl+C Signal"
    } else if exec.running {
        "t Toggle Terminal  i Interactive Mode  PgUp/PgDn Scroll  c Cancel"
    } else if exec.completion.as_ref().is_some_and(|c| !c.success) {
        "r Retry Interactively  l Full Log  t Toggle Terminal  PgUp/PgDn Scroll  Enter/Esc Close"
    } else {
        "l Full Log  t Toggle Terminal  PgUp/PgDn Scroll  Enter/Esc Close"
    };
    Paragraph::new(Line::from(Span::styled(footer_text, theme.muted_style())))
        .render(sections[2], buf);
}

fn render_progress_header(
    exec: &ExecModalState,
    theme: &crate::theme::ResolvedTheme,
    icons: &IconSet,
    reduced_motion: bool,
    area: Rect,
    buf: &mut Buffer,
) {
    let active_signal = exec.progress.phases.iter().find_map(|p| match &p.status {
        PhaseStatus::Active(sig) => Some((p.kind, sig)),
        _ => None,
    });

    let mut lines = Vec::new();
    match (&exec.completion, active_signal) {
        (Some(done), _) => {
            let status_icon = if done.success {
                icons.installed
            } else {
                icons.failed
            };
            lines.push(Line::from(vec![
                Span::styled(
                    format!("{status_icon} "),
                    Style::default().fg(if done.success {
                        theme.success
                    } else {
                        theme.danger
                    }),
                ),
                Span::styled(
                    if done.success {
                        "Completed"
                    } else if done.interrupted {
                        "Interrupted by signal"
                    } else {
                        "Exited with error"
                    },
                    Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
                ),
            ]));
            lines.push(Line::from(Span::styled(
                format!(
                    "Finished packages: {} / {}",
                    exec.progress.finished_pkgs,
                    exec.progress
                        .total_pkgs
                        .map_or_else(|| "unknown".to_owned(), |n| n.to_string())
                ),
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
                    speed_bps,
                    eta_secs,
                    ..
                },
            )),
        ) => {
            let frac = sig.fraction().unwrap_or(0.0);
            let bar_w = usize::from(area.width).saturating_sub(34).clamp(10, 36);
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
            let speed_txt = speed_bps.map_or_else(
                || "unknown".to_owned(),
                |bps| format!("{}/s", rig_core::format_bytes_iec(rig_core::ByteSize(bps))),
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
                Span::styled(label_text, Style::default().fg(theme.text)),
            ]));
            lines.push(Line::from(Span::styled(
                "Progress: indeterminate   Speed / ETA: unknown",
                theme.muted_style(),
            )));
        }
    }

    Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .render(area, buf);
}
