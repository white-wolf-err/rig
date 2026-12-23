use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use parking_lot::{FairMutex, Mutex};
use pty_process::Size;
use pty_process::blocking::{Command as PtyCommandBuilder, Pty};
use rig_core::TermSnapshot;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use rustix::pipe::pipe;
use rustix::process::{Pid, Signal, WaitId, WaitIdOptions, kill_process_group, waitid};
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
const WRITE_INPUT_TIMEOUT: Duration = Duration::from_millis(500);
const ASKPASS_SCRUBBED_ENV: &[&str] = &[
    "SUDO_ASKPASS",
    "SSH_ASKPASS",
    "ASKPASS",
    "GIT_ASKPASS",
    "SSH_ASKPASS_REQUIRE",
    "SUDO_PROMPT",
];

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
    /// When true, scrubs `SUDO_ASKPASS`, `SSH_ASKPASS`, `ASKPASS`, `GIT_ASKPASS`,
    /// `SSH_ASKPASS_REQUIRE`, and `SUDO_PROMPT` in addition to `RIG_SUDO_PASS` (`F-01` / `RT-18`).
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
    /// Non-fatal transcript write/flush error, if one occurred during the transaction.
    pub transcript_error: Option<String>,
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
    /// Coordinates `child.wait()` reaping with `signal_group()` so a recycled PGID is never signaled.
    reaped: Arc<Mutex<bool>>,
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
        let snap = {
            let mut guard = self.shared.lock();
            self.pty.resize(Size::new(rows, cols))?;
            guard.emu.resize(cols, rows);
            Arc::new(guard.emu.snapshot(guard.scroll_offset))
        };
        publish_if_newer(&self.snap_tx, snap);
        Ok(())
    }

    /// Forwards keyboard bytes to the running child in the PTY (`RT-05` interactive parity),
    /// retrying `WouldBlock`/`Interrupted` with bounded `poll(POLLOUT)` so >4 KiB pastes are not truncated.
    pub fn write_input(&self, bytes: &[u8]) -> io::Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let mut pty_ref: &Pty = &self.pty;
        let mut written = 0;
        let deadline = Instant::now() + WRITE_INPUT_TIMEOUT;
        while written < bytes.len() {
            match pty_ref.write(&bytes[written..]) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "failed to write input bytes to PTY",
                    ));
                }
                Ok(n) => {
                    written += n;
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    if self.has_exited() {
                        return Err(io::Error::new(
                            io::ErrorKind::BrokenPipe,
                            "PTY child exited before all input could be written",
                        ));
                    }
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "timed out waiting for PTY input buffer space",
                        ));
                    }
                    let slice = remaining.min(Duration::from_millis(50));
                    let ts = Timespec {
                        tv_sec: i64::try_from(slice.as_secs()).unwrap_or(i64::MAX),
                        tv_nsec: slice.subsec_nanos().into(),
                    };
                    let mut pfds = [PollFd::new(&self.pty, PollFlags::OUT)];
                    match poll(&mut pfds, Some(&ts)) {
                        Ok(_) | Err(rustix::io::Errno::INTR) => continue,
                        Err(e) => return Err(io::Error::from(e)),
                    }
                }
                Err(err) => return Err(err),
            }
        }
        pty_ref.flush()
    }

    pub fn set_scroll_offset(&self, offset: usize) {
        let snap = {
            let mut guard = self.shared.lock();
            let max_offset = guard.emu.scrollback_len();
            guard.scroll_offset = offset.min(max_offset);
            Arc::new(guard.emu.snapshot(guard.scroll_offset))
        };
        publish_if_newer(&self.snap_tx, snap);
    }

    pub fn interrupt(&self) -> io::Result<()> {
        self.signal_group(Signal::INT)
    }

    pub fn signal_group(&self, sig: Signal) -> io::Result<()> {
        let reaped = self.reaped.lock();
        if *reaped || self.has_exited() {
            return Ok(());
        }
        if let Some(pid) = Pid::from_raw(self.pgid) {
            match kill_process_group(pid, sig) {
                Ok(()) => {
                    if matches!(sig, Signal::INT | Signal::TERM | Signal::KILL) {
                        self.interrupted.store(true, Ordering::Release);
                    }
                }
                Err(rustix::io::Errno::SRCH) => {
                    return Ok(());
                }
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
    reader_handle: Option<JoinHandle<io::Result<Option<String>>>>,
}

fn set_nonblocking(fd: impl AsFd) -> rustix::io::Result<()> {
    let flags = fcntl_getfl(&fd)?;
    fcntl_setfl(&fd, flags | OFlags::NONBLOCK)
}

fn open_transcript_file(path: &Path) -> io::Result<BufWriter<File>> {
    // Open with O_NOFOLLOW | O_NONBLOCK and verify regular file before truncating so
    // symlinks, FIFOs (with or without a reader), and device nodes never block or get truncated.
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .mode(0o600)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "transcript path must be a regular file",
        ));
    }
    file.set_len(0)?;
    Ok(BufWriter::new(file))
}

fn apply_command_env(mut cmd: PtyCommandBuilder, spec: &PtyCommandSpec) -> PtyCommandBuilder {
    // Security & PTY sizing invariants (DESIGN.md §§1.5-1.6):
    // 1. Permanently strip RIG_SUDO_PASS from every child environment (`F-01`).
    // 2. Never pass COLUMNS/LINES so TIOCGWINSZ controls child width (`RT-10`).
    // 3. Scrub askpass/prompt vars for unprivileged/AUR processes (`RT-18`).
    cmd = cmd
        .env_remove("RIG_SUDO_PASS")
        .env_remove("COLUMNS")
        .env_remove("LINES");
    if spec.scrub_askpass_env {
        for key in ASKPASS_SCRUBBED_ENV {
            cmd = cmd.env_remove(key);
        }
    }
    for (k, v) in &spec.env {
        if matches!(k.as_str(), "RIG_SUDO_PASS" | "COLUMNS" | "LINES")
            || (spec.scrub_askpass_env && ASKPASS_SCRUBBED_ENV.contains(&k.as_str()))
        {
            continue;
        }
        cmd = cmd.env(k, v);
    }

    // Apply forced locale and terminal/color vars AFTER spec.env so callers cannot
    // accidentally clobber LC_ALL=C / LANG=C or leak NO_COLOR when color is enabled.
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
            .env_remove("NO_COLOR")
            .env("TERM", "xterm-256color")
            .env("COLORTERM", "truecolor");
    }
    cmd
}

impl PtyHandle {
    /// Spawns a child command attached to a freshly sized PTY and starts the dedicated
    /// non-blocking reader OS thread (`never blocks on UI`) + child waiter thread.
    pub fn spawn(spec: PtyCommandSpec) -> Result<Self, PtyExecError> {
        Self::spawn_with_raw_tap(spec, None)
    }

    /// Spawns a child inside the unified PTY + VT engine while optionally teeing raw bytes
    /// over a non-blocking unbounded channel (used by interactive CLI TTY stdout passthrough
    /// so native progress bars, colors, blank lines, and password prompts render verbatim
    /// without blocking the reader thread).
    pub fn spawn_with_raw_tap(
        spec: PtyCommandSpec,
        raw_tx: Option<tokio::sync::mpsc::UnboundedSender<Vec<u8>>>,
    ) -> Result<Self, PtyExecError> {
        let cols = spec.cols.max(1);
        let rows = spec.rows.max(1);

        // Validate/open transcript and allocate wake pipe + non-blocking PTY master BEFORE spawning
        // so failures never leave an orphaned child process behind.
        let transcript = match &spec.transcript_path {
            Some(path) => Some(open_transcript_file(path)?),
            None => None,
        };
        let (pty, pts) = pty_process::blocking::open()?;
        pty.resize(Size::new(rows, cols))?;
        set_nonblocking(pty.as_fd())?;
        let (wake_read, wake_write) = pipe()?;
        set_nonblocking(&wake_read)?;
        set_nonblocking(&wake_write)?;

        let mut cmd = PtyCommandBuilder::new(&spec.program);
        cmd = cmd.args(&spec.args);
        if let Some(cwd) = &spec.cwd {
            cmd = cmd.current_dir(cwd);
        }
        cmd = apply_command_env(cmd, &spec);

        let mut child = cmd.spawn(pts)?;
        let pgid = i32::try_from(child.id()).unwrap_or(0);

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
        let reaped = Arc::new(Mutex::new(false));

        let (child_tx, child_rx) = std::sync::mpsc::sync_channel::<std::process::Child>(1);
        let waiter_exited = Arc::clone(&child_exited);
        let waiter_reaped = Arc::clone(&reaped);
        let waiter_handle = match thread::Builder::new()
            .name("rig-pty-waiter".to_owned())
            .spawn(move || -> io::Result<ExitStatus> {
                let Ok(mut child) = child_rx.recv() else {
                    return Err(io::Error::other("pty child handoff cancelled"));
                };
                // Wait for child to become a zombie WITHOUT reaping so its PGID cannot be
                // recycled while `signal_group()` checks `reaped`.
                if let Some(pid) = Pid::from_raw(pgid) {
                    loop {
                        match waitid(
                            WaitId::Pid(pid),
                            WaitIdOptions::EXITED | WaitIdOptions::NOWAIT,
                        ) {
                            Ok(_) => break,
                            Err(rustix::io::Errno::INTR) => continue,
                            Err(_) => break,
                        }
                    }
                }
                let status = {
                    let mut guard = waiter_reaped.lock();
                    *guard = true;
                    let status = child.wait();
                    waiter_exited.store(true, Ordering::Release);
                    status
                };
                let _ = rustix::io::write(&wake_write, &[1u8]);
                status
            }) {
            Ok(handle) => handle,
            Err(err) => {
                if let Some(pid) = Pid::from_raw(pgid) {
                    let _ = kill_process_group(pid, Signal::KILL);
                }
                let _ = child.kill();
                let _ = child.wait();
                return Err(err.into());
            }
        };

        let reader_pty = Arc::clone(&pty);
        let reader_shared = Arc::clone(&shared);
        let reader_snap_tx = snap_tx.clone();
        let reader_exited = Arc::clone(&child_exited);
        let silence_timeout = spec.post_exit_silence_timeout;

        let reader_handle = match thread::Builder::new()
            .name("rig-pty-reader".to_owned())
            .spawn(move || -> io::Result<Option<String>> {
                run_reader_loop_inner(
                    reader_pty,
                    wake_read,
                    reader_shared,
                    reader_snap_tx,
                    reader_exited,
                    transcript,
                    silence_timeout,
                    raw_tx,
                )
            }) {
            Ok(handle) => handle,
            Err(err) => {
                drop(child_tx);
                if let Some(pid) = Pid::from_raw(pgid) {
                    let _ = kill_process_group(pid, Signal::KILL);
                }
                let _ = child.kill();
                let _ = child.wait();
                let _ = waiter_handle.join();
                return Err(err.into());
            }
        };

        if let Err(send_err) = child_tx.send(child) {
            let mut child = send_err.0;
            if let Some(pid) = Pid::from_raw(pgid) {
                let _ = kill_process_group(pid, Signal::KILL);
            }
            let _ = child.kill();
            let _ = child.wait();
            child_exited.store(true, Ordering::Release);
            let _ = waiter_handle.join();
            let _ = reader_handle.join();
            return Err(io::Error::other("pty waiter thread exited before child handoff").into());
        }

        Ok(Self {
            ctrl: PtyController {
                pty,
                pgid,
                shared,
                snap_tx,
                interrupted,
                child_exited,
                reaped,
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

        let transcript_error = if let Some(handle) = self.reader_handle.take() {
            handle
                .join()
                .map_err(|_| io::Error::other("pty reader thread panicked"))??
        } else {
            None
        };

        let (tail_lines, scrollback_len, final_snapshot) = {
            let guard = self.ctrl.shared.lock();
            (
                guard.emu.tail_lines(20),
                guard.emu.scrollback_len(),
                Arc::new(guard.emu.snapshot(guard.scroll_offset)),
            )
        };
        publish_if_newer(&self.ctrl.snap_tx, Arc::clone(&final_snapshot));

        Ok(PtyCompletion {
            exit_status,
            interrupted: self.ctrl.interrupted.load(Ordering::Acquire),
            tail_lines,
            scrollback_len,
            final_snapshot,
            transcript_error,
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

fn publish_if_newer(snap_tx: &watch::Sender<Arc<TermSnapshot>>, snap: Arc<TermSnapshot>) {
    snap_tx.send_if_modified(|current| {
        if snap.dirty_gen >= current.dirty_gen {
            *current = snap;
            true
        } else {
            false
        }
    });
}

fn publish_snapshot(shared: &FairMutex<SharedState>, snap_tx: &watch::Sender<Arc<TermSnapshot>>) {
    let snap = {
        let guard = shared.lock();
        Arc::new(guard.emu.snapshot(guard.scroll_offset))
    };
    publish_if_newer(snap_tx, snap);
}

#[cfg(test)]
fn run_reader_loop_with_writer<W: Write>(
    pty: Arc<Pty>,
    wake_read: OwnedFd,
    shared: Arc<FairMutex<SharedState>>,
    snap_tx: watch::Sender<Arc<TermSnapshot>>,
    child_exited: Arc<AtomicBool>,
    transcript: Option<W>,
    silence_timeout: Duration,
) -> io::Result<Option<String>> {
    run_reader_loop_inner(
        pty,
        wake_read,
        shared,
        snap_tx,
        child_exited,
        transcript,
        silence_timeout,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_reader_loop_inner<W: Write>(
    pty: Arc<Pty>,
    wake_read: OwnedFd,
    shared: Arc<FairMutex<SharedState>>,
    snap_tx: watch::Sender<Arc<TermSnapshot>>,
    child_exited: Arc<AtomicBool>,
    mut transcript: Option<W>,
    silence_timeout: Duration,
    raw_tx: Option<tokio::sync::mpsc::UnboundedSender<Vec<u8>>>,
) -> io::Result<Option<String>> {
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
                if let Some(tx) = raw_tx.as_ref() {
                    let _ = tx.send(read_buf[..n].to_vec());
                }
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
    Ok(transcript_err.map(|err| err.to_string()))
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
            // Ignore HUP *before* fork so POSIX shells like dash inherit SIG_IGN atomically without racing.
            "trap '' HUP; (sleep 0.4; printf 'TAIL_OK\\n') & exit 0".into(),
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
            // Ignore HUP so POSIX shells like dash don't kill the subshell when the session leader exits.
            "sleep 0.6; trap '' HUP; (sleep 0.25; printf 'LATE_OK\\n') & exit 0".into(),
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
        assert!(done.transcript_error.is_none());
    }

    #[test]
    fn non_regular_fifo_transcript_path_rejected_without_blocking() {
        let dir = tempfile::TempDir::new().unwrap();
        let fifo = dir.path().join("tx.fifo");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(status.success());

        // Without a reader, O_WRONLY | O_NONBLOCK fails immediately with ENXIO.
        let t0 = Instant::now();
        let mut spec = PtyCommandSpec::new("sh").args(["-c", "true"]);
        spec.transcript_path = Some(fifo.clone());
        let err = match PtyHandle::spawn(spec) {
            Ok(_) => panic!("FIFO transcript without reader must fail"),
            Err(err) => err,
        };
        assert!(t0.elapsed() < Duration::from_secs(1));
        assert!(
            matches!(err, PtyExecError::Io(ref io_err) if io_err.raw_os_error() == Some(rustix::io::Errno::NXIO.raw_os_error())),
            "expected ENXIO, got {err:?}"
        );

        // Even with an open reader, open succeeds non-blocking and metadata().is_file() rejects it.
        let reader_fd = OpenOptions::new()
            .read(true)
            .custom_flags(OFlags::NONBLOCK.bits() as i32)
            .open(&fifo)
            .unwrap();
        let t1 = Instant::now();
        let err_with_reader = open_transcript_file(&fifo).unwrap_err();
        drop(reader_fd);
        assert!(t1.elapsed() < Duration::from_secs(1));
        assert_eq!(err_with_reader.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn write_input_roundtrips_over_8kib_payload() {
        let payload = b"0123456789abcdef".repeat(768); // 12 KiB (> 4 KiB PTY input buffer)
        assert_eq!(payload.len(), 12_288);
        let spec = PtyCommandSpec::new("sh").args([
            "-c",
            "stty raw -echo; printf 'READY\\r\\n'; python3 -c 'import sys; d = sys.stdin.buffer.read(12288); exp = b\"0123456789abcdef\" * 768; sys.stdout.buffer.write((b\"OK_12K\\r\\n\" if d == exp else f\"BAD:{len(d)}\\r\\n\".encode()))'",
        ]);
        let handle = PtyHandle::spawn(spec).unwrap();
        let mut rx = handle.subscribe_snapshots();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if rx
                .borrow_and_update()
                .plain_lines()
                .iter()
                .any(|l| l.contains("READY"))
            {
                break;
            }
            assert!(Instant::now() < deadline, "child never printed READY");
            thread::sleep(Duration::from_millis(10));
        }

        handle.write_input(&payload).unwrap();
        let done = handle.wait().unwrap();
        assert!(done.exit_status.success());
        assert!(
            done.tail_lines.iter().any(|l| l == "OK_12K"),
            "12 KiB input roundtrip failed: {:?}",
            done.tail_lines
        );
    }

    #[test]
    fn transcript_write_error_preserves_completion_data() {
        struct FailingWriter;
        impl Write for FailingWriter {
            fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
                Err(io::Error::from_raw_os_error(
                    rustix::io::Errno::NOSPC.raw_os_error(),
                ))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let (pty, pts) = pty_process::blocking::open().unwrap();
        set_nonblocking(pty.as_fd()).unwrap();
        let (wake_read, wake_write) = pipe().unwrap();
        set_nonblocking(&wake_read).unwrap();
        set_nonblocking(&wake_write).unwrap();
        let mut child = PtyCommandBuilder::new("sh")
            .args(["-c", "printf 'PRESERVED_LINE\\n'"])
            .spawn(pts)
            .unwrap();
        let emu = AvtEmulator::new(80, 24, 100);
        let (snap_tx, _) = watch::channel(Arc::new(emu.snapshot(0)));
        let shared = Arc::new(FairMutex::new(SharedState {
            emu,
            scroll_offset: 0,
        }));
        let exited = Arc::new(AtomicBool::new(false));
        let status = child.wait().unwrap();
        assert!(status.success());
        exited.store(true, Ordering::Release);
        let _ = rustix::io::write(&wake_write, &[1u8]);

        let tx_err = run_reader_loop_with_writer(
            Arc::new(pty),
            wake_read,
            Arc::clone(&shared),
            snap_tx,
            exited,
            Some(FailingWriter),
            Duration::from_millis(200),
        )
        .expect("transcript error must not abort reader loop");
        assert!(tx_err.is_some(), "expected surfaced transcript_error");
        let tail = shared.lock().emu.tail_lines(5);
        assert!(
            tail.iter().any(|l| l == "PRESERVED_LINE"),
            "missing PRESERVED_LINE in {tail:?}"
        );
    }

    #[test]
    fn env_scrubs_askpass_variants_no_color_and_protects_forced_locale() {
        let mut spec = PtyCommandSpec::new("sh").args([
            "-c",
            "env | grep -E '^(ASKPASS|GIT_ASKPASS|SSH_ASKPASS_REQUIRE|SUDO_PROMPT|NO_COLOR|LC_ALL|LANG|TERM|COLORTERM)=' | sort",
        ]);
        spec.scrub_askpass_env = true;
        spec.force_c_locale = true;
        spec.no_color = false;
        spec.env.extend([
            ("ASKPASS".into(), "/tmp/a".into()),
            ("GIT_ASKPASS".into(), "/tmp/b".into()),
            ("SSH_ASKPASS_REQUIRE".into(), "force".into()),
            ("SUDO_PROMPT".into(), "pw:".into()),
            ("NO_COLOR".into(), "1".into()),
            ("LC_ALL".into(), "fr_FR.UTF-8".into()),
            ("LANG".into(), "fr_FR.UTF-8".into()),
            ("TERM".into(), "dumb".into()),
            ("COLORTERM".into(), "0".into()),
        ]);
        let done = PtyHandle::spawn(spec).unwrap().wait().unwrap();
        assert!(done.exit_status.success());
        let env_text = done.final_snapshot.plain_lines().join("\n");
        for banned in [
            "ASKPASS=",
            "GIT_ASKPASS=",
            "SSH_ASKPASS_REQUIRE=",
            "SUDO_PROMPT=",
            "NO_COLOR=",
        ] {
            assert!(
                !env_text.lines().any(|l| l.starts_with(banned)),
                "unexpected {banned} in child env: {env_text}"
            );
        }
        assert!(
            env_text.lines().any(|l| l == "LC_ALL=C"),
            "missing LC_ALL=C in {env_text:?}"
        );
        assert!(
            env_text.lines().any(|l| l == "LANG=C"),
            "missing LANG=C in {env_text:?}"
        );
        assert!(
            env_text.lines().any(|l| l == "TERM=xterm-256color"),
            "missing TERM in {env_text:?}"
        );
        assert!(
            env_text.lines().any(|l| l == "COLORTERM=truecolor"),
            "missing COLORTERM in {env_text:?}"
        );
    }

    #[test]
    fn resize_and_publish_preserve_dirty_gen_monotonicity_and_clamp_scroll_offset() {
        let mut emu = AvtEmulator::new(40, 5, 100);
        for i in 0..20 {
            emu.feed_bytes(format!("line-{i:02}\r\n").as_bytes());
        }
        let newer = Arc::new(emu.snapshot(0));
        emu.feed_bytes(b"extra\r\n");
        let newest = Arc::new(emu.snapshot(0));
        assert!(newest.dirty_gen > newer.dirty_gen);

        let (tx, rx) = watch::channel(Arc::clone(&newest));
        publish_if_newer(&tx, newer);
        assert_eq!(rx.borrow().dirty_gen, newest.dirty_gen);

        let same_gen_scrolled = Arc::new(emu.snapshot(3));
        assert_eq!(same_gen_scrolled.dirty_gen, newest.dirty_gen);
        publish_if_newer(&tx, same_gen_scrolled);
        assert_eq!(rx.borrow().scroll_offset, 3);

        // set_scroll_offset(usize::MAX) must clamp stored scroll_offset to current scrollback_len.
        let spec = PtyCommandSpec::new("sh").size(40, 5).args([
            "-c",
            "i=0; while [ \"$i\" -lt 20 ]; do printf 'row-%02d\\n' \"$i\"; i=$((i+1)); done; sleep 0.3",
        ]);
        let handle = PtyHandle::spawn(spec).unwrap();
        let ctrl = handle.controller();
        thread::sleep(Duration::from_millis(120));
        ctrl.set_scroll_offset(usize::MAX);
        let (stored_offset, sb_len) = {
            let guard = ctrl.shared.lock();
            (guard.scroll_offset, guard.emu.scrollback_len())
        };
        assert_eq!(stored_offset, sb_len);
        assert!(stored_offset < usize::MAX);

        // Concurrent resizes serialize cleanly without dirty_gen regression.
        let c1 = ctrl.clone();
        let c2 = ctrl.clone();
        let t1 = thread::spawn(move || {
            for i in 0..10 {
                let _ = c1.resize(60 + i, 10 + i);
            }
        });
        let t2 = thread::spawn(move || {
            for i in 0..10 {
                let _ = c2.resize(80 + i, 20 + i);
            }
        });
        t1.join().unwrap();
        t2.join().unwrap();
        let done = handle.wait().unwrap();
        assert!(done.exit_status.success());
        assert!(!done.interrupted);
    }

    #[test]
    fn signal_group_after_exit_does_not_mark_interrupted() {
        let spec = PtyCommandSpec::new("sh").args(["-c", "exit 0"]);
        let handle = PtyHandle::spawn(spec).unwrap();
        let ctrl = handle.controller();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !ctrl.has_exited() {
            assert!(Instant::now() < deadline, "child did not exit");
            thread::sleep(Duration::from_millis(5));
        }
        ctrl.signal_group(Signal::TERM).unwrap();
        let done = handle.wait().unwrap();
        assert!(done.exit_status.success());
        assert!(!done.interrupted);
    }
}
