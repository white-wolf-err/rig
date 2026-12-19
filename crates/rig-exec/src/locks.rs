use std::fs::{self, File};
use std::path::Path;

use compact_str::CompactString;
use rig_core::LockStatus;
use rustix::process::{Flock, FlockOffsetType, FlockType, fcntl_getlk};

/// Checks `/var/lib/pacman/db.lck` (or custom path) without ever modifying or unlinking it.
/// Scans `/proc` strictly for `pacman` / `libalpm` processes to avoid blaming unrelated tools.
#[must_use]
pub fn check_pacman_lock(lock_path: &Path) -> LockStatus {
    if !lock_path.exists() {
        return LockStatus::Unlocked;
    }

    let holder = find_proc_matching(|comm, cmdline| {
        comm == "pacman" || cmdline.contains("pacman") || cmdline.contains("libalpm")
    });

    match holder {
        Some((pid, comm)) => LockStatus::Locked {
            path: CompactString::from(lock_path.to_string_lossy()),
            holder_pid: Some(pid),
            holder_cmd: Some(comm),
            possibly_stale: false,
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
#[must_use]
pub fn check_fcntl_lock(lock_path: &Path) -> LockStatus {
    let Ok(file) = File::open(lock_path) else {
        return LockStatus::Unlocked;
    };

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
        Ok(None) | Err(_) => LockStatus::Unlocked,
    }
}

#[must_use]
pub fn check_apt_locks() -> LockStatus {
    const PATHS: [&str; 4] = [
        "/var/lib/dpkg/lock-frontend",
        "/var/lib/dpkg/lock",
        "/var/cache/apt/archives/lock",
        "/var/lib/apt/lists/lock",
    ];
    for p in PATHS {
        let status = check_fcntl_lock(Path::new(p));
        if matches!(status, LockStatus::Locked { .. }) {
            return status;
        }
    }
    LockStatus::Unlocked
}

#[must_use]
pub fn check_dnf_locks() -> LockStatus {
    const PATHS: [&str; 3] = [
        "/run/dnf/rpmtransaction.lock",
        "/usr/lib/sysimage/rpm/.rpm.lock",
        "/var/lib/rpm/.rpm.lock",
    ];
    for p in PATHS {
        let status = check_fcntl_lock(Path::new(p));
        if matches!(status, LockStatus::Locked { .. }) {
            return status;
        }
    }
    LockStatus::Unlocked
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

fn find_proc_matching<F>(pred: F) -> Option<(u32, CompactString)>
where
    F: Fn(&str, &str) -> bool,
{
    let entries = fs::read_dir("/proc").ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Ok(pid) = name_str.parse::<u32>() else {
            continue;
        };
        let comm = read_proc_comm(pid).unwrap_or_default();
        let cmdline_bytes = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        let cmdline = String::from_utf8_lossy(&cmdline_bytes).replace('\0', " ");
        if pred(comm.as_str(), &cmdline) {
            return Some((pid, comm));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};
    use std::time::Duration;

    use tempfile::TempDir;

    use super::*;

    #[test]
    fn rt27b_existing_unlocked_file_reports_unlocked_and_live_fcntl_lock_reports_locked() {
        let dir = TempDir::new().unwrap();
        let lock_path = dir.path().join("lock-frontend");
        fs::write(&lock_path, b"").unwrap();

        // File exists on disk, but nobody holds F_WRLCK -> must report Unlocked!
        assert_eq!(check_fcntl_lock(&lock_path), LockStatus::Unlocked);

        // Spawn child holding POSIX fcntl(F_SETLK, F_WRLCK) across the file.
        let mut child = Command::new("python3")
            .arg("-c")
            .arg(
                "import fcntl, sys, time\n\
                 f = open(sys.argv[1], 'r+')\n\
                 fcntl.lockf(f, fcntl.LOCK_EX)\n\
                 sys.stdout.write('LOCKED\\n')\n\
                 sys.stdout.flush()\n\
                 time.sleep(5)\n",
            )
            .arg(&lock_path)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();

        // Wait for child to print LOCKED
        use std::io::Read;
        let mut buf = [0u8; 16];
        let mut stdout = child.stdout.take().unwrap();
        let _ = stdout.read(&mut buf);
        std::thread::sleep(Duration::from_millis(20));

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
            LockStatus::Unlocked => panic!("expected Locked while child held fcntl F_WRLCK"),
        }

        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(check_fcntl_lock(&lock_path), LockStatus::Unlocked);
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
}
