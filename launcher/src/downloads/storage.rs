//! Only the broker knows the physical profile path. Hold directory descriptors
//! through each move so a writable component cannot redirect a privileged write.
use crate::{accounts, apps, profiles, remote::fs as at};
use std::ffi::CString;
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

pub(super) fn relative(name: &str) -> bool {
    name.len() <= 3072
        && name.split('/').count() <= 64
        && !name.contains(['\\', '\0'])
        && name.split('/').all(|p| !matches!(p, "" | "." | "..") && p.len() <= 255)
}

fn directory(path: &Path) -> io::Result<File> {
    File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
}

fn child(dir: &File, name: &str, create: bool) -> io::Result<File> {
    let open = || at::open_at(dir.as_raw_fd(), name, libc::O_DIRECTORY | libc::O_NOFOLLOW).map(File::from);
    match open() {
        Err(e) if create && e.kind() == ErrorKind::NotFound => {
            let c = CString::new(name)?;
            let made = unsafe { libc::mkdirat(dir.as_raw_fd(), c.as_ptr(), 0o700) } == 0;
            if !made {
                let e = io::Error::last_os_error();
                if e.kind() != ErrorKind::AlreadyExists {
                    return Err(e);
                }
            }
            let next = open()?;
            if made {
                let owner = dir.metadata()?;
                // Only change a newly created, still root-owned directory (ignore exFAT EPERM/EINVAL).
                if accounts::is_root()
                    && next.metadata()?.uid() == 0
                    && unsafe { libc::fchown(next.as_raw_fd(), owner.uid(), owner.gid()) } != 0
                {
                    let err = io::Error::last_os_error();
                    if !matches!(err.raw_os_error(), Some(libc::EPERM | libc::EOPNOTSUPP | libc::EINVAL)) {
                        return Err(err);
                    }
                }
                let _ = dir.sync_all();
            }
            Ok(next)
        }
        other => other,
    }
}

fn parent<'a>(root: &Path, path: &'a str, create: bool) -> io::Result<(File, &'a str)> {
    if !relative(path) {
        return Err(io::Error::other("invalid relative path"));
    }
    let mut dir = directory(root)?;
    let mut components = path.split('/');
    let leaf = components.next_back().unwrap();
    for name in components {
        dir = child(&dir, name, create)?;
    }
    Ok((dir, leaf))
}

// Both ends are on /data. A directory update exchanges even nonempty trees.
fn move_at(from: &File, old: &str, to: &File, new: &str, exchange: bool) -> io::Result<()> {
    let old = CString::new(old)?;
    let new = CString::new(new)?;
    let (a, b) = (from.as_raw_fd(), to.as_raw_fd());
    #[cfg(target_os = "linux")]
    let rc = unsafe {
        libc::renameat2(
            a,
            old.as_ptr(),
            b,
            new.as_ptr(),
            if exchange {
                libc::RENAME_EXCHANGE
            } else {
                libc::RENAME_NOREPLACE
            },
        )
    };
    #[cfg(target_os = "macos")]
    let rc = unsafe {
        libc::renameatx_np(
            a,
            old.as_ptr(),
            b,
            new.as_ptr(),
            if exchange { libc::RENAME_SWAP } else { libc::RENAME_EXCL },
        )
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let rc = {
        let _ = (a, b, old, new, exchange);
        return Err(io::Error::other("atomic rename unavailable"));
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    to.sync_all()?;
    from.sync_all()
}

pub(super) fn save(prefix: &Path, profile: &str, id: &str) -> PathBuf {
    prefix.join("profiles").join(profile).join("apps").join(id)
}

pub(super) fn migrate(library: &apps::Library, id: &str, path: &str) -> Result<Option<String>, String> {
    let profile = profiles::Profiles::new(library.prefix().into()).current_id()?;
    let shared = library.shared_rw(id);
    let source = save(library.prefix(), &profile, id);
    migrate_into(&source, &shared, &profile, path).map_err(|e| e.to_string())
}

fn copy_entry_verified(src: &Path, dst: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(src)?;
    if meta.is_dir() {
        crate::storage_v2::copy_dir_verified(src, dst)?;
        Ok(())
    } else if meta.is_file() {
        crate::storage_v2::copy_file_with_mode(src, dst, &meta)
    } else {
        Err(io::Error::other("unexpected entry type"))
    }
}

fn move_cross_device_dir(src_root: &Path, src_rel: &str, dst_root: &Path, dst_rel: &str) -> io::Result<()> {
    let src_path = src_root.join(src_rel);
    let dst_path = dst_root.join(dst_rel);
    let Some(dst_parent) = dst_path.parent() else {
        return Err(io::Error::other("missing destination parent"));
    };
    fs::create_dir_all(dst_parent)?;
    let leaf = dst_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| io::Error::other("invalid destination leaf"))?;
    let staged = dst_parent.join(format!(".gizlet-mig-{leaf}-{}", std::process::id()));
    discard(&staged)?;
    if let Err(e) = copy_entry_verified(&src_path, &staged) {
        let _ = discard(&staged);
        return Err(e);
    }
    if let Err(e) = fs::rename(&staged, &dst_path) {
        let _ = discard(&staged);
        return Err(e);
    }
    let _ = crate::sync_dir(dst_parent);
    discard(&src_path)?;
    Ok(())
}

fn migrate_into(source: &Path, shared: &Path, profile: &str, path: &str) -> io::Result<Option<String>> {
    if !relative(path) || !profiles::is_valid_id(profile) {
        return Err(io::Error::other("invalid migration path"));
    }
    let import = format!(".gizlet-import/{profile}/{path}");
    let existing = |root: &Path, rel: &str| -> io::Result<bool> {
        match parent(root, rel, false).and_then(|(d, name)| child(&d, name, false)) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    };
    if existing(shared, &import)? {
        return Ok(Some(import));
    }
    if !existing(source, path)? {
        return Ok(None);
    }
    let (from, name) = parent(source, path, false)?;
    let (to, dest) = parent(shared, path, true)?;
    match move_at(&from, name, &to, dest, false) {
        Ok(()) => Ok(None),
        Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
            if existing(shared, path)? {
                move_cross_device_dir(source, path, shared, &import)?;
                Ok(Some(import))
            } else {
                move_cross_device_dir(source, path, shared, path)?;
                Ok(None)
            }
        }
        Err(e) if matches!(e.kind(), ErrorKind::AlreadyExists | ErrorKind::DirectoryNotEmpty) => {
            child(&to, dest, false)?;
            let (merge, leaf) = parent(shared, &import, true)?;
            match move_at(&from, name, &merge, leaf, false) {
                Ok(()) => Ok(Some(import)),
                Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
                    move_cross_device_dir(source, path, shared, &import)?;
                    Ok(Some(import))
                }
                Err(e) => Err(e),
            }
        }
        Err(e) => Err(e),
    }
}

/// The staged tree is private to the worker until the last rename. Never run
/// this on the exchanged tree, whose contents may be controlled by an app.
fn prepare(path: &Path, owner: &fs::Metadata) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.is_dir() {
        for entry in fs::read_dir(path)? {
            prepare(&entry?.path(), owner)?;
        }
    } else if !meta.is_file() || meta.nlink() != 1 {
        return Err(io::Error::other("unexpected staged entry"));
    }
    if accounts::is_root() {
        if let Err(e) = std::os::unix::fs::lchown(path, Some(owner.uid()), Some(owner.gid())) {
            if !matches!(e.raw_os_error(), Some(libc::EPERM | libc::EOPNOTSUPP | libc::EINVAL)) {
                return Err(e);
            }
        }
    }
    if let Err(e) = fs::set_permissions(path, fs::Permissions::from_mode(if meta.is_dir() { 0o700 } else { 0o600 })) {
        if !matches!(e.raw_os_error(), Some(libc::EPERM | libc::EOPNOTSUPP | libc::EINVAL)) {
            return Err(e);
        }
    }
    File::open(path)?.sync_all()
}

pub(super) fn discard(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Ok(m) if m.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(e) => Err(e),
    }
}

pub(super) fn commit(root: &Path, holding: &Path, source: &Path, dest: &Path) -> io::Result<()> {
    let rel = dest.to_str().ok_or_else(|| io::Error::other("invalid target"))?;
    let (target, name) = parent(root, rel, true)?;
    let owner = directory(root)?.metadata()?;
    let kind = fs::symlink_metadata(source)?.is_dir();
    let exchange = match at::stat_at(target.as_raw_fd(), name) {
        Ok(m) if (kind && m.dir) || (!kind && m.file) => true,
        Ok(_) => return Err(io::Error::other("invalid destination type")),
        Err(e) if e.kind() == ErrorKind::NotFound => false,
        Err(e) => return Err(e),
    };
    prepare(source, &owner)?;
    let temporary = holding.join("next");
    discard(&temporary)?;
    fs::rename(source, &temporary)?;
    let from = directory(holding)?;
    from.sync_all()?;
    match move_at(&from, "next", &target, name, exchange) {
        Ok(()) => {
            if exchange {
                discard(&temporary)?;
            }
            Ok(())
        }
        Err(e)
            if matches!(
                e.raw_os_error(),
                Some(libc::EXDEV | libc::EINVAL | libc::EOPNOTSUPP | libc::ENOSYS)
            ) =>
        {
            // Cross-device (ext4 -> exFAT TF1) or filesystem without RENAME_EXCHANGE:
            // stage onto destination filesystem, swap atomically, then delete backup + source.
            let dst_full = root.join(rel);
            let dst_parent = dst_full
                .parent()
                .ok_or_else(|| io::Error::other("missing destination parent"))?;
            let staged = dst_parent.join(format!(".gizlet-next-{name}-{}", std::process::id()));
            let backup = dst_parent.join(format!(".gizlet-prev-{name}-{}", std::process::id()));
            discard(&staged)?;
            discard(&backup)?;
            copy_entry_verified(&temporary, &staged)?;
            if exchange {
                fs::rename(&dst_full, &backup)?;
            }
            if let Err(err) = fs::rename(&staged, &dst_full) {
                if exchange {
                    let _ = fs::rename(&backup, &dst_full);
                }
                let _ = discard(&staged);
                return Err(err);
            }
            let _ = crate::sync_dir(dst_parent);
            if exchange {
                let _ = discard(&backup);
            }
            discard(&temporary)?;
            Ok(())
        }
        Err(e) => Err(e),
    }
}

pub fn usage(library: &apps::Library, only: Option<&str>) -> io::Result<Vec<(String, u64)>> {
    let root = library.shared_root_rw();
    let mut out = Vec::new();
    if !root.try_exists()? {
        return Ok(out);
    }
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let id = entry.file_name().to_string_lossy().into_owned();
        if only.is_none_or(|v| v == id) && apps::is_valid_id(&id) && entry.file_type()?.is_dir() {
            out.push((id, apps::disk_size(&entry.path())));
        }
    }
    out.sort_by_key(|(_, bytes)| std::cmp::Reverse(*bytes));
    Ok(out)
}
