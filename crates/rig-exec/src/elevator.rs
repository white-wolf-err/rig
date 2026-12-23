use std::env;
use std::ffi::OsStr;
use std::fs::{self, OpenOptions, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rig_core::config::{AskpassMode, EscalatorMode};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{Access, AtFlags, CWD, OFlags, accessat};
use rustix::net::sockopt::socket_peercred;
use rustix::process::{Uid, getuid};
use secrecy::{ExposeSecret, SecretString};
use tempfile::{Builder, TempDir};
use thiserror::Error;
use zeroize::Zeroizing;

use crate::pty_engine::PtyCommandSpec;

const CRED_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const ASKPASS_READ_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_ASKPASS_LEN: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EscalatorKind {
    DirectRoot,
    Sudo,
    Doas,
}

#[derive(Debug, Error)]
pub enum ElevatorError {
    #[error("neither sudo nor doas was found in PATH")]
    NoEscalatorFound,
    #[error("invalid elevated program name {0:?}: must be non-empty and must not contain '='")]
    InvalidProgram(String),
    #[error("askpass socket setup failed: {0}")]
    Io(#[from] io::Error),
}

/// Resolves an executable in `$PATH`, skipping empty segments and enforcing `EXEC_OK`.
#[must_use]
pub fn find_in_path(bin: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    find_in_path_value(bin, &path)
}

/// Resolves an executable in an explicit `PATH` value, skipping empty segments and enforcing `EXEC_OK`.
#[must_use]
pub fn find_in_path_value(bin: &str, path: &OsStr) -> Option<PathBuf> {
    for dir in env::split_paths(path) {
        // Never treat empty PATH segments (e.g. ":/usr/bin" or "/bin:") as cwd.
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = dir.join(bin);
        if let Ok(meta) = fs::metadata(&candidate)
            && meta.is_file()
            && accessat(CWD, &candidate, Access::EXEC_OK, AtFlags::EACCESS).is_ok()
        {
            return Some(candidate);
        }
    }
    None
}

#[must_use]
pub fn detect_escalator(mode: EscalatorMode) -> Option<EscalatorKind> {
    if getuid().is_root() {
        return Some(EscalatorKind::DirectRoot);
    }
    match mode {
        EscalatorMode::Sudo => find_in_path("sudo").map(|_| EscalatorKind::Sudo),
        EscalatorMode::Doas => find_in_path("doas").map(|_| EscalatorKind::Doas),
        EscalatorMode::Auto => {
            if find_in_path("sudo").is_some() {
                Some(EscalatorKind::Sudo)
            } else if find_in_path("doas").is_some() {
                Some(EscalatorKind::Doas)
            } else {
                None
            }
        }
    }
}

fn run_probe_with_timeout(program: &Path, args: &[&str], timeout: Duration) -> bool {
    let Ok(mut child) = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
                thread::sleep(Duration::from_millis(15));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

/// Non-interactive probe (`sudo -n true` / `doas -n true`) to check whether credentials are cached.
/// Resolves binaries via `PATH` and enforces a short timeout so hung probes never block startup/UI.
#[must_use]
pub fn has_cached_credentials(kind: EscalatorKind) -> bool {
    match kind {
        EscalatorKind::DirectRoot => true,
        EscalatorKind::Sudo => find_in_path("sudo")
            .is_some_and(|bin| run_probe_with_timeout(&bin, &["-n", "true"], CRED_PROBE_TIMEOUT)),
        EscalatorKind::Doas => find_in_path("doas")
            .is_some_and(|bin| run_probe_with_timeout(&bin, &["-n", "true"], CRED_PROBE_TIMEOUT)),
    }
}

/// Private `0700` askpass directory + `0600` Unix socket + `SO_PEERCRED` peer UID verification
/// for optional `sudo -A` mode (`DESIGN.md` §1.6, `RT-17`).
///
/// Never uses `RIG_SUDO_PASS` or any password environment variable.
pub struct AskpassSocketGuard {
    _dir: TempDir,
    script_path: PathBuf,
    sock_path: PathBuf,
    shutdown: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl AskpassSocketGuard {
    /// Creates a `0700` temp dir, binds `0600` socket, writes a `0700` helper script invoking
    /// `<rig_exe> --askpass-client <sock_path>`, and serves the `SecretString` strictly once to
    /// peers matching `getuid()`.
    pub fn start(rig_exe: &Path, secret: SecretString) -> Result<Self, ElevatorError> {
        Self::start_with_expected_uid(rig_exe, secret, getuid())
    }

    fn start_with_expected_uid(
        rig_exe: &Path,
        secret: SecretString,
        expected_uid: Uid,
    ) -> Result<Self, ElevatorError> {
        let dir = Builder::new()
            .prefix("rig-askpass-")
            .permissions(Permissions::from_mode(0o700))
            .tempdir()?;

        let sock_path = dir.path().join("askpass.sock");
        let listener = UnixListener::bind(&sock_path)?;
        fs::set_permissions(&sock_path, Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;

        let script_path = dir.path().join("askpass.sh");
        let script_body = format!(
            "#!/bin/sh\nexec {} --askpass-client {}\n",
            shell_quote(&rig_exe.to_string_lossy()),
            shell_quote(&sock_path.to_string_lossy()),
        );
        let mut script_file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o700)
            .custom_flags(OFlags::NOFOLLOW.bits() as i32)
            .open(&script_path)?;
        script_file.write_all(script_body.as_bytes())?;
        script_file.flush()?;
        drop(script_file);

        let shutdown = Arc::new(AtomicBool::new(false));
        let thread_shutdown = Arc::clone(&shutdown);

        let handle = thread::Builder::new()
            .name("rig-askpass-sock".to_owned())
            .spawn(move || {
                // Keep secret inside this thread only; zeroized on drop via SecretString.
                let secret = secret;
                let poll_timeout = Timespec {
                    tv_sec: 0,
                    tv_nsec: 100_000_000,
                };
                while !thread_shutdown.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            if thread_shutdown.load(Ordering::Acquire) {
                                break;
                            }
                            if let Ok(cred) = socket_peercred(&stream)
                                && cred.uid == expected_uid
                            {
                                let _ = stream.write_all(secret.expose_secret().as_bytes());
                                let _ = stream.write_all(b"\n");
                                let _ = stream.flush();
                                break;
                            }
                            // Wrong-UID or unreadable peercred: drop connection without ending server.
                        }
                        Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                            let mut pfds = [PollFd::new(&listener, PollFlags::IN)];
                            match poll(&mut pfds, Some(&poll_timeout)) {
                                Ok(_) | Err(rustix::io::Errno::INTR) => continue,
                                Err(_) => break,
                            }
                        }
                        Err(_) => break,
                    }
                }
            })?;

        Ok(Self {
            _dir: dir,
            script_path,
            sock_path,
            shutdown,
            handle: Some(handle),
        })
    }

    #[must_use]
    pub fn script_path(&self) -> &Path {
        &self.script_path
    }

    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.sock_path
    }
}

impl Drop for AskpassSocketGuard {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        // Connect once to unblock or wake clean shutdown if still waiting.
        let _ = UnixStream::connect(&self.sock_path);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        // `_dir` drops here and removes the `0700` directory + socket + script.
    }
}

/// Client side executed by `rig --askpass-client <sock_path>` under `SUDO_ASKPASS`.
pub fn run_askpass_client(sock_path: &Path) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    run_askpass_client_to(sock_path, getuid(), &mut stdout)
}

fn run_askpass_client_to(
    sock_path: &Path,
    expected_uid: Uid,
    out: &mut impl Write,
) -> io::Result<()> {
    run_askpass_client_to_with_timeout(sock_path, expected_uid, ASKPASS_READ_TIMEOUT, out)
}

fn run_askpass_client_to_with_timeout(
    sock_path: &Path,
    expected_uid: Uid,
    read_timeout: Duration,
    out: &mut impl Write,
) -> io::Result<()> {
    let meta = fs::symlink_metadata(sock_path)?;
    if meta.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing symlink askpass socket",
        ));
    }
    if !meta.file_type().is_socket() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "askpass path is not a Unix domain socket",
        ));
    }

    let mut stream = UnixStream::connect(sock_path)?;
    let cred = socket_peercred(&stream).map_err(io::Error::from)?;
    if cred.uid != expected_uid && !cred.uid.is_root() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "askpass socket server peer UID mismatch",
        ));
    }
    stream.set_read_timeout(Some(read_timeout))?;

    // Read directly into a zeroizing buffer with no BufReader copy, bounded to MAX_ASKPASS_LEN.
    let mut raw = Zeroizing::new(Vec::with_capacity(64));
    let mut byte = Zeroizing::new([0_u8; 1]);
    loop {
        match stream.read(byte.as_mut()) {
            Ok(0) => break,
            Ok(_) => {
                if raw.len() >= MAX_ASKPASS_LEN {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "askpass response exceeded maximum length",
                    ));
                }
                let b = byte[0];
                raw.push(b);
                if b == b'\n' {
                    break;
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }

    if raw.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "askpass server closed connection without sending a response",
        ));
    }

    if std::str::from_utf8(raw.as_slice()).is_err() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "askpass response was not valid UTF-8",
        ));
    }

    out.write_all(raw.as_slice())?;
    out.flush()
}

/// Fallible counterpart to [`build_elevated_pty_spec`] that rejects empty program names
/// or names containing `=` (which GNU `env` would interpret as an environment assignment).
pub fn try_build_elevated_pty_spec(
    escalator: EscalatorKind,
    askpass: Option<(&AskpassSocketGuard, AskpassMode)>,
    program: &str,
    args: &[String],
    debian_noninteractive: bool,
) -> Result<PtyCommandSpec, ElevatorError> {
    if program.is_empty() || program.contains('=') {
        return Err(ElevatorError::InvalidProgram(program.to_owned()));
    }

    let mut env_args = vec!["LC_ALL=C".to_owned(), "LANG=C".to_owned()];
    if debian_noninteractive {
        env_args.push("DEBIAN_FRONTEND=noninteractive".to_owned());
    }

    let spec = match escalator {
        EscalatorKind::DirectRoot => {
            let mut spec = PtyCommandSpec::new(program).args(args.iter().cloned());
            spec.env.push(("LC_ALL".to_owned(), "C".to_owned()));
            spec.env.push(("LANG".to_owned(), "C".to_owned()));
            if debian_noninteractive {
                spec.env
                    .push(("DEBIAN_FRONTEND".to_owned(), "noninteractive".to_owned()));
            }
            spec.scrub_askpass_env = true;
            spec
        }
        EscalatorKind::Sudo => {
            let mut full_args = Vec::new();
            let mut extra_env = Vec::new();
            let mut scrub = true;
            if let Some((guard, AskpassMode::Socket)) = askpass {
                full_args.push("-A".to_owned());
                extra_env.push((
                    "SUDO_ASKPASS".to_owned(),
                    guard.script_path().to_string_lossy().into_owned(),
                ));
                scrub = false;
            }
            // Do NOT insert `--` before env assignments: GNU env treats `--` as end of assignments.
            full_args.push("env".to_owned());
            full_args.extend(env_args);
            full_args.push(program.to_owned());
            full_args.extend(args.iter().cloned());

            let mut spec = PtyCommandSpec::new("sudo").args(full_args);
            spec.env = extra_env;
            spec.scrub_askpass_env = scrub;
            spec
        }
        EscalatorKind::Doas => {
            // doas(1) has NO -A, NO SUDO_ASKPASS, NO -S: always prompt via PTY cleanly.
            let mut full_args = vec!["env".to_owned()];
            full_args.extend(env_args);
            full_args.push(program.to_owned());
            full_args.extend(args.iter().cloned());

            let mut spec = PtyCommandSpec::new("doas").args(full_args);
            spec.scrub_askpass_env = true;
            spec
        }
    };
    Ok(spec)
}

/// Builds a `PtyCommandSpec` that wraps privilege escalation cleanly (`RT-17`, `RT-19`):
/// - Never sets `RIG_SUDO_PASS`.
/// - Passes `LC_ALL=C` / `LANG=C` (and optional `DEBIAN_FRONTEND=noninteractive`) *after* `sudo`/`doas`
///   via `env` so `sudoers env_reset` does not strip them.
/// - Never passes `-A` or `-S` to `doas` (`doas(1)` lacks both).
///
/// # Panics
///
/// Panics if `program` is empty or contains `=`. Prefer [`try_build_elevated_pty_spec`] for
/// non-constant program names.
#[must_use]
pub fn build_elevated_pty_spec(
    escalator: EscalatorKind,
    askpass: Option<(&AskpassSocketGuard, AskpassMode)>,
    program: &str,
    args: &[String],
    debian_noninteractive: bool,
) -> PtyCommandSpec {
    try_build_elevated_pty_spec(escalator, askpass, program, args, debian_noninteractive)
        .expect("elevated program name must be non-empty and must not contain '='")
}

fn shell_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader};
    use std::os::unix::fs::MetadataExt;

    use crate::pty_engine::PtyHandle;

    use super::*;

    #[test]
    fn rt17_askpass_socket_permissions_uid_verification_and_cleanup() {
        let secret = SecretString::from("test-passphrase-never-in-env");
        let guard = AskpassSocketGuard::start(Path::new("/bin/true"), secret).unwrap();

        let dir_path = guard.script_path().parent().unwrap().to_path_buf();
        let dir_mode = fs::metadata(&dir_path).unwrap().mode() & 0o777;
        let sock_mode = fs::metadata(guard.socket_path()).unwrap().mode() & 0o777;
        let script_mode = fs::metadata(guard.script_path()).unwrap().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(sock_mode, 0o600);
        assert_eq!(script_mode, 0o700);

        let mut out = Zeroizing::new(Vec::new());
        run_askpass_client_to(guard.socket_path(), getuid(), &mut *out).unwrap();
        assert_eq!(out.as_slice(), b"test-passphrase-never-in-env\n");

        drop(guard);
        assert!(!dir_path.exists());
    }

    #[test]
    fn rt17_wrong_uid_probe_receives_no_secret_and_does_not_terminate_server() {
        let wrong_uid = Uid::from_raw(getuid().as_raw().wrapping_add(1));
        let secret = SecretString::from("must-not-leak-to-wrong-uid");
        let guard =
            AskpassSocketGuard::start_with_expected_uid(Path::new("/bin/true"), secret, wrong_uid)
                .unwrap();

        // First probe has our UID != expected_uid: must receive EOF without secret.
        let stream1 = UnixStream::connect(guard.socket_path()).unwrap();
        let mut reader1 = BufReader::new(stream1);
        let mut got1 = String::new();
        reader1.read_line(&mut got1).unwrap();
        assert!(got1.is_empty(), "wrong UID received data: {got1:?}");

        // Server must still be alive accepting subsequent connections (break moved inside uid branch).
        let stream2 = UnixStream::connect(guard.socket_path()).unwrap();
        let mut reader2 = BufReader::new(stream2);
        let mut got2 = String::new();
        reader2.read_line(&mut got2).unwrap();
        assert!(got2.is_empty());

        let dir_path = guard.script_path().parent().unwrap().to_path_buf();
        assert!(!guard.handle.as_ref().unwrap().is_finished());
        drop(guard);
        assert!(!dir_path.exists());
    }

    #[test]
    fn rt17_askpass_client_rejects_symlink_wrong_server_uid_and_oversized_response() {
        let dir = TempDir::new().unwrap();
        let sock_path = dir.path().join("srv.sock");
        let link_path = dir.path().join("link.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();
        std::os::unix::fs::symlink(&sock_path, &link_path).unwrap();

        let mut out = Vec::new();
        let sym_err = run_askpass_client_to(&link_path, getuid(), &mut out).unwrap_err();
        assert_eq!(sym_err.kind(), io::ErrorKind::InvalidInput);

        // Wrong server peer UID (unless running as root, since root peer is allowed).
        if !getuid().is_root() {
            let fake_expected = Uid::from_raw(getuid().as_raw().wrapping_add(1));
            let srv = thread::spawn(move || {
                let _ = listener.accept();
            });
            let uid_err = run_askpass_client_to(&sock_path, fake_expected, &mut out).unwrap_err();
            assert_eq!(uid_err.kind(), io::ErrorKind::PermissionDenied);
            let _ = srv.join();
        } else {
            drop(listener);
        }

        // Oversized response > MAX_ASKPASS_LEN must be rejected.
        let big_sock = dir.path().join("big.sock");
        let big_listener = UnixListener::bind(&big_sock).unwrap();
        let big_srv = thread::spawn(move || {
            if let Ok((mut stream, _)) = big_listener.accept() {
                let payload = vec![b'A'; MAX_ASKPASS_LEN + 16];
                let _ = stream.write_all(&payload);
            }
        });
        let big_err = run_askpass_client_to(&big_sock, getuid(), &mut out).unwrap_err();
        assert_eq!(big_err.kind(), io::ErrorKind::InvalidData);
        let _ = big_srv.join();
    }

    #[test]
    fn rt18_direct_root_env_args_and_child_proc_environ_isolation() {
        let args = ["apt-get".to_owned(), "update".to_owned()];
        let root_spec =
            build_elevated_pty_spec(EscalatorKind::DirectRoot, None, "apt-get", &args[1..], true);
        assert!(root_spec.scrub_askpass_env);
        assert!(
            root_spec
                .env
                .contains(&("LC_ALL".to_owned(), "C".to_owned()))
        );
        assert!(root_spec.env.contains(&("LANG".to_owned(), "C".to_owned())));
        assert!(
            root_spec
                .env
                .contains(&("DEBIAN_FRONTEND".to_owned(), "noninteractive".to_owned()))
        );

        let root_interactive = build_elevated_pty_spec(
            EscalatorKind::DirectRoot,
            None,
            "apt-get",
            &args[1..],
            false,
        );
        assert!(
            !root_interactive
                .env
                .iter()
                .any(|(k, _)| k == "DEBIAN_FRONTEND")
        );

        // Spawn an unprivileged child inspecting its real process environment directly.
        // (`env` reads its own environment; `< /proc/self/environ` redirected by `sh` can yield 0 bytes on some kernels.)
        let mut spec = PtyCommandSpec::new("sh").args([
            "-c",
            "env | grep -E '^(RIG_SUDO_PASS|SUDO_ASKPASS|SSH_ASKPASS|COLUMNS|LINES)=' || echo ENV_CLEAN",
        ]);
        spec.env.push(("RIG_SUDO_PASS".into(), "secret".into()));
        spec.env.push(("SUDO_ASKPASS".into(), "/tmp/evil".into()));
        spec.env
            .push(("SSH_ASKPASS".into(), "/tmp/evil-ssh".into()));
        spec.env.push(("COLUMNS".into(), "999".into()));
        spec.env.push(("LINES".into(), "999".into()));
        let done = PtyHandle::spawn(spec).unwrap().wait().unwrap();
        assert!(done.exit_status.success());
        assert!(
            done.tail_lines.iter().any(|l| l == "ENV_CLEAN"),
            "unexpected env leak in {:?}",
            done.tail_lines
        );
    }

    #[test]
    fn credential_probe_timeout_kills_hung_command() {
        let t0 = Instant::now();
        let ok = run_probe_with_timeout(
            Path::new("/bin/sh"),
            &["-c", "sleep 10"],
            Duration::from_millis(120),
        );
        assert!(!ok);
        assert!(t0.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn rt19_doas_never_uses_askpass_and_sudo_preserves_env_under_env_reset() {
        let args = ["apt-get".to_owned(), "update".to_owned()];
        let doas_spec =
            build_elevated_pty_spec(EscalatorKind::Doas, None, "apt-get", &args[1..], true);
        assert_eq!(doas_spec.program, "doas");
        assert!(!doas_spec.args.contains(&"-A".to_owned()));
        assert!(!doas_spec.args.contains(&"-S".to_owned()));
        assert!(doas_spec.args.contains(&"LC_ALL=C".to_owned()));
        assert!(
            doas_spec
                .args
                .contains(&"DEBIAN_FRONTEND=noninteractive".to_owned())
        );
        assert!(doas_spec.scrub_askpass_env);

        let sudo_spec =
            build_elevated_pty_spec(EscalatorKind::Sudo, None, "apt-get", &args[1..], true);
        assert_eq!(sudo_spec.program, "sudo");
        assert_eq!(sudo_spec.args[0], "env");
        assert!(sudo_spec.args.contains(&"LC_ALL=C".to_owned()));
    }

    #[test]
    fn askpass_client_errors_on_empty_eof_and_read_timeout() {
        let dir = TempDir::new().unwrap();
        let eof_sock = dir.path().join("eof.sock");
        let eof_listener = UnixListener::bind(&eof_sock).unwrap();
        let eof_srv = thread::spawn(move || {
            let _ = eof_listener.accept();
        });
        let mut out = Vec::new();
        let eof_err = run_askpass_client_to(&eof_sock, getuid(), &mut out).unwrap_err();
        assert_eq!(eof_err.kind(), io::ErrorKind::UnexpectedEof);
        assert!(out.is_empty());
        eof_srv.join().unwrap();

        let silent_sock = dir.path().join("silent.sock");
        let silent_listener = UnixListener::bind(&silent_sock).unwrap();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let silent_srv = thread::spawn(move || {
            if let Ok((_stream, _)) = silent_listener.accept() {
                let _ = done_rx.recv();
            }
        });
        let t0 = Instant::now();
        let timeout_err = run_askpass_client_to_with_timeout(
            &silent_sock,
            getuid(),
            Duration::from_millis(200),
            &mut out,
        )
        .unwrap_err();
        assert!(
            matches!(
                timeout_err.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            ),
            "expected timeout error, got {timeout_err:?}"
        );
        assert!(t0.elapsed() < Duration::from_secs(2));
        let _ = done_tx.send(());
        silent_srv.join().unwrap();
    }

    #[test]
    fn find_in_path_skips_empty_segments_and_checks_executability() {
        let dir = TempDir::new().unwrap();
        let bin_dir = dir.path().join("bin");
        fs::create_dir(&bin_dir).unwrap();
        let bin = bin_dir.join("rig-probe-bin");
        fs::write(&bin, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&bin, Permissions::from_mode(0o644)).unwrap();

        // Non-executable file must not be returned.
        let path_nonexec = env::join_paths([Path::new(""), bin_dir.as_path()]).unwrap();
        assert_eq!(find_in_path_value("rig-probe-bin", &path_nonexec), None);

        // Empty PATH segment must never resolve a relative file in cwd.
        let cwd_dir = dir.path().join("cwd");
        fs::create_dir(&cwd_dir).unwrap();
        let cwd_bin = cwd_dir.join("Cargo.toml");
        assert!(find_in_path_value("Cargo.toml", OsStr::new(":")).is_none());
        let _ = cwd_bin;

        // Executable file in non-empty dir resolves properly.
        fs::set_permissions(&bin, Permissions::from_mode(0o755)).unwrap();
        let path_exec = env::join_paths([Path::new(""), bin_dir.as_path()]).unwrap();
        assert_eq!(find_in_path_value("rig-probe-bin", &path_exec), Some(bin));
    }

    #[test]
    fn elevated_pty_spec_rejects_equals_in_program_and_keeps_env_assignments_before_program() {
        let err = try_build_elevated_pty_spec(
            EscalatorKind::Sudo,
            None,
            "FOO=bar",
            &["arg".to_owned()],
            false,
        )
        .unwrap_err();
        assert!(matches!(err, ElevatorError::InvalidProgram(ref p) if p == "FOO=bar"));

        let empty_err =
            try_build_elevated_pty_spec(EscalatorKind::Doas, None, "", &[], false).unwrap_err();
        assert!(matches!(empty_err, ElevatorError::InvalidProgram(_)));

        let spec = try_build_elevated_pty_spec(
            EscalatorKind::Sudo,
            None,
            "pacman",
            &["-Syu".to_owned()],
            false,
        )
        .unwrap();
        assert_eq!(
            spec.args,
            vec!["env", "LC_ALL=C", "LANG=C", "pacman", "-Syu"]
        );
    }
}
