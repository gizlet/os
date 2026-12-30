//! Only the broker knows the physical profile path. Hold directory descriptors
//! through each move so a writable component cannot redirect a privileged write.
use crate::{apps, files as at};
use gizlet_base::{users, profiles};
use std::ffi::{CString, OsStr};
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::os::fd::{AsRawFd, RawFd};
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
                if users::is_root()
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

/// Recursively copies a single entry strictly via validated directory file descriptors with
/// `O_NOFOLLOW` on every open, rejecting symlinks, FIFOs, sockets, and device nodes so an
/// unprivileged app racing its own save directory can never redirect a privileged copy.
fn copy_entry_at(from_fd: RawFd, src_name: &OsStr, to_fd: RawFd, dst_name: &OsStr) -> io::Result<()> {
    let src_stat = at::stat_at(from_fd, src_name)?;
    if src_stat.link {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "refusing to copy symbolic link across filesystems",
        ));
    }
    if src_stat.dir {
        let src_dir = File::from(at::open_at(
            from_fd,
            src_name,
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
        )?);
        let opened_stat = at::fstat(src_dir.as_raw_fd())?;
        if !opened_stat.dir {
            return Err(io::Error::new(ErrorKind::InvalidInput, "source is not a directory"));
        }
        at::mkdir_at(to_fd, dst_name)?;
        let dst_dir = File::from(at::open_at(
            to_fd,
            dst_name,
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
        )?);
        let names = at::names_raw(src_dir.as_raw_fd())?;
        if let Some((first, second)) =
            crate::storage_v2::find_case_collision(names.iter().map(|n| n.to_string_lossy()))
        {
            return Err(io::Error::new(
                ErrorKind::AlreadyExists,
                format!("case-insensitive filename collision: {second:?} conflicts with {first:?}"),
            ));
        }
        for child_name in names {
            copy_entry_at(src_dir.as_raw_fd(), &child_name, dst_dir.as_raw_fd(), &child_name)?;
        }
        dst_dir.sync_all()?;
        Ok(())
    } else if src_stat.file {
        let mut src_file = File::from(at::open_at(
            from_fd,
            src_name,
            libc::O_RDONLY | libc::O_NOFOLLOW,
        )?);
        let opened_stat = at::fstat(src_file.as_raw_fd())?;
        if !opened_stat.file || opened_stat.link {
            return Err(io::Error::new(ErrorKind::InvalidInput, "source is not a regular file"));
        }
        let mut dst_file = at::create_new_at(to_fd, dst_name)?;
        let copied = io::copy(&mut src_file, &mut dst_file)?;
        dst_file.sync_all()?;
        let dst_stat = at::fstat(dst_file.as_raw_fd())?;
        if dst_stat.size != copied {
            return Err(io::Error::other("copied file size mismatch"));
        }
        Ok(())
    } else {
        Err(io::Error::new(ErrorKind::InvalidInput, "unexpected entry type"))
    }
}

const SWAP_JOURNAL: &str = "swap.json";

#[derive(serde::Serialize, serde::Deserialize)]
struct SwapJournal {
    root: PathBuf,
    rel: String,
    backup: String,
    stage: String,
}

/// Allocates a compact, collision-free sibling temporary filename inside `dir` independent of
/// the destination basename so 255-byte filenames never hit `ENAMETOOLONG`.
fn unique_temp_name(dir: RawFd, tag: &str) -> io::Result<String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    for _ in 0..128 {
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = format!(".gz-{tag}-{pid}-{seq}-{nanos:x}");
        match at::stat_at(dir, &candidate) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(candidate),
            Ok(_) => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(ErrorKind::AlreadyExists, "cannot allocate unique temporary name"))
}

/// Restores any interrupted two-step replacement recorded in `holding/swap.json` (used when
/// replacing an existing entry on filesystems without `RENAME_EXCHANGE`, such as exFAT).
pub(super) fn recover_swap(holding: &Path) -> io::Result<()> {
    let swap_path = holding.join(SWAP_JOURNAL);
    let bytes = match fs::read(&swap_path) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let Ok(journal) = serde_json::from_slice::<SwapJournal>(&bytes) else {
        let _ = fs::remove_file(&swap_path);
        return Ok(());
    };
    let valid_tmp = |s: &str| !s.is_empty() && !s.contains(['/', '\\', '\0']) && s != "." && s != "..";
    if !valid_tmp(&journal.backup) || !valid_tmp(&journal.stage) {
        let _ = fs::remove_file(&swap_path);
        return Ok(());
    }
    match parent(&journal.root, &journal.rel, false) {
        Ok((target, name)) => {
            let fd = target.as_raw_fd();
            let has_name = at::stat_at(fd, name).is_ok();
            let has_backup = at::stat_at(fd, &journal.backup).is_ok();
            if !has_name && has_backup {
                at::rename_at(fd, &journal.backup, name)?;
            }
            let has_name_now = at::stat_at(fd, name).is_ok();
            if has_name_now {
                let _ = at::remove(fd, &journal.backup);
            }
            let _ = at::remove(fd, &journal.stage);
            let _ = target.sync_all();
            if has_name_now || !has_backup {
                let _ = fs::remove_file(&swap_path);
                if let Ok(h) = directory(holding) {
                    let _ = h.sync_all();
                }
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let _ = fs::remove_file(&swap_path);
        }
        Err(e) => return Err(e),
    }
    Ok(())
}

/// Moves `src_name` under validated directory fd `from` to `dst_name` under validated directory fd
/// `to` across filesystems (e.g. ext4 -> exFAT TF1) without ever reopening paths by name.
fn move_cross_device_at(from: &File, src_name: &str, to: &File, dst_name: &str) -> io::Result<()> {
    let stage_name = unique_temp_name(to.as_raw_fd(), "m")?;
    if let Err(e) = copy_entry_at(
        from.as_raw_fd(),
        OsStr::new(src_name),
        to.as_raw_fd(),
        OsStr::new(&stage_name),
    ) {
        let _ = at::remove(to.as_raw_fd(), &stage_name);
        return Err(e);
    }
    if let Err(e) = move_at(to, &stage_name, to, dst_name, false) {
        let _ = at::remove(to.as_raw_fd(), &stage_name);
        return Err(e);
    }
    at::remove(from.as_raw_fd(), src_name)?;
    from.sync_all()?;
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
                let (merge, leaf) = parent(shared, &import, true)?;
                move_cross_device_at(&from, name, &merge, leaf)?;
                Ok(Some(import))
            } else {
                move_cross_device_at(&from, name, &to, dest)?;
                Ok(None)
            }
        }
        Err(e) if matches!(e.kind(), ErrorKind::AlreadyExists | ErrorKind::DirectoryNotEmpty) => {
            child(&to, dest, false)?;
            let (merge, leaf) = parent(shared, &import, true)?;
            match move_at(&from, name, &merge, leaf, false) {
                Ok(()) => Ok(Some(import)),
                Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
                    move_cross_device_at(&from, name, &merge, leaf)?;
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
    if users::is_root() {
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
            // Same-filesystem rename when RENAME_EXCHANGE/RENAME_NOREPLACE is unsupported
            // (e.g. exFAT), falling back to descriptor-relative O_NOFOLLOW copy only on EXDEV.
            let stage_name = unique_temp_name(target.as_raw_fd(), "n")?;
            let backup_name = unique_temp_name(target.as_raw_fd(), "p")?;
            let c_next = CString::new("next")?;
            let c_stage = CString::new(stage_name.as_str())?;
            // SAFETY: both are open directory fds and valid NUL-terminated filenames.
            let renamed = unsafe {
                libc::renameat(from.as_raw_fd(), c_next.as_ptr(), target.as_raw_fd(), c_stage.as_ptr())
            };
            let copied_cross_device = if renamed == 0 {
                false
            } else {
                let rerr = io::Error::last_os_error();
                if rerr.raw_os_error() != Some(libc::EXDEV) {
                    return Err(rerr);
                }
                if let Err(err) = copy_entry_at(
                    from.as_raw_fd(),
                    OsStr::new("next"),
                    target.as_raw_fd(),
                    OsStr::new(&stage_name),
                ) {
                    let _ = at::remove(target.as_raw_fd(), &stage_name);
                    return Err(err);
                }
                true
            };
            let swap_path = holding.join(SWAP_JOURNAL);
            if exchange {
                let journal = SwapJournal {
                    root: root.to_path_buf(),
                    rel: rel.to_string(),
                    backup: backup_name.clone(),
                    stage: stage_name.clone(),
                };
                let bytes = serde_json::to_vec(&journal).map_err(io::Error::other)?;
                if let Err(err) = gizlet_base::write_atomic(&swap_path, &bytes).and_then(|()| from.sync_all()) {
                    let _ = fs::remove_file(&swap_path);
                    let _ = at::remove(target.as_raw_fd(), &stage_name);
                    return Err(err);
                }
                if let Err(err) = at::rename_at(target.as_raw_fd(), name, &backup_name) {
                    let _ = fs::remove_file(&swap_path);
                    let _ = at::remove(target.as_raw_fd(), &stage_name);
                    return Err(err);
                }
            } else if at::stat_at(target.as_raw_fd(), name).is_ok() {
                let _ = at::remove(target.as_raw_fd(), &stage_name);
                return Err(io::Error::from_raw_os_error(libc::EEXIST));
            }
            if let Err(err) = at::rename_at(target.as_raw_fd(), &stage_name, name) {
                let restored = !exchange || at::rename_at(target.as_raw_fd(), &backup_name, name).is_ok();
                let _ = at::remove(target.as_raw_fd(), &stage_name);
                if exchange && restored {
                    let _ = fs::remove_file(&swap_path);
                }
                return Err(err);
            }
            let _ = target.sync_all();
            if exchange {
                let _ = at::remove(target.as_raw_fd(), &backup_name);
                let _ = fs::remove_file(&swap_path);
            }
            if copied_cross_device {
                at::remove(from.as_raw_fd(), "next")?;
            }
            let _ = from.sync_all();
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
        if only.is_none_or(|v| v == id) && gizlet_base::names::is_valid_id(&id) && entry.file_type()?.is_dir() {
            out.push((id, apps::disk_size(&entry.path())));
        }
    }
    out.sort_by_key(|(_, bytes)| std::cmp::Reverse(*bytes));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn move_cross_device_at_rejects_symlinks_and_parent_swap_race() {
        let root = std::env::temp_dir().join(format!("gizlet-dl-xdev-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let src = root.join("src");
        let dst = root.join("dst");
        let secret_dir = root.join("private");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();
        fs::create_dir_all(&secret_dir).unwrap();
        fs::write(secret_dir.join("key.txt"), b"TOP-SECRET").unwrap();

        // 1. Nested symlink pointing outside to a private file must be rejected with zero leakage.
        fs::create_dir_all(src.join("book")).unwrap();
        fs::write(src.join("book/meta.txt"), b"ok").unwrap();
        symlink(secret_dir.join("key.txt"), src.join("book/leak.txt")).unwrap();
        let from_fd = directory(&src).unwrap();
        let to_fd = directory(&dst).unwrap();
        let err = move_cross_device_at(&from_fd, "book", &to_fd, "book").unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidInput, "nested symlink must fail: {err}");
        assert!(!dst.join("book").exists(), "failed copy must not commit destination");
        assert!(src.join("book/meta.txt").is_file(), "source stays intact on rejection");

        // 2. Top-level symlink replacing leaf entry must be rejected.
        symlink(&secret_dir, src.join("evil-dir")).unwrap();
        let err2 = move_cross_device_at(&from_fd, "evil-dir", &to_fd, "evil-dir").unwrap_err();
        assert_eq!(err2.kind(), ErrorKind::InvalidInput, "leaf symlink must fail: {err2}");
        assert!(!dst.join("evil-dir").exists());

        // 3. Adversarial parent-swap race: open `from` fd on `src/sub`, then rename `src/sub`
        //    away and plant a symlink `src/sub -> private` BEFORE calling `move_cross_device_at`.
        //    Because `move_cross_device_at` operates strictly on the validated `from` fd, it
        //    copies only the original inode's regular file and NEVER reads `private/key.txt`!
        let real_sub = src.join("sub");
        fs::create_dir_all(&real_sub).unwrap();
        fs::write(real_sub.join("item.txt"), b"LEGIT").unwrap();
        let sub_fd = directory(&real_sub).unwrap();
        fs::rename(&real_sub, src.join("sub-moved")).unwrap();
        symlink(&secret_dir, &real_sub).unwrap();

        move_cross_device_at(&sub_fd, "item.txt", &to_fd, "item.txt").unwrap();
        assert_eq!(fs::read(dst.join("item.txt")).unwrap(), b"LEGIT");
        assert!(!dst.join("key.txt").exists());
        assert!(!src.join("sub-moved/item.txt").exists(), "original source file removed via fd");
        assert!(secret_dir.join("key.txt").is_file(), "private secret untouched");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn recover_swap_restores_interrupted_replacement_and_supports_long_names() {
        let root = std::env::temp_dir().join(format!("gizlet-swap-recover-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let shared = root.join("shared");
        let holding = root.join("promoting");
        fs::create_dir_all(&shared).unwrap();
        fs::create_dir_all(&holding).unwrap();

        // 1. Crash between rename(name -> backup) and rename(stage -> name): restores original!
        fs::create_dir_all(shared.join(".gz-p-1")).unwrap();
        fs::write(shared.join(".gz-p-1/data.bin"), b"OLD").unwrap();
        fs::create_dir_all(shared.join(".gz-n-1")).unwrap();
        fs::write(shared.join(".gz-n-1/data.bin"), b"NEW").unwrap();
        let j = SwapJournal {
            root: shared.clone(),
            rel: "book".into(),
            backup: ".gz-p-1".into(),
            stage: ".gz-n-1".into(),
        };
        fs::write(holding.join(SWAP_JOURNAL), serde_json::to_vec(&j).unwrap()).unwrap();
        recover_swap(&holding).unwrap();
        assert_eq!(fs::read(shared.join("book/data.bin")).unwrap(), b"OLD");
        assert!(!shared.join(".gz-p-1").exists());
        assert!(!shared.join(".gz-n-1").exists());
        assert!(!holding.join(SWAP_JOURNAL).exists());

        // 2. Crash after rename(stage -> name) before deleting backup: keeps new and removes backup!
        fs::write(shared.join("book/data.bin"), b"NEW2").unwrap();
        fs::create_dir_all(shared.join(".gz-p-2")).unwrap();
        fs::write(shared.join(".gz-p-2/data.bin"), b"OLD2").unwrap();
        let j2 = SwapJournal {
            root: shared.clone(),
            rel: "book".into(),
            backup: ".gz-p-2".into(),
            stage: ".gz-n-2".into(),
        };
        fs::write(holding.join(SWAP_JOURNAL), serde_json::to_vec(&j2).unwrap()).unwrap();
        recover_swap(&holding).unwrap();
        assert_eq!(fs::read(shared.join("book/data.bin")).unwrap(), b"NEW2");
        assert!(!shared.join(".gz-p-2").exists());
        assert!(!holding.join(SWAP_JOURNAL).exists());

        // 3. 250-byte destination filename does not hit ENAMETOOLONG.
        let long_name = "x".repeat(250);
        let src = root.join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("in.bin"), b"LONG").unwrap();
        let from_fd = directory(&src).unwrap();
        let to_fd = directory(&shared).unwrap();
        move_cross_device_at(&from_fd, "in.bin", &to_fd, &long_name).unwrap();
        assert_eq!(fs::read(shared.join(&long_name)).unwrap(), b"LONG");

        let _ = fs::remove_dir_all(&root);
    }
}
