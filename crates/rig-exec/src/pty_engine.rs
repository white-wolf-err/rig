use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::process::ExitStatus;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use parking_lot::FairMutex;
use pty_process::Size;
use pty_process::blocking::{Command as PtyCommandBuilder, Pty};
use rig_core::TermSnapshot;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use rustix::pipe::pipe;
use rustix::process::{Pid, Signal, kill_process_group};
use thiserror::Error;
use tokio::sync::watch;

use crate::vt::{AvtEmulator, TerminalEmulator};

/// Bounded lock yield chunk size matching Alacritty's `MAX_LOCKED_READ = u16::MAX`.
const MAX_LOCKED_READ: usize = u16::MAX as usize;
const READ_BUFFER_SIZE: usize = 1024 * 1024;
const DEFAULT_POST_EXIT_SILENCE_TIMEOUT: Duration = Duration::from_secs(2);
/// Delay after `SIGINT` before escalating to `SIGTERM` (Brief §5.2).
pub const CANCEL_INT_TO_TERM: Duration = Duration::from_secs(3);
/// Delay after `SIGTERM` before escalating to `SIGKILL` (`3 s + 5 s = 8 s` total, Brief §5.2).
pub const CANCEL_TERM_TO_KILL: Duration = Duration::from_secs(5);
const DROP_TERM_GRACE: Duration = Duration::from_millis(500);

#[derive(Debug, Error)]
pub enum PtyExecError {
    #[error("failed to allocate or configure PTY: {0}")]
    Pty(#[from] pty_process::Error),
    #[error("I/O failure while spawning or supervising PTY child: {0}")]
    Io(#[from] io::Error),
    #[error("OS syscall failure: {0}")]
    Errno(#[from] rustix::io::Errno),
}

/// Configuration for running a child process through the unified PTY + VT engine.
#[derive(Debug, Clone)]
pub struct PtyCommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// When true, scrubs `SUDO_ASKPASS` / `SSH_ASKPASS` in addition to `RIG_SUDO_PASS` (`F-01` / `RT-18`).
    pub scrub_askpass_env: bool,
    pub force_c_locale: bool,
    pub no_color: bool,
    pub cwd: Option<PathBuf>,
    pub cols: u16,
    pub rows: u16,
    pub scrollback_rows: usize,
    pub transcript_path: Option<PathBuf>,
    pub post_exit_silence_timeout: Duration,
}

impl PtyCommandSpec {
    #[must_use]
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            env: Vec::new(),
            scrub_askpass_env: true,
            force_c_locale: true,
            no_color: false,
            cwd: None,
            cols: 100,
            rows: 30,
            scrollback_rows: 5_000,
            transcript_path: None,
            post_exit_silence_timeout: DEFAULT_POST_EXIT_SILENCE_TIMEOUT,
        }
    }

    #[must_use]
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args = args.into_iter().map(Into::into).collect();
        self
    }

    #[must_use]
    pub fn size(mut self, cols: u16, rows: u16) -> Self {
        self.cols = cols.max(1);
        self.rows = rows.max(1);
        self
    }
}

#[derive(Debug, Clone)]
pub struct PtyCompletion {
    pub exit_status: ExitStatus,
    pub interrupted: bool,
    pub tail_lines: Vec<String>,
    pub scrollback_len: usize,
    pub final_snapshot: Arc<TermSnapshot>,
}

struct SharedState {
    emu: AvtEmulator,
    scroll_offset: usize,
}

/// Cloneable runtime control handle for resizing, writing keyboard input, scrolling, and cancelling
/// while another task awaits `PtyHandle::wait()`.
#[derive(Clone)]
pub struct PtyController {
    pty: Arc<Pty>,
    pgid: i32,
    shared: Arc<FairMutex<SharedState>>,
    snap_tx: watch::Sender<Arc<TermSnapshot>>,
    interrupted: Arc<AtomicBool>,
    child_exited: Arc<AtomicBool>,
}

impl PtyController {
    #[must_use]
    pub fn subscribe_snapshots(&self) -> watch::Receiver<Arc<TermSnapshot>> {
        self.snap_tx.subscribe()
    }

    #[must_use]
    pub fn latest_snapshot(&self) -> Arc<TermSnapshot> {
        self.snap_tx.borrow().clone()
    }

    #[must_use]
    pub fn has_exited(&self) -> bool {
        self.child_exited.load(Ordering::Acquire)
    }

    /// Resizes both the kernel PTY (`TIOCSWINSZ` -> `SIGWINCH`) and the `avt` grid (reflow).
    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), PtyExecError> {
        let cols = cols.max(1);
        let rows = rows.max(1);
        self.pty.resize(Size::new(rows, cols))?;
        let snap = {
            let mut guard = self.shared.lock();
            guard.emu.resize(cols, rows);
            Arc::new(guard.emu.snapshot(guard.scroll_offset))
        };
        let _ = self.snap_tx.send_replace(snap);
        Ok(())
    }

    /// Forwards keyboard bytes to the running child in the PTY (`RT-05` interactive parity).
    pub fn write_input(&self, bytes: &[u8]) -> io::Result<()> {
        let mut pty_ref: &Pty = &self.pty;
        pty_ref.write_all(bytes)?;
        pty_ref.flush()
    }

    pub fn set_scroll_offset(&self, offset: usize) {
        let snap = {
            let mut guard = self.shared.lock();
            guard.scroll_offset = offset;
            Arc::new(guard.emu.snapshot(guard.scroll_offset))
        };
        let _ = self.snap_tx.send_replace(snap);
    }

    pub fn interrupt(&self) -> io::Result<()> {
        self.signal_group(Signal::INT)
    }

    pub fn signal_group(&self, sig: Signal) -> io::Result<()> {
        if self.has_exited() {
            return Ok(());
        }
        if let Some(pid) = Pid::from_raw(self.pgid) {
            if matches!(sig, Signal::INT | Signal::TERM | Signal::KILL) {
                self.interrupted.store(true, Ordering::Release);
            }
            match kill_process_group(pid, sig) {
                Ok(()) => {}
                Err(rustix::io::Errno::SRCH) if self.has_exited() => {}
                Err(err) => return Err(io::Error::from(err)),
            }
        }
        Ok(())
    }

    /// Escalates cancellation cleanly: `SIGINT` -> 3 s `SIGTERM` -> 5 s `SIGKILL` (8 s total, Brief §5.2).
    pub fn cancel_with_escalation(&self) -> io::Result<()> {
        self.cancel_with_timeouts(CANCEL_INT_TO_TERM, CANCEL_TERM_TO_KILL)
    }

    /// Escalates cancellation (`SIGINT` -> `int_to_term` -> `SIGTERM` -> `term_to_kill` -> `SIGKILL`).
    pub fn cancel_with_timeouts(
        &self,
        int_to_term: Duration,
        term_to_kill: Duration,
    ) -> io::Result<()> {
        let _ = self.signal_group(Signal::INT);
        if self.wait_for_exit(int_to_term) {
            return Ok(());
        }

        let _ = self.signal_group(Signal::TERM);
        if self.wait_for_exit(term_to_kill) {
            return Ok(());
        }

        let _ = self.signal_group(Signal::KILL);
        Ok(())
    }

    fn wait_for_exit(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if self.has_exited() {
                return true;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            thread::sleep(remaining.min(Duration::from_millis(20)));
        }
    }
}

/// Live handle to a process supervised inside the unified PTY + VT engine.
pub struct PtyHandle {
    ctrl: PtyController,
    waiter_handle: Option<JoinHandle<io::Result<ExitStatus>>>,
    reader_handle: Option<JoinHandle<io::Result<()>>>,
}

fn set_nonblocking(fd: impl AsFd) -> rustix::io::Result<()> {
    let flags = fcntl_getfl(&fd)?;
    fcntl_setfl(&fd, flags | OFlags::NONBLOCK)
}

impl PtyHandle {
    /// Spawns a child command attached to a freshly sized PTY and starts the dedicated
    /// non-blocking reader OS thread (`never blocks on UI`) + child waiter thread.
    pub fn spawn(spec: PtyCommandSpec) -> Result<Self, PtyExecError> {
        let cols = spec.cols.max(1);
        let rows = spec.rows.max(1);
        let (pty, pts) = pty_process::blocking::open()?;
        pty.resize(Size::new(rows, cols))?;

        let mut cmd = PtyCommandBuilder::new(&spec.program);
        cmd = cmd.args(&spec.args);
        if let Some(cwd) = &spec.cwd {
            cmd = cmd.current_dir(cwd);
        }

        // Security & PTY sizing invariants (DESIGN.md §§1.5-1.6):
        // 1. Permanently strip RIG_SUDO_PASS from every child environment (`F-01`).
        // 2. Never pass COLUMNS/LINES so TIOCGWINSZ controls child width (`RT-10`).
        // 3. Scrub askpass vars for unprivileged/AUR processes (`RT-18`).
        cmd = cmd
            .env_remove("RIG_SUDO_PASS")
            .env_remove("COLUMNS")
            .env_remove("LINES");
        if spec.scrub_askpass_env {
            cmd = cmd.env_remove("SUDO_ASKPASS").env_remove("SSH_ASKPASS");
        }

        if spec.force_c_locale {
            cmd = cmd.env("LC_ALL", "C").env("LANG", "C");
        }
        if spec.no_color {
            cmd = cmd
                .env("NO_COLOR", "1")
                .env("TERM", "xterm")
                .env_remove("COLORTERM");
        } else {
            cmd = cmd
                .env("TERM", "xterm-256color")
                .env("COLORTERM", "truecolor");
        }
        for (k, v) in &spec.env {
            if matches!(k.as_str(), "RIG_SUDO_PASS" | "COLUMNS" | "LINES")
                || (spec.scrub_askpass_env && matches!(k.as_str(), "SUDO_ASKPASS" | "SSH_ASKPASS"))
            {
                continue;
            }
            cmd = cmd.env(k, v);
        }

        let mut child = cmd.spawn(pts)?;
        let pgid = i32::try_from(child.id()).unwrap_or(0);

        set_nonblocking(pty.as_fd())?;
        let (wake_read, wake_write) = pipe()?;
        set_nonblocking(&wake_read)?;
        set_nonblocking(&wake_write)?;

        let pty = Arc::new(pty);
        let initial_emu = AvtEmulator::new(cols, rows, spec.scrollback_rows);
        let initial_snap = Arc::new(initial_emu.snapshot(0));
        let (snap_tx, _) = watch::channel(initial_snap);
        let shared = Arc::new(FairMutex::new(SharedState {
            emu: initial_emu,
            scroll_offset: 0,
        }));

        let interrupted = Arc::new(AtomicBool::new(false));
        let child_exited = Arc::new(AtomicBool::new(false));

        let transcript = match &spec.transcript_path {
            Some(path) => {
                let file = OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .mode(0o600)
                    .custom_flags(OFlags::NOFOLLOW.bits() as i32)
                    .open(path)?;
                Some(BufWriter::new(file))
            }
            None => None,
        };

        let waiter_exited = Arc::clone(&child_exited);
        let waiter_handle = thread::Builder::new()
            .name("rig-pty-waiter".to_owned())
            .spawn(move || -> io::Result<ExitStatus> {
                let status = child.wait();
                waiter_exited.store(true, Ordering::Release);
                let _ = rustix::io::write(&wake_write, &[1u8]);
                status
            })?;

        let reader_pty = Arc::clone(&pty);
        let reader_shared = Arc::clone(&shared);
        let reader_snap_tx = snap_tx.clone();
        let reader_exited = Arc::clone(&child_exited);
        let silence_timeout = spec.post_exit_silence_timeout;

        let reader_handle = thread::Builder::new()
            .name("rig-pty-reader".to_owned())
            .spawn(move || -> io::Result<()> {
                run_reader_loop(
                    reader_pty,
                    wake_read,
                    reader_shared,
                    reader_snap_tx,
                    reader_exited,
                    transcript,
                    silence_timeout,
                )
            })?;

        Ok(Self {
            ctrl: PtyController {
                pty,
                pgid,
                shared,
                snap_tx,
                interrupted,
                child_exited,
            },
            waiter_handle: Some(waiter_handle),
            reader_handle: Some(reader_handle),
        })
    }

    #[must_use]
    pub fn controller(&self) -> PtyController {
        self.ctrl.clone()
    }

    #[must_use]
    pub fn subscribe_snapshots(&self) -> watch::Receiver<Arc<TermSnapshot>> {
        self.ctrl.subscribe_snapshots()
    }

    #[must_use]
    pub fn latest_snapshot(&self) -> Arc<TermSnapshot> {
        self.ctrl.latest_snapshot()
    }

    #[must_use]
    pub fn has_exited(&self) -> bool {
        self.ctrl.has_exited()
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), PtyExecError> {
        self.ctrl.resize(cols, rows)
    }

    pub fn write_input(&self, bytes: &[u8]) -> io::Result<()> {
        self.ctrl.write_input(bytes)
    }

    pub fn set_scroll_offset(&self, offset: usize) {
        self.ctrl.set_scroll_offset(offset);
    }

    pub fn interrupt(&self) -> io::Result<()> {
        self.signal_group(Signal::INT)
    }

    pub fn signal_group(&self, sig: Signal) -> io::Result<()> {
        self.ctrl.signal_group(sig)
    }

    pub fn cancel_with_escalation(&self) -> io::Result<()> {
        self.ctrl.cancel_with_escalation()
    }

    pub fn cancel_with_timeouts(
        &self,
        int_to_term: Duration,
        term_to_kill: Duration,
    ) -> io::Result<()> {
        self.ctrl.cancel_with_timeouts(int_to_term, term_to_kill)
    }

    /// Waits for child exit AND full `EIO`/EOF PTY drain so trailing diagnostics are never lost.
    pub fn wait(mut self) -> io::Result<PtyCompletion> {
        let exit_status = if let Some(handle) = self.waiter_handle.take() {
            handle
                .join()
                .map_err(|_| io::Error::other("pty waiter thread panicked"))??
        } else {
            return Err(io::Error::other("pty waiter handle missing"));
        };

        if let Some(handle) = self.reader_handle.take() {
            handle
                .join()
                .map_err(|_| io::Error::other("pty reader thread panicked"))??;
        }

        let (tail_lines, scrollback_len, final_snapshot) = {
            let guard = self.ctrl.shared.lock();
            (
                guard.emu.tail_lines(20),
                guard.emu.scrollback_len(),
                Arc::new(guard.emu.snapshot(guard.scroll_offset)),
            )
        };
        let _ = self.ctrl.snap_tx.send_replace(Arc::clone(&final_snapshot));

        Ok(PtyCompletion {
            exit_status,
            interrupted: self.ctrl.interrupted.load(Ordering::Acquire),
            tail_lines,
            scrollback_len,
            final_snapshot,
        })
    }
}

impl Drop for PtyHandle {
    fn drop(&mut self) {
        if let Some(handle) = self.waiter_handle.take() {
            if !self.has_exited() {
                let _ = self.signal_group(Signal::TERM);
                if !self.ctrl.wait_for_exit(DROP_TERM_GRACE) {
                    let _ = self.signal_group(Signal::KILL);
                }
            }
            let _ = handle.join();
        }
        if let Some(handle) = self.reader_handle.take() {
            let _ = handle.join();
        }
    }
}

fn publish_snapshot(shared: &FairMutex<SharedState>, snap_tx: &watch::Sender<Arc<TermSnapshot>>) {
    let snap = {
        let guard = shared.lock();
        Arc::new(guard.emu.snapshot(guard.scroll_offset))
    };
    let _ = snap_tx.send_replace(snap);
}

fn run_reader_loop(
    pty: Arc<Pty>,
    wake_read: OwnedFd,
    shared: Arc<FairMutex<SharedState>>,
    snap_tx: watch::Sender<Arc<TermSnapshot>>,
    child_exited: Arc<AtomicBool>,
    mut transcript: Option<BufWriter<File>>,
    silence_timeout: Duration,
) -> io::Result<()> {
    const PUBLISH_INTERVAL: Duration = Duration::from_millis(16);

    let mut read_buf = vec![0_u8; READ_BUFFER_SIZE];
    let mut last_bytes_at = Instant::now();
    let mut exited_at: Option<Instant> = None;
    let mut last_publish_at = Instant::now();
    let mut snap_dirty = false;
    let mut wake_buf = [0_u8; 64];
    let mut transcript_err: Option<io::Error> = None;

    loop {
        let mut pty_ref: &Pty = &pty;
        match pty_ref.read(&mut read_buf) {
            Ok(0) => break,
            Ok(n) => {
                last_bytes_at = Instant::now();
                if let Some(writer) = transcript.as_mut()
                    && let Err(err) = writer.write_all(&read_buf[..n])
                {
                    transcript_err.get_or_insert(err);
                    transcript = None;
                }
                for chunk in read_buf[..n].chunks(MAX_LOCKED_READ) {
                    {
                        let mut guard = shared.lock();
                        guard.emu.feed_bytes(chunk);
                    }
                    snap_dirty = true;
                    if last_publish_at.elapsed() >= PUBLISH_INTERVAL {
                        publish_snapshot(&shared, &snap_tx);
                        last_publish_at = Instant::now();
                        snap_dirty = false;
                    }
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) if err.raw_os_error() == Some(rustix::io::Errno::IO.raw_os_error()) => {
                // Linux PTY master returns EIO once all slave fds close.
                break;
            }
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                if snap_dirty {
                    publish_snapshot(&shared, &snap_tx);
                    last_publish_at = Instant::now();
                    snap_dirty = false;
                }
                let exited = child_exited.load(Ordering::Acquire);
                if exited {
                    let since_exit = *exited_at.get_or_insert_with(Instant::now);
                    let silence_origin = since_exit.max(last_bytes_at);
                    let remaining = silence_timeout.saturating_sub(silence_origin.elapsed());
                    if remaining.is_zero() {
                        break;
                    }
                    let ts = Timespec {
                        tv_sec: i64::try_from(remaining.as_secs()).unwrap_or(i64::MAX),
                        tv_nsec: remaining.subsec_nanos().into(),
                    };
                    let mut pfds = [PollFd::new(&pty, PollFlags::IN | PollFlags::HUP)];
                    match poll(&mut pfds, Some(&ts)) {
                        Ok(0) => break,
                        Ok(_) => continue,
                        Err(rustix::io::Errno::INTR) => continue,
                        Err(e) => return Err(io::Error::from(e)),
                    }
                } else {
                    let mut pfds = [
                        PollFd::new(&pty, PollFlags::IN | PollFlags::HUP),
                        PollFd::new(&wake_read, PollFlags::IN),
                    ];
                    match poll(&mut pfds, None) {
                        Ok(_) => {
                            if !pfds[1].revents().is_empty() {
                                let _ = rustix::io::read(&wake_read, &mut wake_buf);
                            }
                        }
                        Err(rustix::io::Errno::INTR) => continue,
                        Err(e) => return Err(io::Error::from(e)),
                    }
                }
            }
            Err(err) => return Err(err),
        }
    }

    if snap_dirty {
        publish_snapshot(&shared, &snap_tx);
    }
    if let Some(writer) = transcript.as_mut()
        && let Err(err) = writer.flush()
    {
        transcript_err.get_or_insert(err);
    }
    if let Some(err) = transcript_err {
        return Err(err);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    #[test]
    fn rt02_512kib_single_line_payload_plus_trailing_marker_intact() {
        let mut spec = PtyCommandSpec::new("sh");
        spec.args = vec![
            "-c".into(),
            "python3 -c 'import sys; sys.stdout.write(\"A\"*(512*1024) + \"\\nFINAL_ERR_MARKER\\n\")'".into(),
        ];
        let handle = PtyHandle::spawn(spec).unwrap();
        let done = handle.wait().unwrap();
        assert!(done.exit_status.success());
        assert!(
            done.tail_lines.iter().any(|l| l == "FINAL_ERR_MARKER"),
            "missing FINAL_ERR_MARKER in {:?}",
            done.tail_lines
        );
    }

    #[test]
    fn rt04_eio_drain_captures_400ms_delayed_flush_without_200ms_cutoff() {
        let mut spec = PtyCommandSpec::new("sh");
        spec.args = vec![
            "-c".into(),
            // Parent exits immediately after spawning background subshell holding stdout open for 400ms.
            "(sleep 0.4; printf 'TAIL_OK\\n') & exit 0".into(),
        ];
        spec.post_exit_silence_timeout = Duration::from_secs(2);
        let handle = PtyHandle::spawn(spec).unwrap();
        let done = handle.wait().unwrap();
        assert!(done.exit_status.success());
        assert!(
            done.tail_lines.iter().any(|l| l == "TAIL_OK"),
            "missing delayed TAIL_OK in {:?}",
            done.tail_lines
        );
    }

    #[test]
    fn rt04_silent_detached_grandchild_terminates_cleanly_after_silence_timeout() {
        let mut spec = PtyCommandSpec::new("sh");
        spec.args = vec!["-c".into(), "(sleep 30) & exit 0".into()];
        spec.post_exit_silence_timeout = Duration::from_millis(250);
        let t0 = Instant::now();
        let handle = PtyHandle::spawn(spec).unwrap();
        let done = handle.wait().unwrap();
        assert!(done.exit_status.success());
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "silent detached grandchild hung for {:?}",
            t0.elapsed()
        );
    }

    #[test]
    fn rt06_dynamic_pty_size_and_live_sigwinch_resize() {
        let mut spec = PtyCommandSpec::new("sh").size(80, 24);
        spec.args = vec!["-c".into(), "stty size; read _line; stty size".into()];
        let handle = PtyHandle::spawn(spec).unwrap();
        thread::sleep(Duration::from_millis(120));
        handle.resize(132, 40).unwrap();
        handle.write_input(b"\n").unwrap();
        let done = handle.wait().unwrap();
        assert!(done.exit_status.success());
        let joined = done.tail_lines.join("\n");
        assert!(
            joined.contains("24 80"),
            "expected initial 24 80 in {joined:?}"
        );
        assert!(
            joined.contains("40 132"),
            "expected resized 40 132 in {joined:?}"
        );
    }

    #[test]
    fn rt12_stalled_ui_consumer_never_blocks_10mib_burst_child() {
        let mut spec = PtyCommandSpec::new("sh").size(100, 30);
        spec.args = vec![
            "-c".into(),
            "python3 -c 'import sys; sys.stdout.write((\"X\"*1023 + \"\\n\") * 10240)'".into(),
        ];
        let handle = PtyHandle::spawn(spec).unwrap();
        let mut rx = handle.subscribe_snapshots();
        // Deliberately do NOT poll `rx` for 1.5s while child floods >10 MiB.
        thread::sleep(Duration::from_millis(1500));
        let done = handle.wait().unwrap();
        assert!(done.exit_status.success());
        assert!(rx.borrow_and_update().dirty_gen > 0);
    }

    #[test]
    fn rt04_delayed_post_exit_output_after_long_silence_uses_exited_at() {
        let mut spec = PtyCommandSpec::new("sh");
        spec.args = vec![
            "-c".into(),
            // Child emits nothing for 600ms (> 450ms timeout), then spawns a grandchild that prints 250ms after exit.
            "sleep 0.6; (sleep 0.25; printf 'LATE_OK\\n') & exit 0".into(),
        ];
        spec.post_exit_silence_timeout = Duration::from_millis(450);
        let handle = PtyHandle::spawn(spec).unwrap();
        let done = handle.wait().unwrap();
        assert!(done.exit_status.success());
        assert!(
            done.tail_lines.iter().any(|l| l == "LATE_OK"),
            "missing post-exit LATE_OK in {:?}",
            done.tail_lines
        );
    }

    #[test]
    fn transcript_created_with_0600_and_refuses_symlink() {
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::TempDir::new().unwrap();
        let transcript = dir.path().join("tx.log");
        let mut spec = PtyCommandSpec::new("sh").args(["-c", "printf 'HELLO_TX\\n'"]);
        spec.transcript_path = Some(transcript.clone());
        let done = PtyHandle::spawn(spec).unwrap().wait().unwrap();
        assert!(done.exit_status.success());
        let mode = std::fs::metadata(&transcript).unwrap().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let raw = std::fs::read_to_string(&transcript).unwrap();
        assert!(raw.contains("HELLO_TX"));

        let link = dir.path().join("link.log");
        std::os::unix::fs::symlink(&transcript, &link).unwrap();
        let mut spec_link = PtyCommandSpec::new("sh").args(["-c", "true"]);
        spec_link.transcript_path = Some(link);
        let err = match PtyHandle::spawn(spec_link) {
            Ok(_) => panic!("symlink transcript must fail"),
            Err(err) => err,
        };
        assert!(
            matches!(err, PtyExecError::Io(ref io_err) if io_err.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error())),
            "expected ELOOP, got {err:?}"
        );
    }

    #[test]
    fn cancel_with_timeouts_escalates_and_drop_kills_term_ignoring_child() {
        let spec = PtyCommandSpec::new("sh").args(["-c", "trap '' INT TERM; echo ARMED; sleep 30"]);
        let handle = PtyHandle::spawn(spec).unwrap();
        thread::sleep(Duration::from_millis(80));
        let t0 = Instant::now();
        handle
            .cancel_with_timeouts(Duration::from_millis(80), Duration::from_millis(80))
            .unwrap();
        let done = handle.wait().unwrap();
        assert!(done.interrupted);
        assert!(!done.exit_status.success());
        assert!(t0.elapsed() < Duration::from_secs(2));

        // Drop on a child ignoring SIGTERM must escalate to SIGKILL after DROP_TERM_GRACE.
        let spec_drop =
            PtyCommandSpec::new("sh").args(["-c", "trap '' TERM; echo ARMED; sleep 30"]);
        let handle_drop = PtyHandle::spawn(spec_drop).unwrap();
        thread::sleep(Duration::from_millis(80));
        let t1 = Instant::now();
        drop(handle_drop);
        assert!(
            t1.elapsed() < Duration::from_secs(2),
            "Drop hung for {:?}",
            t1.elapsed()
        );
    }

    #[test]
    fn rt13_coalesced_snapshots_preserve_final_frame() {
        let spec = PtyCommandSpec::new("sh").args([
            "-c",
            "i=0; while [ \"$i\" -lt 200 ]; do printf '\\rframe=%03d' \"$i\"; i=$((i+1)); done; printf '\\rFINAL_FRAME\\n'",
        ]);
        let handle = PtyHandle::spawn(spec).unwrap();
        let done = handle.wait().unwrap();
        assert!(done.exit_status.success());
        let lines = done.final_snapshot.plain_lines();
        assert!(
            lines.iter().any(|l| l.contains("FINAL_FRAME")),
            "missing FINAL_FRAME in {lines:?}"
        );
    }
}
