use std::io::{self, BufWriter, Write};
use std::pin::Pin;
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
use rig_core::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use rig_tui::{AppState, Effect, Msg, update, view};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;

const FRAME_BUDGET: Duration = Duration::from_micros(16_667);

/// Pure event-driven runtime loop (`DESIGN.md` §1.3):
/// - Zero active timers when idle (~0% idle CPU, `RT-14`)
/// - Drains all ready events before drawing (`coalescing`)
/// - Capped at 60 fps (`16.67 ms`) with trailing flush
/// - Wraps every frame in `DEC ?2026` (`BeginSynchronizedUpdate` / `EndSynchronizedUpdate`)
pub async fn run_event_loop(
    state: &mut AppState,
    msg_rx: &mut mpsc::Receiver<Msg>,
) -> io::Result<()> {
    let stdout = io::stdout();
    let backend = CrosstermBackend::new(BufWriter::new(stdout));
    let mut terminal = Terminal::new(backend)?;
    terminal.hide_cursor()?;

    if let Ok((cols, rows)) = crossterm::terminal::size() {
        let _ = update(state, Msg::Resize(cols, rows));
    }

    let mut events = event::EventStream::new();
    let mut sigint = signal(SignalKind::interrupt())?;
    let mut sigterm = signal(SignalKind::terminate())?;
    let mut last_draw: Option<Instant>;

    // Paint initial frame immediately so first-frame latency is minimal.
    draw_synchronized(&mut terminal, state)?;
    state.dirty = false;
    last_draw = Some(Instant::now());

    loop {
        if state.should_quit {
            break;
        }

        // Only arm a frame-cap timer when `dirty` is queued behind the 60 fps cap.
        // When idle (`!state.dirty`), NO timer is scheduled => ~0% CPU.
        let frame_sleep = if state.dirty {
            let remaining = match last_draw {
                Some(prev) => FRAME_BUDGET.saturating_sub(prev.elapsed()),
                None => Duration::ZERO,
            };
            Some(tokio::time::sleep(remaining))
        } else {
            None
        };

        tokio::select! {
            biased;
            _ = sigint.recv() => {
                let _ = update(state, Msg::Quit);
            }
            _ = sigterm.recv() => {
                let _ = update(state, Msg::Quit);
            }
            maybe_ct = next_crossterm_event(&mut events) => {
                match maybe_ct {
                    Some(Ok(ev)) => {
                        if let Some(msg) = map_crossterm_event(ev) {
                            handle_msg(state, msg);
                        }
                        // Coalesce all immediately buffered terminal events before drawing.
                        while !state.should_quit && event::poll(Duration::ZERO)? {
                            let ev = event::read()?;
                            if let Some(msg) = map_crossterm_event(ev) {
                                handle_msg(state, msg);
                            }
                        }
                    }
                    Some(Err(err)) => return Err(err),
                    None => break,
                }
            }
            Some(msg) = msg_rx.recv() => {
                handle_msg(state, msg);
                while !state.should_quit {
                    match msg_rx.try_recv() {
                        Ok(extra) => handle_msg(state, extra),
                        Err(_) => break,
                    }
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

        if state.dirty {
            let can_draw_now = match last_draw {
                Some(prev) => prev.elapsed() >= FRAME_BUDGET,
                None => true,
            };
            if can_draw_now {
                draw_synchronized(&mut terminal, state)?;
                state.dirty = false;
                last_draw = Some(Instant::now());
            }
        }
    }

    Ok(())
}

fn handle_msg(state: &mut AppState, msg: Msg) {
    for effect in update(state, msg) {
        match effect {
            Effect::Exit => {
                state.should_quit = true;
            }
            Effect::SaveTheme(_theme_id) => {
                // Config persistence is deferred until settings UX is wired in later milestones.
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
    // Filter strictly to KeyEventKind::Press to avoid duplicate press/release events.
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
