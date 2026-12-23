use std::fs::File;
use std::io::{self, Write};
use std::panic;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use rustix::fs::{Mode, OFlags};

use crossterm::cursor::{MoveTo, Show};
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
};
use crossterm::execute;
use crossterm::terminal::{
    Clear, ClearType, EndSynchronizedUpdate, EnterAlternateScreen, LeaveAlternateScreen,
    disable_raw_mode, enable_raw_mode,
};

static TERMINAL_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Writes terminal restoration escape sequences to an arbitrary writer.
/// Always emits `EndSynchronizedUpdate`, `OSC 9;4;0`, `DisableBracketedPaste`, `Show`,
/// `DisableMouseCapture`, and `LeaveAlternateScreen`.
pub fn write_restore_sequences<W: Write>(writer: &mut W) -> io::Result<()> {
    writer.write_all(b"\x1b]9;4;0\x1b\\")?;
    execute!(
        writer,
        EndSynchronizedUpdate,
        DisableBracketedPaste,
        Show,
        DisableMouseCapture,
        LeaveAlternateScreen
    )?;
    writer.flush()
}

/// Best-effort restoration called on both normal drop and the panic hook (required when
/// release profile uses `panic = "abort"`, where `Drop` does not execute — `RT-27c`).
pub fn restore_terminal_best_effort() {
    if TERMINAL_ACTIVE.swap(false, Ordering::SeqCst) {
        let mut stdout = io::stdout();
        let _ = write_restore_sequences(&mut stdout);
        let _ = disable_raw_mode();
    }
}

/// Installs `color-eyre` and wraps the panic hook so terminal state is ALWAYS restored
/// before any panic report is printed, even under `panic = "abort"`.
pub fn install_panic_hook(log_path: Option<PathBuf>) -> color_eyre::Result<()> {
    color_eyre::install()?;
    let prev_hook = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        restore_terminal_best_effort();
        if let Some(path) = &log_path
            && let Ok(fd) = rustix::fs::open(
                path,
                OFlags::CREATE | OFlags::APPEND | OFlags::WRONLY | OFlags::NOFOLLOW,
                Mode::from_raw_mode(0o600),
            )
        {
            let mut f = File::from(fd);
            let _ = writeln!(f, "PANIC: {info}");
        }
        prev_hook(info);
    }));
    Ok(())
}

/// RAII guard for raw mode + alternate screen + mouse capture.
pub struct TerminalSession;

impl TerminalSession {
    pub fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        if let Err(err) = execute!(
            stdout,
            EnterAlternateScreen,
            Clear(ClearType::All),
            MoveTo(0, 0),
            EnableMouseCapture,
            EnableBracketedPaste
        ) {
            let _ = disable_raw_mode();
            return Err(err);
        }
        TERMINAL_ACTIVE.store(true, Ordering::SeqCst);
        Ok(Self)
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        restore_terminal_best_effort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rt27c_restore_sequences_include_sync_mouse_and_alt_screen() {
        let mut buf = Vec::new();
        write_restore_sequences(&mut buf).unwrap();
        let s = String::from_utf8_lossy(&buf);
        // EndSynchronizedUpdate = CSI ? 2026 l
        assert!(
            s.contains("\x1b[?2026l"),
            "missing EndSynchronizedUpdate: {s:?}"
        );
        // LeaveAlternateScreen = CSI ? 1049 l
        assert!(
            s.contains("\x1b[?1049l"),
            "missing LeaveAlternateScreen: {s:?}"
        );
        // DisableMouseCapture clears mouse tracking modes (1000l / 1002l / 1003l / 1006l)
        assert!(
            s.contains("\x1b[?1000l"),
            "missing DisableMouseCapture: {s:?}"
        );
        // DisableBracketedPaste = CSI ? 2004 l
        assert!(
            s.contains("\x1b[?2004l"),
            "missing DisableBracketedPaste: {s:?}"
        );
        // OSC 9;4;0 clears taskbar/tab progress bar
        assert!(
            s.contains("\x1b]9;4;0\x1b\\"),
            "missing OSC 9;4 clear: {s:?}"
        );
    }
}
