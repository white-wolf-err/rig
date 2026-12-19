use std::io::{self, BufWriter, Write};
use std::pin::Pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::{Duration, Instant};

use crossterm::event::{
    self, Event as CrosstermEvent, KeyCode as CtKeyCode, KeyEvent as CtKeyEvent, KeyEventKind,
    KeyModifiers as CtKeyModifiers, MouseButton as CtMouseButton, MouseEvent as CtMouseEvent,
    MouseEventKind as CtMouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate};
use futures_core::Stream;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use rig_core::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind, TermSnapshot,
};
use rig_exec::{PtyCommandSpec, PtyController, PtyHandle};
use rig_tui::{AppState, Effect, Msg, exec_term_inner_size, update, view};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{mpsc, watch};

const FRAME_BUDGET: Duration = Duration::from_micros(16_667);
const EXEC_TICK_INTERVAL: Duration = Duration::from_millis(100);

pub struct InitialExec {
    pub spec: PtyCommandSpec,
    pub interactive: bool,
    pub label: String,
}

struct ActiveExec {
    ctrl: PtyController,
    term_rx: watch::Receiver<Arc<TermSnapshot>>,
    started_at: Instant,
}

/// Frame-rate limiter helper tested directly for 60 fps cap + trailing flush (`RT-13`).
#[derive(Debug, Default)]
pub struct FrameGate {
    last_draw: Option<Instant>,
}

impl FrameGate {
    #[must_use]
    pub fn should_draw_now(&self, dirty: bool, now: Instant) -> bool {
        if !dirty {
            return false;
        }
        match self.last_draw {
            Some(prev) => now.saturating_duration_since(prev) >= FRAME_BUDGET,
            None => true,
        }
    }

    #[must_use]
    pub fn next_deadline(&self, dirty: bool, now: Instant) -> Option<Duration> {
        if !dirty {
            return None;
        }
        let rem = match self.last_draw {
            Some(prev) => FRAME_BUDGET.saturating_sub(now.saturating_duration_since(prev)),
            None => Duration::ZERO,
        };
        Some(rem)
    }

    pub fn mark_drawn(&mut self, now: Instant) {
        self.last_draw = Some(now);
    }
}

/// Pure event-driven runtime loop (`DESIGN.md` §1.3):
/// - Zero active timers when idle (~0% idle CPU, `RT-14`)
/// - Drains all ready events before drawing (`coalescing`)
/// - Capped at 60 fps (`16.67 ms`) with trailing flush (`RT-13`)
/// - Wraps every frame in `DEC ?2026` (`BeginSynchronizedUpdate` / `EndSynchronizedUpdate`)
pub async fn run_event_loop(
    state: &mut AppState,
    msg_tx: mpsc::Sender<Msg>,
    msg_rx: &mut mpsc::Receiver<Msg>,
    initial_exec: Option<InitialExec>,
) -> io::Result<()> {
    let stdout = io::stdout();
    let backend = CrosstermBackend::new(BufWriter::new(stdout));
    let mut terminal = Terminal::new(backend)?;
    terminal.hide_cursor()?;

    if let Ok((cols, rows)) = crossterm::terminal::size() {
        let _ = update(state, Msg::Resize(cols, rows));
    }

    let mut active_exec: Option<ActiveExec> = None;
    if let Some(mut init) = initial_exec {
        let (tcols, trows) = exec_term_inner_size(state.viewport);
        init.spec = init.spec.size(tcols, trows);
        match PtyHandle::spawn(init.spec) {
            Ok(handle) => {
                let ctrl = handle.controller();
                let term_rx = handle.subscribe_snapshots();
                let _ = update(
                    state,
                    Msg::ExecStarted {
                        command_label: init.label,
                        interactive: init.interactive,
                    },
                );
                let initial_snap = ctrl.latest_snapshot();
                let _ = update(state, Msg::TermSnapshotReady(initial_snap));
                active_exec = Some(ActiveExec {
                    ctrl,
                    term_rx,
                    started_at: Instant::now(),
                });

                let tx = msg_tx.clone();
                tokio::task::spawn_blocking(move || match handle.wait() {
                    Ok(done) => {
                        let _ = tx.blocking_send(Msg::ExecFinished {
                            exit_code: done.exit_status.code(),
                            interrupted: done.interrupted,
                            success: done.exit_status.success() && !done.interrupted,
                            tail_lines: done.tail_lines,
                            applied: Vec::new(),
                        });
                    }
                    Err(err) => {
                        let _ = tx.blocking_send(Msg::ExecFinished {
                            exit_code: None,
                            interrupted: false,
                            success: false,
                            tail_lines: vec![err.to_string()],
                            applied: Vec::new(),
                        });
                    }
                });
            }
            Err(err) => {
                let _ = update(state, Msg::StatusNotice(format!("Exec failed: {err}")));
            }
        }
    }

    let mut events = event::EventStream::new();
    let mut sigint = signal(SignalKind::interrupt())?;
    let mut sigterm = signal(SignalKind::terminate())?;
    let mut gate = FrameGate::default();

    // Paint initial frame immediately so first-frame latency is minimal.
    draw_synchronized(&mut terminal, state)?;
    state.dirty = false;
    gate.mark_drawn(Instant::now());

    loop {
        if state.should_quit {
            break;
        }

        let now = Instant::now();
        let frame_sleep = gate.next_deadline(state.dirty, now).map(tokio::time::sleep);
        let exec_running = state.has_running_exec() && active_exec.is_some();
        let exec_sleep = if exec_running {
            Some(tokio::time::sleep(EXEC_TICK_INTERVAL))
        } else {
            None
        };

        tokio::select! {
            biased;
            _ = sigint.recv() => {
                if let Some(exec) = &active_exec && state.has_running_exec() {
                    let _ = exec.ctrl.interrupt();
                }
                let _ = update(state, Msg::Quit);
            }
            _ = sigterm.recv() => {
                let _ = update(state, Msg::Quit);
            }
            maybe_ct = next_crossterm_event(&mut events) => {
                match maybe_ct {
                    Some(Ok(ev)) => {
                        if let Some(msg) = map_crossterm_event(ev) {
                            handle_msg(state, msg, active_exec.as_ref());
                        }
                        while !state.should_quit && event::poll(Duration::ZERO)? {
                            let ev = event::read()?;
                            if let Some(msg) = map_crossterm_event(ev) {
                                handle_msg(state, msg, active_exec.as_ref());
                            }
                        }
                    }
                    Some(Err(err)) => return Err(err),
                    None => break,
                }
            }
            res = async {
                if let Some(exec) = &mut active_exec {
                    exec.term_rx.changed().await
                } else {
                    std::future::pending().await
                }
            }, if active_exec.is_some() => {
                if res.is_ok()
                    && let Some(exec) = &active_exec
                {
                    let snap = exec.term_rx.borrow().clone();
                    handle_msg(state, Msg::TermSnapshotReady(snap), active_exec.as_ref());
                }
            }
            Some(msg) = msg_rx.recv() => {
                handle_msg(state, msg, active_exec.as_ref());
                while !state.should_quit {
                    match msg_rx.try_recv() {
                        Ok(extra) => handle_msg(state, extra, active_exec.as_ref()),
                        Err(_) => break,
                    }
                }
            }
            _ = async {
                if let Some(sleep) = exec_sleep {
                    sleep.await;
                }
            }, if exec_running => {
                if let Some(exec) = &active_exec {
                    handle_msg(
                        state,
                        Msg::ExecTick { elapsed: exec.started_at.elapsed() },
                        active_exec.as_ref(),
                    );
                }
            }
            _ = async {
                if let Some(sleep) = frame_sleep {
                    sleep.await;
                }
            }, if state.dirty => {}
        }

        if state.should_quit {
            break;
        }

        if !state.has_running_exec() && active_exec.as_ref().is_some_and(|e| e.ctrl.has_exited()) {
            // Keep final snapshot rendered; clear active_exec only after completion settled.
            active_exec = None;
        }

        let now = Instant::now();
        if gate.should_draw_now(state.dirty, now) {
            draw_synchronized(&mut terminal, state)?;
            state.dirty = false;
            gate.mark_drawn(now);
        }
    }

    Ok(())
}

fn handle_msg(state: &mut AppState, msg: Msg, active_exec: Option<&ActiveExec>) {
    for effect in update(state, msg) {
        match effect {
            Effect::Exit => {
                state.should_quit = true;
            }
            Effect::SaveTheme(_theme_id) => {}
            Effect::TermWrite(bytes) => {
                if let Some(exec) = active_exec {
                    let _ = exec.ctrl.write_input(&bytes);
                }
            }
            Effect::TermResize { cols, rows } => {
                if let Some(exec) = active_exec {
                    let _ = exec.ctrl.resize(cols, rows);
                }
            }
            Effect::TermScroll(offset) => {
                if let Some(exec) = active_exec {
                    exec.ctrl.set_scroll_offset(offset);
                }
            }
            Effect::CancelExec => {
                if let Some(exec) = active_exec {
                    let ctrl = exec.ctrl.clone();
                    tokio::task::spawn_blocking(move || {
                        let _ = ctrl.cancel_with_escalation();
                    });
                }
            }
        }
    }
}

fn draw_synchronized<W: Write>(
    terminal: &mut Terminal<CrosstermBackend<BufWriter<W>>>,
    state: &AppState,
) -> io::Result<()> {
    let mut out = io::stdout();
    execute!(out, BeginSynchronizedUpdate)?;
    let draw_res = terminal.draw(|frame| view(state, frame));
    let end_res = execute!(out, EndSynchronizedUpdate);
    draw_res?;
    end_res
}

async fn next_crossterm_event(
    stream: &mut event::EventStream,
) -> Option<io::Result<CrosstermEvent>> {
    std::future::poll_fn(|cx| match Pin::new(&mut *stream).poll_next(cx) {
        Poll::Ready(val) => Poll::Ready(val),
        Poll::Pending => Poll::Pending,
    })
    .await
}

fn map_crossterm_event(ev: CrosstermEvent) -> Option<Msg> {
    match ev {
        CrosstermEvent::Key(key) => map_key_event(key).map(Msg::Key),
        CrosstermEvent::Mouse(mouse) => map_mouse_event(mouse).map(Msg::Mouse),
        CrosstermEvent::Resize(cols, rows) => Some(Msg::Resize(cols, rows)),
        _ => None,
    }
}

fn map_key_event(key: CtKeyEvent) -> Option<KeyEvent> {
    if key.kind != KeyEventKind::Press {
        return None;
    }
    let code = match key.code {
        CtKeyCode::Char(c) => KeyCode::Char(c),
        CtKeyCode::Enter => KeyCode::Enter,
        CtKeyCode::Esc => KeyCode::Esc,
        CtKeyCode::Tab => KeyCode::Tab,
        CtKeyCode::BackTab => KeyCode::BackTab,
        CtKeyCode::Backspace => KeyCode::Backspace,
        CtKeyCode::Delete => KeyCode::Delete,
        CtKeyCode::Up => KeyCode::Up,
        CtKeyCode::Down => KeyCode::Down,
        CtKeyCode::Left => KeyCode::Left,
        CtKeyCode::Right => KeyCode::Right,
        CtKeyCode::Home => KeyCode::Home,
        CtKeyCode::End => KeyCode::End,
        CtKeyCode::PageUp => KeyCode::PageUp,
        CtKeyCode::PageDown => KeyCode::PageDown,
        CtKeyCode::F(n) => KeyCode::F(n),
        _ => return None,
    };
    let modifiers = KeyModifiers {
        shift: key.modifiers.contains(CtKeyModifiers::SHIFT),
        ctrl: key.modifiers.contains(CtKeyModifiers::CONTROL),
        alt: key.modifiers.contains(CtKeyModifiers::ALT),
    };
    Some(KeyEvent::new(code, modifiers))
}

fn map_mouse_event(mouse: CtMouseEvent) -> Option<MouseEvent> {
    let kind = match mouse.kind {
        CtMouseEventKind::Down(CtMouseButton::Left) => MouseEventKind::Down(MouseButton::Left),
        CtMouseEventKind::Down(CtMouseButton::Right) => MouseEventKind::Down(MouseButton::Right),
        CtMouseEventKind::Down(CtMouseButton::Middle) => MouseEventKind::Down(MouseButton::Middle),
        CtMouseEventKind::ScrollUp => MouseEventKind::ScrollUp,
        CtMouseEventKind::ScrollDown => MouseEventKind::ScrollDown,
        _ => return None,
    };
    Some(MouseEvent {
        kind,
        column: mouse.column,
        row: mouse.row,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rt13_frame_gate_caps_1000_chunks_over_100ms_to_60fps_with_trailing_flush() {
        let mut gate = FrameGate::default();
        let start = Instant::now();
        let mut dirty = false;
        let mut draws = 0_usize;

        // Pump 1,000 events across 100 ms (0.1 ms apart).
        for step in 0..1_000 {
            let now = start + Duration::from_micros(step * 100);
            dirty = true;
            if gate.should_draw_now(dirty, now) {
                draws += 1;
                dirty = false;
                gate.mark_drawn(now);
            }
        }
        // Trailing flush once frame budget elapses
        if dirty {
            let flush_at = start + Duration::from_millis(120);
            if gate.should_draw_now(dirty, flush_at) {
                draws += 1;
                gate.mark_drawn(flush_at);
            }
        }

        assert!(
            draws <= 7,
            "expected <= 7 draws in 100ms (60fps), got {draws}"
        );
        assert!(
            draws >= 6,
            "expected trailing flush + ~6 draws, got {draws}"
        );
    }
}
