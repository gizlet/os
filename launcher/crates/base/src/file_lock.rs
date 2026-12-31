//! Exclusive `flock(2)` / `LockFileEx` guard that unlocks explicitly on `Drop`.
//!
//! On Unix, `flock(2)` locks belong to the open file description rather than the
//! descriptor. When another thread forks a child process, that child transiently
//! shares every open file description until it calls `exec(2)` (close-on-exec
//! descriptors included). Dropping a locked `File` without calling `unlock()`
//! leaves the lock held until the child finishes `exec(2)`. Calling `unlock()`
//! before closing releases the lock immediately for every holder sharing the
//! open file description.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::path::Path;

/// Exclusive file lock guard that explicitly unlocks before closing.
pub struct FileLock(File);

impl FileLock {
    fn open(path: &Path) -> io::Result<File> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)
    }

    /// Creates parent directories if needed, opens `path`, and acquires an
    /// exclusive lock, blocking until available.
    pub fn lock(path: &Path) -> io::Result<Self> {
        let file = Self::open(path)?;
        file.lock()?;
        Ok(Self(file))
    }

    /// Opens `path` (creating parent directories if needed) and attempts to
    /// acquire an exclusive lock without blocking. Returns `Ok(None)` when
    /// another holder currently owns the lock.
    pub fn try_lock(path: &Path) -> io::Result<Option<Self>> {
        let file = Self::open(path)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self(file))),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(err)) => Err(err),
        }
    }

    /// Wraps an already exclusively locked `File` (for callers that acquire the
    /// lock through a cancellable polling loop).
    pub fn from_locked(file: File) -> Self {
        Self(file)
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_blocks_concurrent_try_lock_and_releases_on_drop() {
        let dir = crate::testing::temp("file-lock-basic");
        let path = dir.join("nested/.lock");

        let guard = FileLock::lock(&path).unwrap();
        assert!(FileLock::try_lock(&path).unwrap().is_none(), "held lock must block try_lock");
        drop(guard);
        assert!(FileLock::try_lock(&path).unwrap().is_some(), "dropped lock must be free immediately");

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn dropped_file_lock_is_free_while_another_thread_is_mid_fork_before_exec() {
        use std::io::{Read, Write};
        use std::os::fd::AsRawFd;
        use std::os::unix::net::UnixStream;
        use std::os::unix::process::CommandExt;

        let dir = crate::testing::temp("file-lock-fork");
        let path = dir.join(".lock");
        let guard = FileLock::lock(&path).unwrap();
        assert!(FileLock::try_lock(&path).unwrap().is_none());

        // Spawn a child on another thread that pauses between fork(2) and exec(2),
        // holding a duplicate reference to every open file description in this process.
        let (mut test_end, process_end) = UnixStream::pair().unwrap();
        let (test_fd, fd) = (test_end.as_raw_fd(), process_end.as_raw_fd());
        let other = std::thread::spawn(move || {
            let mut cmd = std::process::Command::new("true");
            // SAFETY: pre_exec only calls async-signal-safe close/write/read on inherited fds.
            unsafe {
                cmd.pre_exec(move || {
                    let mut byte = 0u8;
                    libc::close(test_fd);
                    if libc::write(fd, (&byte as *const u8).cast(), 1) != 1
                        || libc::read(fd, (&mut byte as *mut u8).cast(), 1) != 1
                    {
                        return Err(io::Error::from_raw_os_error(libc::EPIPE));
                    }
                    Ok(())
                });
            }
            let status = cmd.status();
            drop(process_end);
            status
        });

        test_end.read_exact(&mut [0u8; 1]).unwrap();
        drop(guard);
        let reacquired = FileLock::try_lock(&path).unwrap().is_some();
        let _ = test_end.write_all(&[1]);
        assert!(other.join().unwrap().unwrap().success());
        assert!(reacquired, "FileLock::drop must unlock before closing even while a forked child has not exec'd");

        let _ = fs::remove_dir_all(&dir);
    }
}
