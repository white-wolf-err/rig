use std::fs::{self, OpenOptions};
use std::io::ErrorKind;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use compact_str::CompactString;
use rig_core::LockStatus;
use rustix::fs::OFlags;
use rustix::process::{Flock, FlockOffsetType, FlockType, fcntl_getlk};

/// Checks `/var/lib/pacman/db.lck` (or custom path) without ever modifying or unlinking it.
///
/// Identifies confirmed holders via open `/proc/<pid>/fd/*` links matching `lock_path`
/// (`possibly_stale: false`). If no readable fd matches, falls back conservatively to a
/// `comm == "pacman"` process whose `/proc/<pid>/fd` was unreadable (`possibly_stale: true`),
/// never blaming a read-only `pacman` whose readable `/proc/<pid>/fd` proved it does not hold
/// the lock (`F-23`).
#[must_use]
pub fn check_pacman_lock(lock_path: &Path) -> LockStatus {
    match fs::symlink_metadata(lock_path) {
        Ok(_) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => return LockStatus::Unlocked,
        Err(err) => {
            return LockStatus::Unknown {
                path: CompactString::from(lock_path.to_string_lossy()),
                reason: CompactString::from(err.to_string()),
            };
        }
    }

    match find_pacman_lock_holder(lock_path) {
        Some((pid, comm, possibly_stale)) => LockStatus::Locked {
            path: CompactString::from(lock_path.to_string_lossy()),
            holder_pid: Some(pid),
            holder_cmd: if comm.is_empty() { None } else { Some(comm) },
            possibly_stale,
        },
        None => LockStatus::Locked {
            path: CompactString::from(lock_path.to_string_lossy()),
            holder_pid: None,
            holder_cmd: None,
            possibly_stale: true,
        },
    }
}

/// Checks POSIX `fcntl(F_GETLK)` write-lock status read-only (for APT/dpkg/DNF5/RPM lockfiles,
/// which normally exist on disk even when unlocked — `RT-27b`).
///
/// Opens with `O_NOFOLLOW | O_NONBLOCK` and rejects non-regular files (e.g. rogue FIFOs) so lock
/// detection never blocks. Surfaces `EACCES`/`EPERM`, symlinks, non-regular files, and unexpected
/// I/O errors as [`LockStatus::Unknown`] rather than silently reporting [`LockStatus::Unlocked`].
#[must_use]
pub fn check_fcntl_lock(lock_path: &Path) -> LockStatus {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
        .open(lock_path)
    {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::NotFound => return LockStatus::Unlocked,
        Err(err) => {
            return LockStatus::Unknown {
                path: CompactString::from(lock_path.to_string_lossy()),
                reason: CompactString::from(err.to_string()),
            };
        }
    };

    match file.metadata() {
        Ok(meta) if !meta.is_file() => {
            return LockStatus::Unknown {
                path: CompactString::from(lock_path.to_string_lossy()),
                reason: CompactString::from("lock path is not a regular file"),
            };
        }
        Ok(_) => {}
        Err(err) => {
            return LockStatus::Unknown {
                path: CompactString::from(lock_path.to_string_lossy()),
                reason: CompactString::from(err.to_string()),
            };
        }
    }

    let query = Flock {
        start: 0,
        length: 0,
        pid: None,
        typ: FlockType::WriteLock,
        offset_type: FlockOffsetType::Set,
    };

    match fcntl_getlk(&file, &query) {
        Ok(Some(blocker)) => {
            let pid = blocker.pid.map(|p| p.as_raw_nonzero().get() as u32);
            let comm = pid.and_then(read_proc_comm);
            LockStatus::Locked {
                path: CompactString::from(lock_path.to_string_lossy()),
                holder_pid: pid,
                holder_cmd: comm,
                possibly_stale: false,
            }
        }
        Ok(None) => LockStatus::Unlocked,
        Err(err) => LockStatus::Unknown {
            path: CompactString::from(lock_path.to_string_lossy()),
            reason: CompactString::from(std::io::Error::from(err).to_string()),
        },
    }
}

fn check_fcntl_lock_paths(paths: &[&str]) -> LockStatus {
    let mut first_unknown: Option<LockStatus> = None;
    for p in paths {
        match check_fcntl_lock(Path::new(p)) {
            locked @ LockStatus::Locked { .. } => return locked,
            unknown @ LockStatus::Unknown { .. } if first_unknown.is_none() => {
                first_unknown = Some(unknown);
            }
            _ => {}
        }
    }
    first_unknown.unwrap_or(LockStatus::Unlocked)
}

#[must_use]
pub fn check_apt_locks() -> LockStatus {
    const PATHS: [&str; 4] = [
        "/var/lib/dpkg/lock-frontend",
        "/var/lib/dpkg/lock",
        "/var/cache/apt/archives/lock",
        "/var/lib/apt/lists/lock",
    ];
    check_fcntl_lock_paths(&PATHS)
}

#[must_use]
pub fn check_dnf_locks() -> LockStatus {
    const PATHS: [&str; 3] = [
        "/run/dnf/rpmtransaction.lock",
        "/usr/lib/sysimage/rpm/.rpm.lock",
        "/var/lib/rpm/.rpm.lock",
    ];
    check_fcntl_lock_paths(&PATHS)
}

fn read_proc_comm(pid: u32) -> Option<CompactString> {
    let raw = fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(CompactString::from(trimmed))
    }
}

enum FdCheck {
    HoldsLock,
    DoesNotHold,
    Unreadable,
}

fn proc_has_open_path(pid: u32, lock_path: &Path, canonical_target: Option<&Path>) -> FdCheck {
    let fds = match fs::read_dir(format!("/proc/{pid}/fd")) {
        Ok(fds) => fds,
        Err(err) if err.kind() == ErrorKind::PermissionDenied => return FdCheck::Unreadable,
        Err(_) => return FdCheck::DoesNotHold,
    };
    let mut saw_unreadable = false;
    for fd in fds.flatten() {
        let target = match fs::read_link(fd.path()) {
            Ok(target) => target,
            Err(err) if err.kind() == ErrorKind::PermissionDenied => {
                saw_unreadable = true;
                continue;
            }
            Err(_) => continue,
        };
        if target == lock_path {
            return FdCheck::HoldsLock;
        }
        if let Some(canon) = canonical_target
            && target == canon
        {
            return FdCheck::HoldsLock;
        }
    }
    if saw_unreadable {
        FdCheck::Unreadable
    } else {
        FdCheck::DoesNotHold
    }
}

/// Returns `(pid, comm, possibly_stale)`.
/// Confirmed open-fd matches always win over unreadable-fd `comm == "pacman"` fallbacks.
fn find_pacman_lock_holder(lock_path: &Path) -> Option<(u32, CompactString, bool)> {
    let self_pid = std::process::id();
    let canonical_target = fs::canonicalize(lock_path).ok();
    let entries = fs::read_dir("/proc").ok()?;
    let mut unreadable_pacman: Option<(u32, CompactString)> = None;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Ok(pid) = name_str.parse::<u32>() else {
            continue;
        };
        if pid == self_pid {
            continue;
        }
        let comm = read_proc_comm(pid).unwrap_or_default();
        match proc_has_open_path(pid, lock_path, canonical_target.as_deref()) {
            FdCheck::HoldsLock => return Some((pid, comm, false)),
            FdCheck::Unreadable if unreadable_pacman.is_none() && comm == "pacman" => {
                unreadable_pacman = Some((pid, comm));
            }
            FdCheck::DoesNotHold | FdCheck::Unreadable => {}
        }
    }
    unreadable_pacman.map(|(pid, comm)| (pid, comm, true))
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::fs::Permissions;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use rustix::fs::{FlockOperation, fcntl_lock};
    use rustix::process::getuid;
    use tempfile::TempDir;

    use super::*;

    const HELPER_ENV: &str = "RIG_TEST_FCNTL_LOCK_PATH";

    #[test]
    fn rt27b_child_lock_helper() {
        let Ok(path) = env::var(HELPER_ENV) else {
            return;
        };
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .expect("open lockfile in helper");
        fcntl_lock(&file, FlockOperation::NonBlockingLockExclusive)
            .expect("acquire fcntl F_SETLK write lock");
        let mut stdout = std::io::stdout().lock();
        writeln!(stdout, "LOCKED").expect("signal parent");
        stdout.flush().expect("flush signal");

        // Keep lock held until parent closes stdin.
        let mut sink = [0_u8; 1];
        let _ = std::io::stdin().read(&mut sink);
    }

    #[test]
    fn rt27b_existing_unlocked_file_reports_unlocked_and_live_fcntl_lock_reports_locked() {
        let dir = TempDir::new().unwrap();
        let lock_path = dir.path().join("lock-frontend");
        fs::write(&lock_path, b"").unwrap();

        // File exists on disk, but nobody holds F_WRLCK -> must report Unlocked!
        assert_eq!(check_fcntl_lock(&lock_path), LockStatus::Unlocked);

        // Re-exec this test binary as a separate child holding POSIX fcntl(F_SETLK, F_WRLCK).
        let exe = env::current_exe().unwrap();
        let mut child = Command::new(exe)
            .args([
                "--exact",
                "locks::tests::rt27b_child_lock_helper",
                "--nocapture",
            ])
            .env(HELPER_ENV, &lock_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();

        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        loop {
            line.clear();
            let n = reader.read_line(&mut line).unwrap();
            assert!(n > 0, "helper exited before reporting LOCKED");
            if line.trim() == "LOCKED" {
                break;
            }
        }

        let status = check_fcntl_lock(&lock_path);
        match status {
            LockStatus::Locked {
                holder_pid,
                possibly_stale,
                ..
            } => {
                assert_eq!(holder_pid, Some(child.id()));
                assert!(!possibly_stale);
            }
            other => panic!("expected Locked while child held fcntl F_WRLCK, got {other:?}"),
        }

        // Closing child stdin releases the lock and exits cleanly.
        drop(child.stdin.take());
        let exit = child.wait().unwrap();
        assert!(exit.success());
        assert_eq!(check_fcntl_lock(&lock_path), LockStatus::Unlocked);
    }

    #[test]
    fn fcntl_lock_surfaces_permission_denied_as_unknown() {
        if getuid().is_root() {
            return;
        }
        let dir = TempDir::new().unwrap();
        let lock_path = dir.path().join("restricted.lock");
        fs::write(&lock_path, b"").unwrap();
        fs::set_permissions(&lock_path, Permissions::from_mode(0o000)).unwrap();

        let status = check_fcntl_lock(&lock_path);
        let _ = fs::set_permissions(&lock_path, Permissions::from_mode(0o600));
        assert!(
            matches!(status, LockStatus::Unknown { .. }),
            "expected Unknown on unreadable lockfile, got {status:?}"
        );
    }

    #[test]
    fn pacman_missing_and_stale_lock_detection_never_deletes_lockfile() {
        let dir = TempDir::new().unwrap();
        let lock_path = dir.path().join("db.lck");
        assert_eq!(check_pacman_lock(&lock_path), LockStatus::Unlocked);

        fs::write(&lock_path, b"").unwrap();
        let status = check_pacman_lock(&lock_path);
        assert!(matches!(status, LockStatus::Locked { .. }));
        // Never auto-delete db.lck!
        assert!(lock_path.exists());
    }

    #[test]
    fn f23_pacman_lock_ignores_cmdline_substring_and_detects_open_fd_holder() {
        let dir = TempDir::new().unwrap();
        let lock_path = dir.path().join("db.lck");
        fs::write(&lock_path, b"").unwrap();

        // Spawn a process with "pacman" and "libalpm" in argv that does NOT open db.lck.
        let mut decoy = Command::new("sh")
            .args(["-c", "sleep 5", "decoy", "pacman", "libalpm"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();

        let status = check_pacman_lock(&lock_path);
        let _ = decoy.kill();
        let _ = decoy.wait();
        match status {
            LockStatus::Locked {
                holder_pid,
                possibly_stale,
                ..
            } => {
                assert_ne!(holder_pid, Some(decoy.id()));
                if holder_pid.is_none() {
                    assert!(possibly_stale);
                }
            }
            other => panic!("expected Locked for existing db.lck, got {other:?}"),
        }

        // Now spawn a child that actually keeps lock_path open via fd -> detected accurately.
        let mut holder = Command::new("sh")
            .args(["-c", "exec 3<\"$1\"; echo READY; sleep 5", "sh"])
            .arg(&lock_path)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();

        let mut reader = BufReader::new(holder.stdout.take().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "READY");

        let held_status = check_pacman_lock(&lock_path);
        let _ = holder.kill();
        let _ = holder.wait();
        match held_status {
            LockStatus::Locked {
                holder_pid,
                possibly_stale,
                ..
            } => {
                assert_eq!(holder_pid, Some(holder.id()));
                assert!(!possibly_stale);
            }
            other => panic!("expected Locked with holder pid, got {other:?}"),
        }
    }

    #[test]
    fn fcntl_lock_does_not_block_on_fifo_and_rejects_symlink() {
        let dir = TempDir::new().unwrap();
        let fifo = dir.path().join("rogue.lock");
        let status = Command::new("mkfifo").arg(&fifo).status().unwrap();
        assert!(status.success());

        let t0 = Instant::now();
        let fifo_status = check_fcntl_lock(&fifo);
        assert!(
            t0.elapsed() < Duration::from_secs(1),
            "check_fcntl_lock blocked on FIFO for {:?}",
            t0.elapsed()
        );
        assert!(
            matches!(fifo_status, LockStatus::Unknown { .. }),
            "expected Unknown for FIFO lockfile, got {fifo_status:?}"
        );

        let real = dir.path().join("real.lock");
        fs::write(&real, b"").unwrap();
        let link = dir.path().join("link.lock");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let link_status = check_fcntl_lock(&link);
        assert!(
            matches!(link_status, LockStatus::Unknown { .. }),
            "expected Unknown for symlink lockfile, got {link_status:?}"
        );
    }
}
