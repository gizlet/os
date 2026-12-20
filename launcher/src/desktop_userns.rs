//! A private, pre-mapped user namespace for the desktop. No setuid binary,
//! arbitrary-PID mapping API, host root mapping or caller-selected ID ranges.
//! The application enters this namespace only for the Debian process tree.

pub(crate) const APP: &str = crate::handoff::XFCE_ID;
// Reserved in Gizlet OS for this app only. The same offset is applied to the
// UID/GID table of the distributed read-only SquashFS. It must stay stable.
const BASE: u32 = 1 << 20;
const LOGIN: u32 = 1000;
const COUNT: u32 = 1 << 16;

/// Preserve the ownership of Debian files across a boot-time ownership repair.
/// Only a previously assigned subordinate ID is preserved. Everything else is
/// brought back to the app user, including files copied from other installations.
pub(crate) fn owner(id: u32, app_uid: u32) -> u32 {
    if (BASE..BASE + COUNT).contains(&id) && id != BASE + LOGIN {
        id
    } else {
        app_uid
    }
}

#[cfg(any(target_os = "linux", test))]
fn map(uid: u32) -> String {
    format!(
        "0 {BASE} {LOGIN}\n{LOGIN} {uid} 1\n{} {} {}\n",
        LOGIN + 1,
        BASE + LOGIN + 1,
        COUNT - LOGIN - 1
    )
}

#[cfg(target_os = "linux")]
mod linux {
    use super::map;
    use crate::accounts::{Credentials, FIRST_UID, LAST_UID};
    use std::fs::{self, File};
    use std::io::{self, Read};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    /// Only called by --drop-privileges, while still single-threaded. Child is
    /// trusted CLI code, has already dropped to the assigned app credentials
    /// before unshare, and never executes any caller-provided file. The parent
    /// pins the namespace before reaping that exact child. Its owner (the app)
    /// can subsequently enter it. The parent never enters it.
    pub(crate) fn prepare(user: &Credentials) -> io::Result<File> {
        if !(FIRST_UID..=LAST_UID).contains(&user.uid)
            || user.uid != user.gid
            || user.capabilities.is_some()
            || std::env::var("GIZLET_XFCE_GUARD").as_deref() != Ok("1")
        {
            return Err(io::Error::other("desktop requires a protected app scope"));
        }
        let (mut parent, child) = UnixStream::pair()?;
        parent.set_read_timeout(Some(Duration::from_secs(3)))?;
        child.set_read_timeout(Some(Duration::from_secs(5)))?;
        // SAFETY: no app code runs in either branch, no shared address space.
        let pid = unsafe { libc::fork() };
        if pid < 0 {
            return Err(io::Error::last_os_error());
        }
        if pid == 0 {
            let mut byte = 0u8;
            // SAFETY: the socket endpoints belong to this process. All exits
            // here use _exit so the forked copy never runs Rust destructors.
            unsafe {
                libc::close(parent.as_raw_fd());
                if user.drop_now().is_err() || libc::unshare(libc::CLONE_NEWUSER) != 0 {
                    libc::_exit(1);
                }
                let fd = child.as_raw_fd();
                if libc::write(fd, b"U".as_ptr().cast(), 1) != 1 {
                    libc::_exit(1);
                }
                libc::read(fd, (&mut byte as *mut u8).cast(), 1);
                libc::_exit(0);
            }
        }
        drop(child);
        let result = (|| {
            let mut ready = [0];
            parent.read_exact(&mut ready)?;
            if ready != [b'U'] {
                return Err(io::Error::other("no desktop namespace"));
            }
            // The child cannot be recycled before waitpid. Both maps are
            // written by the OS, so _apt can set its dedicated uid AND groups.
            let ids = map(user.uid);
            fs::write(format!("/proc/{pid}/uid_map"), &ids)?;
            fs::write(format!("/proc/{pid}/gid_map"), ids)?;
            let ns = File::open(format!("/proc/{pid}/ns/user"))?;
            // Keep the descriptor away from stdin/out/err and shell internals.
            // SAFETY: ns remains live and the returned fd is uniquely owned.
            let fd = unsafe { libc::fcntl(ns.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 32) };
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(unsafe { File::from_raw_fd(fd) })
        })();
        drop(parent);
        let mut status = 0;
        // SAFETY: pid is the child forked above and status is writable.
        while unsafe { libc::waitpid(pid, &mut status, 0) } < 0 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
        let ns = result?;
        if !libc::WIFEXITED(status) || libc::WEXITSTATUS(status) != 0 {
            return Err(io::Error::other("desktop user namespace setup failed"));
        }
        Ok(ns)
    }
}

#[cfg(target_os = "linux")]
pub(crate) use linux::prepare;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn desktop_ids_never_include_a_host_service_or_other_app() {
        for uid in [crate::accounts::FIRST_UID, crate::accounts::LAST_UID] {
            let mut mapped = vec![];
            for row in map(uid).lines() {
                let v: Vec<u32> = row.split_whitespace().map(|n| n.parse().unwrap()).collect();
                assert_eq!(mapped.len() as u32, v[0]);
                mapped.extend(v[1]..v[1] + v[2]);
            }
            assert_eq!(mapped.len(), COUNT as usize);
            assert_eq!(mapped[0], BASE);
            assert_eq!(mapped[42], BASE + 42);
            assert_eq!(mapped[1000], uid);
            for (guest, &id) in mapped.iter().enumerate() {
                assert_eq!(
                    id,
                    if guest == LOGIN as usize {
                        uid
                    } else {
                        BASE + guest as u32
                    }
                );
                assert_eq!(owner(id, uid), id);
            }
            for id in [
                0,
                1000,
                65534,
                BASE - 1,
                BASE + LOGIN,
                BASE + COUNT,
                u32::MAX,
            ] {
                assert_eq!(owner(id, uid), uid);
            }
        }
    }
}
