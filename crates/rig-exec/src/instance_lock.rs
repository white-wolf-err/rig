use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use rustix::fs::{FlockOperation, OFlags, flock};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum InstanceLockError {
    #[error("another rig instance already holds the lock at {0}")]
    AlreadyRunning(PathBuf),
    #[error("failed to acquire instance lock at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// Exclusive process instance lock via `flock(LOCK_EX | LOCK_NB)`.
///
/// Never unlinks the lockfile on drop to prevent inode-replacement races (`F-23` / `RT-27a`).
#[derive(Debug)]
pub struct InstanceLock {
    _file: File,
    path: PathBuf,
}

impl InstanceLock {
    pub fn try_acquire(path: impl AsRef<Path>) -> Result<Self, InstanceLockError> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)
                .map_err(|source| InstanceLockError::Io {
                    path: path.clone(),
                    source,
                })?;
        }

        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(OFlags::NOFOLLOW.bits() as i32)
            .open(&path)
            .map_err(|source| InstanceLockError::Io {
                path: path.clone(),
                source,
            })?;

        loop {
            match flock(&file, FlockOperation::NonBlockingLockExclusive) {
                Ok(()) => {
                    return Ok(Self { _file: file, path });
                }
                Err(err) if err == rustix::io::Errno::INTR => continue,
                Err(err) if err == rustix::io::Errno::WOULDBLOCK => {
                    return Err(InstanceLockError::AlreadyRunning(path));
                }
                Err(err) => {
                    return Err(InstanceLockError::Io {
                        path,
                        source: io::Error::from(err),
                    });
                }
            }
        }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        // Explicit unlock releases the open file description immediately even if
        // another thread concurrently forked just before `execve`.
        let _ = flock(&self._file, FlockOperation::Unlock);
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::MetadataExt;

    use tempfile::TempDir;

    use super::*;

    #[test]
    fn rt27a_flock_prevents_concurrent_lock_and_preserves_inode() {
        let dir = TempDir::new().unwrap();
        let lock_path = dir.path().join("rig.lock");

        let first = InstanceLock::try_acquire(&lock_path).unwrap();
        let first_inode = fs::metadata(&lock_path).unwrap().ino();

        let second = InstanceLock::try_acquire(&lock_path);
        assert!(matches!(second, Err(InstanceLockError::AlreadyRunning(_))));

        drop(first);

        // Lockfile must remain on disk with the exact same inode (never unlinked).
        assert!(lock_path.exists());
        let after_drop_inode = fs::metadata(&lock_path).unwrap().ino();
        assert_eq!(first_inode, after_drop_inode);

        let reacquired = InstanceLock::try_acquire(&lock_path).unwrap();
        assert_eq!(fs::metadata(reacquired.path()).unwrap().ino(), first_inode);
    }

    #[test]
    fn instance_lock_refuses_symlink() {
        let dir = TempDir::new().unwrap();
        let target = dir.path().join("real.lock");
        let link = dir.path().join("rig.lock");
        fs::write(&target, b"").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let err = InstanceLock::try_acquire(&link).expect_err("symlink lock must fail");
        match err {
            InstanceLockError::Io { source, .. } => {
                assert_eq!(
                    source.raw_os_error(),
                    Some(rustix::io::Errno::LOOP.raw_os_error())
                );
            }
            other => panic!("expected ELOOP IO error, got {other:?}"),
        }
    }
}
