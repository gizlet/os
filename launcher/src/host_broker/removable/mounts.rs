//! Linux mount operations for the media worker and the still-privileged child.
//! No command lines or device nodes cross the app boundary.

use std::ffi::CString;
use std::fs::{self, File};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::ptr::null;

fn cpath(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)
}

fn check(rc: libc::c_int) -> io::Result<()> {
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Make only a new directory traversable even under the CLI's restrictive umask.
pub(super) fn directory(path: &Path) -> io::Result<()> {
    fs::create_dir(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
}

pub(super) fn propagation(path: &Path, flags: libc::c_ulong) -> io::Result<()> {
    let path = cpath(path)?;
    // SAFETY: the path is live, no data is used for propagation changes.
    check(unsafe { libc::mount(null(), path.as_ptr(), null(), flags, null()) })
}

/// Both the worker and its consumer can receive mounts, never publish upstream.
pub(super) fn isolate() -> io::Result<()> {
    // SAFETY: called in the dedicated worker or the single-threaded launcher child.
    check(unsafe { libc::unshare(libc::CLONE_NEWNS) })?;
    propagation(Path::new("/"), libc::MS_SLAVE | libc::MS_REC)
}

pub(super) fn tmpfs(path: &Path, mask: bool) -> io::Result<()> {
    let path = cpath(path)?;
    let flags = libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC;
    let options = if mask {
        c"mode=0000,size=4k"
    } else {
        c"mode=0755,size=1m"
    };
    // SAFETY: these are NUL-terminated paths and options for the kernel.
    check(unsafe {
        libc::mount(
            c"tmpfs".as_ptr(),
            path.as_ptr(),
            c"tmpfs".as_ptr(),
            flags,
            options.as_ptr().cast(),
        )
    })
}

pub(super) fn unmount(path: &Path, detach: bool) -> io::Result<()> {
    let path = cpath(path)?;
    let flags = libc::UMOUNT_NOFOLLOW | if detach { libc::MNT_DETACH } else { 0 };
    // SAFETY: the path stays live. A requested eject never uses lazy unmount.
    check(unsafe { libc::umount2(path.as_ptr(), flags) })
}

/// Pin the exact directory being exported. A replacement mount at the same path
/// or a nested mount over the exchange directory fails the mount ID check.
pub(super) fn open(path: &Path, expected: Option<u64>) -> io::Result<File> {
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(path)?;
    if let Some(id) = expected {
        let info = fs::read_to_string(format!("/proc/thread-self/fdinfo/{}", file.as_raw_fd()))?;
        if !info.lines().any(|l| {
            l.strip_prefix("mnt_id:")
                .and_then(|s| s.trim().parse().ok())
                == Some(id)
        }) {
            return Err(io::Error::from_raw_os_error(libc::ESTALE));
        }
    }
    Ok(file)
}

/// Pin a strict descendant of an already filtered export. In particular an
/// exFAT spelling alias must not cross a mask over TF1's apps or shared tree.
pub(super) fn asset(parent: &File, relative: &Path, directory: bool) -> io::Result<OwnedFd> {
    if relative.as_os_str().is_empty()
        || !relative
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
    {
        return Err(io::Error::other("invalid desktop asset path"));
    }
    let path = cpath(relative)?;
    // SAFETY: all fields in open_how are integer flags with zero defaults.
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (libc::O_CLOEXEC | libc::O_PATH) as u64;
    how.resolve = libc::RESOLVE_BENEATH | libc::RESOLVE_NO_SYMLINKS | libc::RESOLVE_NO_XDEV;
    // SAFETY: all pointers and the parent directory stay live for openat2.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            parent.as_raw_fd(),
            path.as_ptr(),
            &how,
            std::mem::size_of_val(&how),
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat2 succeeded and returned a new descriptor.
    let file = unsafe { File::from_raw_fd(fd as i32) };
    let meta = file.metadata()?;
    if (directory && !meta.is_dir()) || (!directory && !meta.is_file()) {
        return Err(io::Error::other("desktop asset type changed"));
    }
    clone_tree(&file, false)
}

/// A non-recursive bind. Set all flags on a detached clone *before* attaching
/// it to a shared parent. A bind followed by a remount could propagate a
/// writable mount, since the remount itself does not propagate.
pub(super) fn clone_tree(source: &File, writable: bool) -> io::Result<OwnedFd> {
    let empty = c"".as_ptr();
    // SAFETY: all descriptors and pointers live through the calls. The returned
    // mount descriptor is newly owned, and closing it discards any failed clone.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_open_tree,
            source.as_raw_fd(),
            empty,
            libc::OPEN_TREE_CLONE | libc::OPEN_TREE_CLOEXEC | libc::AT_EMPTY_PATH as u32,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let tree = unsafe { OwnedFd::from_raw_fd(fd as i32) };
    let attr = libc::mount_attr {
        attr_set: libc::MOUNT_ATTR_NOSUID
            | libc::MOUNT_ATTR_NODEV
            | libc::MOUNT_ATTR_NOEXEC
            | libc::MOUNT_ATTR_NOSYMFOLLOW
            | if writable { 0 } else { libc::MOUNT_ATTR_RDONLY },
        attr_clr: 0,
        propagation: libc::MS_PRIVATE as u64,
        userns_fd: 0,
    };
    check(unsafe {
        libc::syscall(
            libc::SYS_mount_setattr,
            tree.as_raw_fd(),
            empty,
            libc::AT_EMPTY_PATH,
            &attr,
            std::mem::size_of_val(&attr),
        ) as i32
    })?;
    Ok(tree)
}

pub(super) fn publish(tree: OwnedFd, target: &Path) -> io::Result<()> {
    let target = cpath(target)?;
    // SAFETY: an owned, detached mount and a live target path. Source and
    // target symlinks are never followed when attaching a clone.
    check(unsafe {
        libc::syscall(
            libc::SYS_move_mount,
            tree.as_raw_fd(),
            c"".as_ptr(),
            libc::AT_FDCWD,
            target.as_ptr(),
            libc::MOVE_MOUNT_F_EMPTY_PATH,
        ) as i32
    })
}
