use std::env;
use std::fs::{self, Permissions};
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};

use rig_core::config::{AskpassMode, EscalatorMode};
use rustix::net::sockopt::socket_peercred;
use rustix::process::getuid;
use secrecy::{ExposeSecret, SecretString};
use tempfile::{Builder, TempDir};
use thiserror::Error;

use crate::pty_engine::PtyCommandSpec;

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
    #[error("askpass socket setup failed: {0}")]
    Io(#[from] io::Error),
}

fn find_in_path(bin: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    for dir in env::split_paths(&path) {
        let candidate = dir.join(bin);
        if let Ok(meta) = fs::metadata(&candidate)
            && meta.is_file()
            && (meta.permissions().mode() & 0o111) != 0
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

/// Non-interactive probe (`sudo -n true` / `doas -n true`) to check whether credentials are cached.
#[must_use]
pub fn has_cached_credentials(kind: EscalatorKind) -> bool {
    match kind {
        EscalatorKind::DirectRoot => true,
        EscalatorKind::Sudo => Command::new("sudo")
            .args(["-n", "true"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success()),
        EscalatorKind::Doas => Command::new("doas")
            .args(["-n", "true"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success()),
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
        fs::write(&script_path, script_body)?;
        fs::set_permissions(&script_path, Permissions::from_mode(0o700))?;

        let expected_uid = getuid();
        let shutdown = Arc::new(AtomicBool::new(false));
        let thread_shutdown = Arc::clone(&shutdown);

        let handle = thread::Builder::new()
            .name("rig-askpass-sock".to_owned())
            .spawn(move || {
                // Keep secret inside this thread only; zeroized on drop via SecretString.
                let secret = secret;
                while !thread_shutdown.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            if let Ok(cred) = socket_peercred(&stream)
                                && cred.uid == expected_uid
                            {
                                let _ = stream.write_all(secret.expose_secret().as_bytes());
                                let _ = stream.write_all(b"\n");
                                let _ = stream.flush();
                            }
                            break;
                        }
                        Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(std::time::Duration::from_millis(15));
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
    let stream = UnixStream::connect(sock_path)?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut stdout = io::stdout();
    stdout.write_all(line.as_bytes())?;
    stdout.flush()
}

/// Builds a `PtyCommandSpec` that wraps privilege escalation cleanly (`RT-17`, `RT-19`):
/// - Never sets `RIG_SUDO_PASS`.
/// - Passes `LC_ALL=C` / `LANG=C` (and optional `DEBIAN_FRONTEND=noninteractive`) *after* `sudo`/`doas`
///   via `env` so `sudoers env_reset` does not strip them.
/// - Never passes `-A` or `-S` to `doas` (`doas(1)` lacks both).
#[must_use]
pub fn build_elevated_pty_spec(
    escalator: EscalatorKind,
    askpass: Option<(&AskpassSocketGuard, AskpassMode)>,
    program: &str,
    args: &[String],
    debian_noninteractive: bool,
) -> PtyCommandSpec {
    let mut env_args = vec!["LC_ALL=C".to_owned(), "LANG=C".to_owned()];
    if debian_noninteractive {
        env_args.push("DEBIAN_FRONTEND=noninteractive".to_owned());
    }

    match escalator {
        EscalatorKind::DirectRoot => {
            let mut spec = PtyCommandSpec::new(program).args(args.iter().cloned());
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
    }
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
    use std::os::unix::fs::MetadataExt;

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

        let stream = UnixStream::connect(guard.socket_path()).unwrap();
        let mut reader = BufReader::new(stream);
        let mut got = String::new();
        reader.read_line(&mut got).unwrap();
        assert_eq!(got, "test-passphrase-never-in-env\n");

        drop(guard);
        assert!(!dir_path.exists());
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
}
