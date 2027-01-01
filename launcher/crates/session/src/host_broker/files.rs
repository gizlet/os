//! What the host proxy does with files: the removable volumes of `fs.external`, the saves of
//! `saves.manage` and the package files of `packages.manage`.
//!
//! A path an app gives is relative to where it starts (a volume's root, the profile's home), with
//! no empty, `.` or `..` component. Every component is opened from the one before without following
//! a symbolic link (`O_NOFOLLOW`), and must be on the same filesystem, so no path leaves its volume
//! or home, whatever an app put there. Walking a tree never follows a link either: links are left
//! out of copies and archives, and deleting removes the link itself (`gizlet_packages::files::remove`).

use super::{code, Backend, Ctx, Error, Volume};
use crate::confirm::{Action, HostAnswer, InstallRequest};
use gizlet_packages::files::{self as rfs, FsError, FsKind};
use serde_json::{json, Value};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// What a saves backup may hold for a restore to take it: its entries, folders as well as files,
/// and the bytes they unpack to. Making one holds to them too, so every backup made restores.
#[derive(Clone, Copy, Debug)]
struct Limits {
    entries: usize,
    bytes: u64,
}

const RESTORE: Limits = Limits { entries: 100_000, bytes: 4 << 30 };

#[cfg(not(test))]
fn limits() -> Limits {
    RESTORE
}

#[cfg(test)]
thread_local! {
    static TEST_LIMITS: std::cell::Cell<Limits> = const { std::cell::Cell::new(RESTORE) };
}

#[cfg(test)]
fn limits() -> Limits {
    TEST_LIMITS.with(std::cell::Cell::get)
}

/// For a test, on its thread until dropped: backups hold at most `entries` entries and `bytes` bytes.
#[cfg(test)]
pub(super) fn limit_backups(entries: usize, bytes: u64) -> BackupLimits {
    let before = limits();
    TEST_LIMITS.with(|limits| limits.set(Limits { entries, bytes }));
    BackupLimits(before)
}

#[cfg(test)]
pub(super) struct BackupLimits(Limits);

#[cfg(test)]
impl Drop for BackupLimits {
    fn drop(&mut self) {
        TEST_LIMITS.with(|limits| limits.set(self.0));
    }
}

/// How much of [`Limits`] a backup being written holds so far.
#[derive(Default)]
struct Taken {
    entries: usize,
    bytes: u64,
}

impl Taken {
    /// Counts one more entry of `bytes`, or says the backup would hold more than a restore takes.
    fn take(&mut self, bytes: u64) -> io::Result<()> {
        let limits = limits();
        self.entries += 1;
        self.bytes = self.bytes.saturating_add(bytes);
        if self.entries > limits.entries {
            return Err(io::Error::new(io::ErrorKind::FileTooLarge, "the saves hold more than 100,000 files and folders, more than a backup may"));
        }
        if self.bytes > limits.bytes {
            return Err(io::Error::new(io::ErrorKind::FileTooLarge, "the saves hold more than 4 GiB, more than a backup may"));
        }
        Ok(())
    }
}

fn fs_error(error: FsError) -> Error {
    let message = error.message().to_string();
    match error {
        FsError::NotFound(_) => Error::not_found(message),
        FsError::Exists(_) | FsError::Name(_) | FsError::Invalid(_) => Error::invalid(message),
        FsError::Space(_) => Error::new(code::SPACE_EXHAUSTED, message),
        FsError::TooLarge(_) => Error::new(code::TOO_LARGE, message),
        FsError::Forbidden(_) | FsError::Io(_) => Error::io(message),
    }
}

fn io_error(error: io::Error, what: &str) -> Error {
    match error.raw_os_error() {
        Some(libc::ELOOP) => Error::invalid(format!("{what} is a symbolic link, which is not followed")),
        Some(libc::ENOTDIR) => Error::invalid(format!("{what} is not a folder")),
        Some(libc::EXDEV) => Error::invalid(format!("{what} is on another filesystem")),
        _ => fs_error(FsError::from_io(error, what)),
    }
}

/// The components of `path`, relative to where it starts: empty for the start itself.
pub fn parts(path: &str) -> Result<Vec<String>, Error> {
    if path.starts_with('/') {
        return Err(Error::invalid(format!("{path:?}: paths are relative to the volume or folder")));
    }
    rfs::split(&format!("/{path}")).map_err(fs_error)
}

/// A folder opened as the start of a walk, and its filesystem.
pub struct Start {
    fd: OwnedFd,
    dev: u64,
}

impl Start {
    /// The folder at the absolute `path`, itself not a link.
    pub fn open(path: &Path) -> Result<Start, Error> {
        let what = path.display().to_string();
        let fd = rfs::open_at(libc::AT_FDCWD, path, libc::O_DIRECTORY | libc::O_NOFOLLOW).map_err(|e| io_error(e, &what))?;
        let dev = rfs::fstat(fd.as_raw_fd()).map_err(|e| io_error(e, &what))?.dev;
        Ok(Start { fd, dev })
    }

    /// The folder at `parts` below it: each component a real folder on the same filesystem.
    pub fn dir(&self, parts: &[String]) -> Result<OwnedFd, Error> {
        let mut dir = rfs::open_at(self.fd.as_raw_fd(), ".", libc::O_DIRECTORY).map_err(|e| io_error(e, "."))?;
        for (n, part) in parts.iter().enumerate() {
            let what = rfs::shown(&parts[..=n]);
            let next = rfs::open_at(dir.as_raw_fd(), part, libc::O_DIRECTORY | libc::O_NOFOLLOW).map_err(|e| io_error(e, &what))?;
            if rfs::fstat(next.as_raw_fd()).map_err(|e| io_error(e, &what))?.dev != self.dev {
                return Err(Error::invalid(format!("{what} is another filesystem mounted there")));
            }
            dir = next;
        }
        Ok(dir)
    }

    /// The folder holding the last of `parts`, and that name.
    pub fn parent<'a>(&self, parts: &'a [String]) -> Result<(OwnedFd, &'a str), Error> {
        let (name, folder) = parts.split_last().ok_or_else(|| Error::invalid("the volume or folder itself cannot be changed"))?;
        Ok((self.dir(folder)?, name.as_str()))
    }

    /// The regular file at `parts`, opened for reading without following a link.
    pub fn file(&self, parts: &[String]) -> Result<(File, rfs::Stat), Error> {
        let (dir, name) = self.parent(parts)?;
        let what = rfs::shown(parts);
        let fd = rfs::open_at(dir.as_raw_fd(), name, libc::O_NOFOLLOW | libc::O_NONBLOCK).map_err(|e| io_error(e, &what))?;
        let stat = rfs::fstat(fd.as_raw_fd()).map_err(|e| io_error(e, &what))?;
        if !stat.file {
            return Err(Error::invalid(format!("{what} is not a regular file")));
        }
        Ok((File::from(fd), stat))
    }
}

fn volume<'a>(volumes: &'a [Volume], id: &str) -> Result<&'a Volume, Error> {
    volumes.iter().find(|v| v.id == id).ok_or_else(|| Error::not_found(format!("no volume {id:?} is mounted")))
}

fn space(fd: RawFd) -> Option<rfs::Space> {
    rfs::space_of(fd).ok()
}

/// The volumes as `fs.external.volumes` lists them.
pub fn volumes(volumes: &[Volume]) -> Vec<Value> {
    volumes
        .iter()
        .filter_map(|volume| {
            let start = Start::open(&volume.mount).ok()?;
            let info = space(start.fd.as_raw_fd());
            let read_only = if volume.read_only {
                true
            } else if let Some(rw) = volume.rw_mount.as_deref() {
                Start::open(rw)
                    .ok()
                    .and_then(|s| space(s.fd.as_raw_fd()))
                    .is_none_or(|s| s.read_only)
            } else {
                info.is_some_and(|s| s.read_only)
            };
            Some(json!({
                "id": volume.id,
                "mount": volume.mount,
                "fs": info.map(|s| s.kind.label().to_lowercase()),
                "total_bytes": info.map(|s| s.total),
                "free_bytes": info.map(|s| s.free),
                "read_only": read_only,
            }))
        })
        .collect()
}

/// An item as `fs.external.ls` and `stat` show it: a link is shown as a link, never followed.
fn entry(dir: RawFd, name: &str) -> Option<Value> {
    let stat = rfs::stat_at(dir, name).ok()?;
    let kind = if stat.dir {
        "dir"
    } else if stat.file {
        "file"
    } else if stat.link {
        "link"
    } else {
        "special"
    };
    Some(json!({
        "name": name,
        "kind": kind,
        "size": stat.file.then_some(stat.size),
        "modified": rfs::rfc3339(stat.modified),
    }))
}

pub fn ls(volumes: &[Volume], id: &str, path: &str) -> Result<Value, Error> {
    let start = Start::open(&volume(volumes, id)?.mount)?;
    let dir = start.dir(&parts(path)?)?;
    let mut entries: Vec<Value> = rfs::names(dir.as_raw_fd())
        .map_err(|e| io_error(e, path))?
        .into_iter()
        .filter(|name| !name.ends_with(rfs::PART_SUFFIX))
        .filter_map(|name| entry(dir.as_raw_fd(), &name))
        .collect();
    entries.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    Ok(json!({ "entries": entries }))
}

pub fn stat(volumes: &[Volume], id: &str, path: &str) -> Result<Value, Error> {
    let start = Start::open(&volume(volumes, id)?.mount)?;
    let parts = parts(path)?;
    if parts.is_empty() {
        return Ok(json!({ "entry": { "name": "", "kind": "dir", "size": null } }));
    }
    let (dir, name) = start.parent(&parts)?;
    let entry = entry(dir.as_raw_fd(), name).ok_or_else(|| Error::not_found(format!("{} does not exist", rfs::shown(&parts))))?;
    Ok(json!({ "entry": entry }))
}

fn protected_message(vol: &Volume, name: &str) -> String {
    let normalized = name.trim_end_matches(|c: char| c == '.' || c.is_whitespace());
    if normalized.eq_ignore_ascii_case(gizlet_packages::storage_v2::TF1_APPS_DIR) {
        format!("{name}/ on volume {} is protected; manage apps through packages.manage", vol.id)
    } else {
        format!("{name}/ on volume {} is protected", vol.id)
    }
}

fn reject_protected(vol: &Volume, parts: &[String]) -> Result<(), Error> {
    if vol.is_protected_path(parts) {
        let top = parts.first().map(String::as_str).unwrap_or("");
        return Err(Error::new(code::PERMISSION_DENIED, protected_message(vol, top)));
    }
    Ok(())
}

fn reject_protected_in(vol: &Volume, root_fd: RawFd, parts: &[String]) -> Result<(), Error> {
    reject_protected(vol, parts)?;
    if vol.protected_dirs.is_empty() {
        return Ok(());
    }
    let Some(first) = parts.first() else {
        return Ok(());
    };
    // Defense in depth against any filesystem-level alias (exFAT trailing dots, Unicode
    // upcase-table folding, or short names) that resolves to the same directory inode.
    if let Ok(target) = rfs::stat_at(root_fd, first) {
        for protected in &vol.protected_dirs {
            if let Ok(prot) = rfs::stat_at(root_fd, protected) {
                if (target.dev, target.ino) == (prot.dev, prot.ino) {
                    return Err(Error::new(code::PERMISSION_DENIED, protected_message(vol, protected)));
                }
            }
        }
    }
    Ok(())
}

fn is_read_only(vol: &Volume, fd: RawFd) -> bool {
    vol.read_only || space(fd).is_some_and(|s| s.read_only)
}

fn reject_read_only(vol: &Volume, fd: RawFd, what: &str) -> Result<(), Error> {
    if is_read_only(vol, fd) {
        return Err(io_error(io::Error::from_raw_os_error(libc::EROFS), what));
    }
    Ok(())
}

pub fn mkdir(volumes: &[Volume], id: &str, path: &str) -> Result<(), Error> {
    let vol = volume(volumes, id)?;
    let parts = parts(path)?;
    reject_protected(vol, &parts)?;
    let start = Start::open(vol.write_mount())?;
    reject_protected_in(vol, start.fd.as_raw_fd(), &parts)?;
    let (dir, name) = start.parent(&parts)?;
    let what = rfs::shown(&parts);
    reject_read_only(vol, dir.as_raw_fd(), &what)?;
    let kind = space(dir.as_raw_fd()).map_or(FsKind::Other, |s| s.kind);
    rfs::check_name(kind, name).map_err(fs_error)?;
    if rfs::stat_at(dir.as_raw_fd(), name).is_ok() {
        return Err(Error::invalid(format!("{} already exists", rfs::shown(&parts))));
    }
    if vol.id == "home" {
        rfs::require_space(dir.as_raw_fd(), 1, rfs::DATA_RESERVE).map_err(|e| io_error(e, &what))?;
    }
    rfs::mkdir_at(dir.as_raw_fd(), name).map_err(|e| io_error(e, &what))?;
    let made = rfs::open_at(dir.as_raw_fd(), name, libc::O_DIRECTORY | libc::O_NOFOLLOW).map_err(|e| io_error(e, &what))?;
    apply_volume_mode(made.as_raw_fd(), vol.id == "home", true, false).map_err(|e| io_error(e, &what))
}

/// The bytes and files below `dir`, links and other filesystems left out.
fn tree_size(dir: RawFd, dev: u64, depth: usize) -> io::Result<(u64, u64, u64)> {
    let (mut bytes, mut files, mut largest) = (0, 0, 0);
    if depth > 64 {
        return Ok((bytes, files, largest));
    }
    for name in rfs::names_raw(dir)? {
        let Ok(stat) = rfs::stat_at(dir, &name) else { continue };
        if stat.file {
            bytes += stat.size;
            files += 1;
            largest = largest.max(stat.size);
        } else if stat.dir && stat.dev == dev {
            let sub = rfs::open_at(dir, &name, libc::O_DIRECTORY | libc::O_NOFOLLOW)?;
            let (b, f, l) = tree_size(sub.as_raw_fd(), dev, depth + 1)?;
            bytes += b;
            files += f;
            largest = largest.max(l);
        }
    }
    Ok((bytes, files, largest))
}

/// Copies the regular file `name` in `from` to `to_name` in `to`, made anew: on removable volumes
/// a program stays one (0755) and any other file is 0644; in `home`, files are 0640 (never
/// executable) and owned by `1000:1000` on Gizlet OS.
#[cfg(test)]
fn copy_file(from: RawFd, name: &OsStr, to: RawFd, to_name: &OsStr, reserve: Option<u64>) -> io::Result<()> {
    let source = rfs::open_at(from, name, libc::O_NOFOLLOW | libc::O_NONBLOCK)?;
    let mut source = File::from(source);
    let _ = copy_open_file(&mut source, to, to_name, reserve, false)?;
    Ok(())
}

/// Copies an already-opened regular file `source` to `to_name` in `to`, returning its `Stat`
/// before the copy, whether its size or modification time changed while streaming, and (when
/// `hash` is true) the SHA-256 digest of the copied bytes.
fn copy_open_file(
    source: &mut File,
    to: RawFd,
    to_name: &OsStr,
    reserve: Option<u64>,
    hash: bool,
) -> io::Result<(rfs::Stat, bool, Option<[u8; 32]>)> {
    let before = rfs::fstat(source.as_raw_fd())?;
    if !before.file {
        return Err(io::Error::other("expected a regular file"));
    }
    if let Some(bytes) = reserve {
        rfs::require_space(to, before.size.max(1), bytes)?;
    }
    let mut dest = rfs::create_private_new_at(to, to_name)?;
    let copied = (|| {
        let digest = if let Some(bytes) = reserve {
            let mut writer = rfs::ReservedWriter::new(&dest, bytes);
            let digest = if hash {
                Some(rfs::copy_with_sha256(source, &mut writer)?)
            } else {
                io::copy(source, &mut writer)?;
                None
            };
            writer.flush()?;
            digest
        } else if hash {
            Some(rfs::copy_with_sha256(source, &mut dest)?)
        } else {
            io::copy(source, &mut dest)?;
            None
        };
        apply_volume_mode(dest.as_raw_fd(), reserve.is_some(), false, before.mode & 0o111 != 0)?;
        dest.sync_all()?;
        Ok(digest)
    })();
    let digest = match copied {
        Ok(digest) => digest,
        Err(error) => {
            drop(dest);
            let _ = rfs::unlink_at(to, to_name, false);
            return Err(error);
        }
    };
    let after = rfs::fstat(source.as_raw_fd())?;
    let changed = after.size != before.size || after.modified != before.modified;
    Ok((before, changed, digest))
}

/// The home volume is on ext4. Changes there must succeed, whereas removable
/// FAT and exFAT cards always use the permissions from their mount options.
fn apply_volume_mode(fd: RawFd, is_home: bool, dir: bool, executable: bool) -> io::Result<()> {
    if is_home {
        return rfs::home_permissions(fd, dir);
    }
    unsafe { libc::fchmod(fd, if dir || executable { 0o755 } else { 0o644 }) };
    Ok(())
}

/// Entries copied from a source directory during a cross-volume `move`, used to verify and prune
/// only what was actually copied without deleting concurrently added or replaced source entries.
#[derive(Debug)]
enum CopiedEntry {
    File { name: OsString, stat: rfs::Stat, changed: bool, sha256: Option<[u8; 32]> },
    Dir { name: OsString, stat: rfs::Stat, children: Vec<CopiedEntry> },
}

/// Copies the folder `from` into the new folder `to_name` in `to`. When `strict` is false (a
/// copy), links and other filesystems are left out. When `strict` is true (a cross-volume move),
/// unsupported entries or nested mountpoints fail the transfer so nothing is silently deleted, and
/// copied entries are recorded for verified source pruning (with SHA-256 digests when `hash` is
/// true for filesystems without persistent inodes such as FAT32/exFAT). Names are kept as they
/// are, UTF-8 or not, so nothing in it is left behind.
fn copy_tree(
    from: RawFd,
    dev: u64,
    to: RawFd,
    to_name: &OsStr,
    reserve: Option<u64>,
    strict: bool,
    hash: bool,
    depth: usize,
) -> io::Result<Vec<CopiedEntry>> {
    if depth > 64 {
        return Err(io::Error::other("folders nested too deep"));
    }
    if let Some(bytes) = reserve {
        rfs::require_space(to, 1, bytes)?;
    }
    rfs::mkdir_at(to, to_name)?;
    let made = rfs::open_at(to, to_name, libc::O_DIRECTORY | libc::O_NOFOLLOW)?;
    apply_volume_mode(made.as_raw_fd(), reserve.is_some(), true, false)?;
    let mut copied = Vec::new();
    for name in rfs::names_raw(from)? {
        let Ok(stat) = rfs::stat_at(from, &name) else { continue };
        if stat.file {
            let fd = rfs::open_at(from, &name, libc::O_NOFOLLOW | libc::O_NONBLOCK)?;
            let mut file = File::from(fd);
            let (file_stat, changed, sha256) = copy_open_file(&mut file, made.as_raw_fd(), &name, reserve, strict && hash)?;
            if strict {
                copied.push(CopiedEntry::File { name, stat: file_stat, changed, sha256 });
            }
        } else if stat.dir && stat.dev == dev {
            let sub = rfs::open_at(from, &name, libc::O_DIRECTORY | libc::O_NOFOLLOW)?;
            let dir_stat = rfs::fstat(sub.as_raw_fd())?;
            if dir_stat.dev != dev {
                if strict {
                    return Err(io::Error::from_raw_os_error(libc::EXDEV));
                }
                continue;
            }
            let children = copy_tree(sub.as_raw_fd(), dev, made.as_raw_fd(), &name, reserve, strict, hash, depth + 1)?;
            if strict {
                copied.push(CopiedEntry::Dir { name, stat: dir_stat, children });
            }
        } else if strict {
            if stat.link {
                return Err(io::Error::from_raw_os_error(libc::ELOOP));
            }
            if stat.dir {
                return Err(io::Error::from_raw_os_error(libc::EXDEV));
            }
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
    }
    Ok(copied)
}

/// Removes only the verified entries recorded in `entries` below `dir`, skipping any file or
/// folder that was concurrently replaced or modified and leaving non-empty folders intact.
/// On filesystems without persistent inodes (`!persistent_ino`, i.e. FAT32/exFAT), each descendant
/// file is pinned open and verified by SHA-256 against the copied bytes before unlinking so a
/// same-size, same-timestamp replacement is never deleted.
/// Returns `true` if any source item was retained because it changed during the move.
fn prune_copied_tree(dir: RawFd, entries: &[CopiedEntry], persistent_ino: bool) -> io::Result<bool> {
    let mut retained = false;
    for entry in entries {
        match entry {
            CopiedEntry::File { name, stat, changed, sha256 } => {
                if *changed {
                    retained = true;
                    continue;
                }
                if persistent_ino {
                    match rfs::stat_at(dir, name) {
                        Ok(cur)
                            if cur.file
                                && (cur.dev, cur.ino) == (stat.dev, stat.ino)
                                && cur.size == stat.size
                                && cur.modified == stat.modified =>
                        {
                            if let Err(err) = rfs::unlink_at(dir, name, false) {
                                if err.raw_os_error() != Some(libc::ENOENT) {
                                    return Err(err);
                                }
                            }
                        }
                        Ok(_) => retained = true,
                        Err(err) if err.raw_os_error() == Some(libc::ENOENT) => {}
                        Err(err) => return Err(err),
                    }
                } else {
                    let Some(expected) = sha256 else {
                        retained = true;
                        continue;
                    };
                    let fd = match rfs::open_at(dir, name, libc::O_NOFOLLOW | libc::O_NONBLOCK) {
                        Ok(fd) => fd,
                        Err(err) if err.raw_os_error() == Some(libc::ENOENT) => continue,
                        Err(err) if matches!(err.raw_os_error(), Some(libc::ELOOP | libc::EISDIR)) => {
                            retained = true;
                            continue;
                        }
                        Err(err) => return Err(err),
                    };
                    let mut file = File::from(fd);
                    let before = rfs::fstat(file.as_raw_fd())?;
                    if !before.file
                        || before.dev != stat.dev
                        || before.size != stat.size
                        || before.modified != stat.modified
                    {
                        retained = true;
                        continue;
                    }
                    let actual = rfs::sha256_reader(&mut file)?;
                    let after = rfs::fstat(file.as_raw_fd())?;
                    // While `file` stays open, its inode stays pinned in icache even on FAT/exFAT.
                    let still_same_entry = matches!(
                        rfs::stat_at(dir, name),
                        Ok(cur) if cur.file && (cur.dev, cur.ino) == (before.dev, before.ino)
                    );
                    if actual != *expected
                        || after.size != before.size
                        || after.modified != before.modified
                        || !still_same_entry
                    {
                        retained = true;
                        continue;
                    }
                    drop(file);
                    if let Err(err) = rfs::unlink_at(dir, name, false) {
                        if err.raw_os_error() != Some(libc::ENOENT) {
                            return Err(err);
                        }
                    }
                }
            }
            CopiedEntry::Dir { name, stat, children } => {
                match rfs::stat_at(dir, name) {
                    Ok(cur) if cur.dir && cur.dev == stat.dev && (!persistent_ino || cur.ino == stat.ino) => {
                        let sub = match rfs::open_at(dir, name, libc::O_DIRECTORY | libc::O_NOFOLLOW) {
                            Ok(fd) => fd,
                            Err(err) if err.raw_os_error() == Some(libc::ENOENT) => continue,
                            Err(err) if matches!(err.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) => {
                                retained = true;
                                continue;
                            }
                            Err(err) => return Err(err),
                        };
                        let sub_stat = rfs::fstat(sub.as_raw_fd())?;
                        if sub_stat.dev != stat.dev || (persistent_ino && sub_stat.ino != stat.ino) {
                            retained = true;
                            continue;
                        }
                        if prune_copied_tree(sub.as_raw_fd(), children, persistent_ino)? {
                            retained = true;
                        }
                        drop(sub);
                        if let Err(err) = rfs::unlink_at(dir, name, true) {
                            match err.raw_os_error() {
                                Some(libc::ENOENT) => {}
                                Some(libc::ENOTEMPTY | libc::EEXIST | libc::EBUSY) => retained = true,
                                _ => return Err(err),
                            }
                        }
                    }
                    Ok(_) => retained = true,
                    Err(err) if err.raw_os_error() == Some(libc::ENOENT) => {}
                    Err(err) => return Err(err),
                }
            }
        }
    }
    Ok(retained)
}

#[cfg(test)]
thread_local! {
    static BEFORE_MOVE_REMOVE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    static FORCE_NON_PERSISTENT_INO: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(super) fn on_before_move_remove(hook: impl FnOnce() + 'static) {
    BEFORE_MOVE_REMOVE.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
}

#[cfg(test)]
fn run_before_move_remove() {
    let hook = BEFORE_MOVE_REMOVE.with(|slot| slot.borrow_mut().take());
    if let Some(hook) = hook {
        hook();
    }
}

#[cfg(not(test))]
fn run_before_move_remove() {}

#[cfg(test)]
pub(super) struct NonPersistentInoGuard(bool);

#[cfg(test)]
impl Drop for NonPersistentInoGuard {
    fn drop(&mut self) {
        FORCE_NON_PERSISTENT_INO.with(|flag| flag.set(self.0));
    }
}

#[cfg(test)]
pub(super) fn force_non_persistent_ino() -> NonPersistentInoGuard {
    let prev = FORCE_NON_PERSISTENT_INO.with(|flag| {
        let prev = flag.get();
        flag.set(true);
        prev
    });
    NonPersistentInoGuard(prev)
}

fn has_persistent_inodes(kind: FsKind) -> bool {
    #[cfg(test)]
    if FORCE_NON_PERSISTENT_INO.with(std::cell::Cell::get) {
        return false;
    }
    !matches!(kind, FsKind::Fat32 | FsKind::Exfat)
}

#[cfg(test)]
#[test]
fn home_copy_checks_the_reserve_for_folders_files_and_buffered_writes() {
    use std::fs;
    let root = std::env::temp_dir().join(format!("gz-copy-reserve-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("saves/nested")).unwrap();
    fs::write(root.join("saves/nested/file"), b"data").unwrap();
    let start = Start::open(&root).unwrap();
    let to = start.fd.as_raw_fd();
    let src = start.dir(&["saves".into()]).unwrap();
    let nested = start.dir(&["saves".into(), "nested".into()]).unwrap();
    let full = Some(u64::MAX);
    let copy = OsStr::new("copy");
    let err = copy_tree(src.as_raw_fd(), start.dev, to, copy, full, false, false, 0).unwrap_err();
    assert_eq!(io_error(err, "copy").code, code::SPACE_EXHAUSTED);
    let err = copy_file(nested.as_raw_fd(), OsStr::new("file"), to, copy, full).unwrap_err();
    assert_eq!(io_error(err, "copy").code, code::SPACE_EXHAUSTED);
    assert!(!root.join(copy).exists());
    let file = File::create_new(root.join("partial")).unwrap();
    let mut out = rfs::ReservedWriter::new(&file, u64::MAX);
    out.write_all(b"data").unwrap();
    assert_eq!(out.flush().unwrap_err().raw_os_error(), Some(libc::ENOSPC));
    drop(out);
    assert_eq!(file.metadata().unwrap().len(), 0);
    copy_tree(src.as_raw_fd(), start.dev, to, copy, Some(0), false, false, 0).unwrap();
    assert_eq!(fs::read(root.join("copy/nested/file")).unwrap(), b"data");
    let _ = fs::remove_dir_all(root);
}

/// Writes the names in the folder `dir`, and in every folder in it, to disk.
fn sync_tree(dir: RawFd, depth: usize) -> io::Result<()> {
    if depth > 64 {
        return Err(io::Error::other("folders nested too deep"));
    }
    for name in rfs::names_raw(dir)? {
        if rfs::stat_at(dir, &name).is_ok_and(|stat| stat.dir) {
            let sub = rfs::open_at(dir, &name, libc::O_DIRECTORY | libc::O_NOFOLLOW)?;
            sync_tree(sub.as_raw_fd(), depth + 1)?;
        }
    }
    rfs::sync(dir)
}

/// A name for work in progress in a folder, unique to this process and call; `ls` hides it.
fn temp_name(what: &str) -> String {
    format!(".gizlet-{what}-{}{}", unique(), rfs::PART_SUFFIX)
}

/// A name part no other call gets: this process's ID, a count, and the time, so neither another
/// request nor what a process with the same ID left behind before a restart can share it.
fn unique() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    format!("{}-{}-{nanos:x}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))
}

/// Renames `old` in the folder `from` to `new` in the folder `to`.
fn rename_between(from: RawFd, old: &str, to: RawFd, new: &str) -> io::Result<()> {
    let (old, new) = (std::ffi::CString::new(old)?, std::ffi::CString::new(new)?);
    // SAFETY: two open folders and two NUL-terminated names.
    if unsafe { libc::renameat(from, old.as_ptr(), to, new.as_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Renames `old` in `from` to `new` in `to`, failing with `EEXIST` when `new` exists: atomically on
/// Linux, else checked first under [`rfs::NAMES`], which callers hold.
fn rename_between_noreplace(from: RawFd, old: &str, to: RawFd, new: &str) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        let (o, n) = (std::ffi::CString::new(old)?, std::ffi::CString::new(new)?);
        // SAFETY: two open folders and two NUL-terminated names.
        if unsafe { libc::renameat2(from, o.as_ptr(), to, n.as_ptr(), libc::RENAME_NOREPLACE) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        // A filesystem without RENAME_NOREPLACE: checked below instead.
        if !matches!(error.raw_os_error(), Some(libc::EINVAL) | Some(libc::ENOSYS)) {
            return Err(error);
        }
    }
    if rfs::stat_at(to, new).is_ok() {
        return Err(io::Error::from_raw_os_error(libc::EEXIST));
    }
    rename_between(from, old, to, new)
}

/// Moves `old` in `from` to `new` in `to`. When `replacing`, what `new` holds is set aside first (and
/// recorded with `note`, for a request cut short meanwhile to put back) and removed only once the
/// move is done, or put back if it fails: a failure leaves both as they were. Otherwise it never
/// replaces what another request put at `new` meanwhile. Callers hold [`rfs::NAMES`].
fn put(from: RawFd, old: &str, to: RawFd, new: &str, replacing: bool, note: &dyn Fn(&str, Option<&str>) -> io::Result<Noted>) -> io::Result<()> {
    if !replacing {
        return rename_between_noreplace(from, old, to, new);
    }
    let aside = temp_name("old");
    let noted = note(&aside, Some(new))?;
    rename_between(to, new, to, &aside)?;
    if let Err(error) = rename_between(from, old, to, new) {
        if rename_between(to, &aside, to, new).is_err() {
            // Left for the next request alone, or the next boot, to put back.
            std::mem::forget(noted);
        }
        return Err(error);
    }
    let _ = rfs::remove(to, &aside);
    Ok(())
}

/// The device and inode of the volume's root and of each folder holding the last of `parts`.
fn ancestors(start: &Start, parts: &[String]) -> Result<Vec<(u64, u64)>, Error> {
    (0..parts.len())
        .map(|n| {
            let dir = start.dir(&parts[..n])?;
            let stat = rfs::fstat(dir.as_raw_fd()).map_err(|e| io_error(e, &rfs::shown(&parts[..n])))?;
            Ok((stat.dev, stat.ino))
        })
        .collect()
}

/// Summarizes a folder tree for `transfer`: total bytes and largest regular file (leaving out
/// symbolic links and nested filesystems when copying), validating descendant names against
/// Windows-named destination filesystems and refusing nested mountpoints when `moved` would later
/// fail while removing the source tree.
fn inspect_transfer_tree(
    dir: RawFd,
    dev: u64,
    dst_kind: FsKind,
    moved: bool,
    depth: usize,
) -> Result<(u64, u64), Error> {
    if depth > 64 {
        return Err(Error::io("folders nested too deep"));
    }
    let (mut bytes, mut largest) = (0u64, 0u64);
    for name in rfs::names_raw(dir).map_err(|e| io_error(e, "."))? {
        let Ok(stat) = rfs::stat_at(dir, &name) else { continue };
        if stat.dir && stat.dev != dev {
            if moved {
                return Err(Error::invalid(format!(
                    "{} has another filesystem mounted in it",
                    name.to_string_lossy()
                )));
            }
            continue;
        }
        if !stat.file && !stat.dir {
            if moved {
                if stat.link {
                    return Err(Error::invalid(format!(
                        "{} is a symbolic link and cannot be moved across volumes",
                        name.to_string_lossy()
                    )));
                }
                return Err(Error::invalid(format!(
                    "{} is neither a file nor a folder and cannot be moved across volumes",
                    name.to_string_lossy()
                )));
            }
            continue;
        }
        if dst_kind.windows_names() {
            let text = name.to_str().ok_or_else(|| {
                Error::invalid(format!("{} does not take non-UTF-8 names", dst_kind.label()))
            })?;
            rfs::check_fs_chars(dst_kind, text).map_err(fs_error)?;
        }
        if stat.file {
            bytes = bytes.saturating_add(stat.size);
            largest = largest.max(stat.size);
        } else {
            let sub = rfs::open_at(dir, &name, libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .map_err(|e| io_error(e, &name.to_string_lossy()))?;
            let (b, l) = inspect_transfer_tree(sub.as_raw_fd(), dev, dst_kind, moved, depth + 1)?;
            bytes = bytes.saturating_add(b);
            largest = largest.max(l);
        }
    }
    Ok((bytes, largest))
}

/// `fs.external.copy` and `move` within one volume or across volumes. What `to` held stays until
/// the copy or move is complete, so one cut short, or without the room, changes nothing there.
/// Cross-volume `move` removes the source only after the destination has been published and
/// synced to disk.
pub fn transfer(
    volumes: &[Volume],
    journal: &Journal,
    from_id: &str,
    from: &str,
    to_id: &str,
    to: &str,
    overwrite: bool,
    moved: bool,
) -> Result<(), Error> {
    let src_vol = volume(volumes, from_id)?;
    let dst_vol = volume(volumes, to_id)?;
    let (from_parts, to_parts) = (parts(from)?, parts(to)?);
    reject_protected(dst_vol, &to_parts)?;
    if moved {
        reject_protected(src_vol, &from_parts)?;
    }
    let dst_mount = dst_vol.write_mount().to_path_buf();
    let src_start = Start::open(src_vol.write_mount())?;
    let dst_start = Start::open(&dst_mount)?;
    reject_protected_in(dst_vol, dst_start.fd.as_raw_fd(), &to_parts)?;
    if moved {
        reject_protected_in(src_vol, src_start.fd.as_raw_fd(), &from_parts)?;
    }
    let (from_dir, from_name) = src_start.parent(&from_parts)?;
    let (to_dir, to_name) = dst_start.parent(&to_parts)?;
    reject_read_only(dst_vol, to_dir.as_raw_fd(), to)?;
    if moved {
        reject_read_only(src_vol, from_dir.as_raw_fd(), from)?;
    }
    let same_volume = src_vol.id == dst_vol.id && src_start.dev == dst_start.dev;
    // What it makes beside `to`, recorded first.
    let to_folder = &to_parts[..to_parts.len().saturating_sub(1)];
    let note = |temp: &str, restore: Option<&str>| journal.note(&dst_mount, to_folder, temp, restore);
    // Neither may hold the other: a folder copied into itself, or replaced by what it holds.
    if same_volume {
        if to_parts.starts_with(&from_parts) {
            return Err(Error::invalid(format!("{to} is inside {from}")));
        }
        if from_parts.starts_with(&to_parts) {
            return Err(Error::invalid(format!("{from} is inside {to}")));
        }
    }
    let source = rfs::stat_at(from_dir.as_raw_fd(), from_name).map_err(|e| io_error(e, from))?;
    if !source.file && !source.dir {
        return Err(Error::invalid(format!("{from} is neither a file nor a folder")));
    }
    if moved && source.dir && source.dev != src_start.dev {
        return Err(Error::invalid(format!("{from} has another filesystem mounted in it")));
    }
    // By what they are too, for names that differ only in case on a card that ignores it,
    // or for two volumes aliasing the same filesystem.
    if source.dir && ancestors(&dst_start, &to_parts)?.contains(&(source.dev, source.ino)) {
        return Err(Error::invalid(format!("{to} is inside {from}")));
    }
    let dst_kind = space(to_dir.as_raw_fd()).map_or(FsKind::Other, |s| s.kind);
    rfs::check_name(dst_kind, to_name).map_err(fs_error)?;
    // Whether `to` is to be replaced, or Ok(None) when it is the source itself. Asked again under
    // the names lock right before the result is put there: another request may have made it.
    let destination = |src_id: (u64, u64)| -> Result<Option<bool>, Error> {
        match rfs::stat_at(to_dir.as_raw_fd(), to_name) {
            Ok(existing) if (existing.dev, existing.ino) == src_id => Ok(None),
            Ok(existing) => {
                if !overwrite {
                    return Err(Error::invalid(format!("{to} already exists; ask to overwrite it")));
                }
                if existing.dir && ancestors(&src_start, &from_parts)?.contains(&(existing.dev, existing.ino)) {
                    return Err(Error::invalid(format!("{from} is inside {to}")));
                }
                Ok(Some(true))
            }
            Err(_) => Ok(Some(false)),
        }
    };
    if destination((source.dev, source.ino))?.is_none() {
        return Ok(());
    }
    let names = || rfs::NAMES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if moved && same_volume {
        let _names = names();
        let Some(replacing) = destination((source.dev, source.ino))? else { return Ok(()) };
        return put(from_dir.as_raw_fd(), from_name, to_dir.as_raw_fd(), to_name, replacing, &note).map_err(|e| io_error(e, from));
    }
    // Pin the exact source inode across inspection, copy, publish, and (for cross-volume move)
    // verified source removal so concurrent replacement cannot be deleted and FAT/exFAT inodes
    // stay pinned in kernel icache until removal completes.
    enum PinnedSource {
        File(File, rfs::Stat),
        Dir(OwnedFd, rfs::Stat),
    }
    let mut pinned = if source.dir {
        let sub = rfs::open_at(from_dir.as_raw_fd(), from_name, libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .map_err(|e| io_error(e, from))?;
        let st = rfs::fstat(sub.as_raw_fd()).map_err(|e| io_error(e, from))?;
        if moved && st.dev != src_start.dev {
            return Err(Error::invalid(format!("{from} has another filesystem mounted in it")));
        }
        PinnedSource::Dir(sub, st)
    } else {
        let fd = rfs::open_at(from_dir.as_raw_fd(), from_name, libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .map_err(|e| io_error(e, from))?;
        let file = File::from(fd);
        let st = rfs::fstat(file.as_raw_fd()).map_err(|e| io_error(e, from))?;
        if !st.file {
            return Err(Error::invalid(format!("{from} is not a regular file")));
        }
        PinnedSource::File(file, st)
    };
    // A copy (or cross-volume move) needs the room, and each file must fit the destination
    // filesystem.
    let (bytes, largest) = match &pinned {
        PinnedSource::Dir(sub, _) => inspect_transfer_tree(sub.as_raw_fd(), src_start.dev, dst_kind, moved, 0)?,
        PinnedSource::File(_, st) => (st.size, st.size),
    };
    if let Some(max) = dst_kind.max_file().filter(|max| largest > *max) {
        return Err(Error::new(code::TOO_LARGE, format!("{} takes files of at most {max} bytes", dst_kind.label())));
    }
    let reserve = (dst_vol.id == "home").then_some(rfs::DATA_RESERVE);
    if let Some(keep) = reserve {
        rfs::require_space(to_dir.as_raw_fd(), bytes.max(1), keep).map_err(|e| io_error(e, to))?;
    } else if space(to_dir.as_raw_fd()).is_some_and(|s| s.free < bytes) {
        return Err(Error::new(code::SPACE_EXHAUSTED, format!("{to} needs {bytes} bytes free")));
    }
    let src_kind = space(from_dir.as_raw_fd()).map_or(FsKind::Other, |s| s.kind);
    let persistent_ino = has_persistent_inodes(src_kind);
    // Copied beside it under a name of its own, synced, then put in its place.
    let staged = temp_name("copy");
    let _staged = note(&staged, None).map_err(|e| io_error(e, to))?;
    enum CopiedPayload {
        File(rfs::Stat, bool),
        Dir(Vec<CopiedEntry>),
    }
    let copied = match &mut pinned {
        PinnedSource::Dir(sub, _) => copy_tree(
            sub.as_raw_fd(),
            src_start.dev,
            to_dir.as_raw_fd(),
            OsStr::new(&staged),
            reserve,
            moved,
            !persistent_ino,
            0,
        )
        .and_then(|entries| {
            let dir = rfs::open_at(to_dir.as_raw_fd(), &staged, libc::O_DIRECTORY | libc::O_NOFOLLOW)?;
            sync_tree(dir.as_raw_fd(), 0)?;
            Ok(CopiedPayload::Dir(entries))
        }),
        PinnedSource::File(file, _) => copy_open_file(file, to_dir.as_raw_fd(), OsStr::new(&staged), reserve, false)
            .map(|(st, changed, _)| CopiedPayload::File(st, changed)),
    };
    let copied = copied.and_then(|payload| match reserve {
        Some(keep) => rfs::require_space(to_dir.as_raw_fd(), 0, keep).map(|()| payload),
        None => Ok(payload),
    });
    let payload = match copied {
        Ok(payload) => payload,
        Err(error) => {
            let _ = rfs::remove(to_dir.as_raw_fd(), &staged);
            return Err(io_error(error, to));
        }
    };
    let pinned_id = match &pinned {
        PinnedSource::Dir(_, st) | PinnedSource::File(_, st) => (st.dev, st.ino),
    };
    let published = {
        let _names = names();
        match destination(pinned_id) {
            Ok(Some(replacing)) => put(to_dir.as_raw_fd(), &staged, to_dir.as_raw_fd(), to_name, replacing, &note)
                .map(|()| true)
                .map_err(|e| io_error(e, to)),
            Ok(None) => Ok(false),
            Err(error) => Err(error),
        }
    };
    match published {
        Ok(true) => {
            if moved {
                rfs::sync(to_dir.as_raw_fd()).map_err(|e| io_error(e, to))?;
                run_before_move_remove();
                let _names = names();
                match (pinned, payload) {
                    (PinnedSource::File(file, _), CopiedPayload::File(copied_stat, changed)) => {
                        let after = rfs::fstat(file.as_raw_fd()).map_err(|e| io_error(e, from))?;
                        let current = rfs::stat_at(from_dir.as_raw_fd(), from_name);
                        let unchanged = !changed
                            && matches!(
                                current,
                                Ok(cur)
                                    if cur.file
                                        && (cur.dev, cur.ino) == (copied_stat.dev, copied_stat.ino)
                                        && cur.size == copied_stat.size
                                        && cur.modified == copied_stat.modified
                                        && after.size == copied_stat.size
                                        && after.modified == copied_stat.modified
                            );
                        if !unchanged {
                            return Err(Error::new(code::BUSY, format!("{from} changed during move; source was kept")));
                        }
                        drop(file);
                        rfs::unlink_at(from_dir.as_raw_fd(), from_name, false).map_err(|e| io_error(e, from))?;
                    }
                    (PinnedSource::Dir(sub, dir_stat), CopiedPayload::Dir(entries)) => {
                        let current = rfs::stat_at(from_dir.as_raw_fd(), from_name);
                        let same_dir = matches!(
                            current,
                            Ok(cur) if cur.dir && (cur.dev, cur.ino) == (dir_stat.dev, dir_stat.ino)
                        );
                        if !same_dir {
                            return Err(Error::new(code::BUSY, format!("{from} changed during move; source was kept")));
                        }
                        let mut retained = prune_copied_tree(sub.as_raw_fd(), &entries, persistent_ino)
                            .map_err(|e| io_error(e, from))?;
                        drop(sub);
                        if let Err(err) = rfs::unlink_at(from_dir.as_raw_fd(), from_name, true) {
                            match err.raw_os_error() {
                                Some(libc::ENOENT) => {}
                                Some(libc::ENOTEMPTY | libc::EEXIST | libc::EBUSY) => retained = true,
                                _ => return Err(io_error(err, from)),
                            }
                        }
                        if retained {
                            return Err(Error::new(
                                code::BUSY,
                                format!("{from} changed during move; remaining source items were kept"),
                            ));
                        }
                    }
                    _ => unreachable!(),
                }
            }
            Ok(())
        }
        Ok(false) => {
            let _ = rfs::remove(to_dir.as_raw_fd(), &staged);
            Ok(())
        }
        Err(error) => {
            let _ = rfs::remove(to_dir.as_raw_fd(), &staged);
            Err(error)
        }
    }
}

pub fn rm(volumes: &[Volume], id: &str, path: &str, recursive: bool) -> Result<(), Error> {
    let vol = volume(volumes, id)?;
    let parts = parts(path)?;
    reject_protected(vol, &parts)?;
    let start = Start::open(vol.write_mount())?;
    reject_protected_in(vol, start.fd.as_raw_fd(), &parts)?;
    let (dir, name) = start.parent(&parts)?;
    reject_read_only(vol, dir.as_raw_fd(), path)?;
    let stat = rfs::stat_at(dir.as_raw_fd(), name).map_err(|e| io_error(e, path))?;
    if stat.dir && !recursive {
        // The kernel refuses a folder with things in it, put there meanwhile or not.
        return rfs::unlink_at(dir.as_raw_fd(), name, true).map_err(|e| match e.raw_os_error() {
            Some(libc::ENOTEMPTY) | Some(libc::EEXIST) => Error::invalid(format!("{path} is a folder with things in it; ask to remove it recursively")),
            Some(libc::EBUSY) => Error::invalid(format!("{path} has another filesystem mounted in it")),
            _ => io_error(e, path),
        });
    }
    rfs::remove(dir.as_raw_fd(), name).map_err(|e| match e.raw_os_error() {
        Some(libc::EBUSY) => Error::invalid(format!("{path} has another filesystem mounted in it")),
        _ => io_error(e, path),
    })
}

/// The app `id`'s name as the person reads it, from the installed apps.
pub(super) fn app_name(ctx: &Ctx, backend: &dyn Backend, id: &str) -> String {
    backend
        .apps(ctx)
        .into_iter()
        .find(|app| app["id"] == id)
        .and_then(|app| app["localized_name"].as_str().map(str::to_string))
        .unwrap_or_else(|| id.to_string())
}

/// What the overlay asks the person to agree to, for the caller.
fn request(ctx: &Ctx, backend: &dyn Backend, action: Action, target: &str, version: &str, size: u64) -> InstallRequest {
    InstallRequest {
        action,
        requester_id: ctx.app_id.clone(),
        requester_name: app_name(ctx, backend, &ctx.app_id),
        target_key: target.to_string(),
        target_name: app_name(ctx, backend, target),
        version: version.to_string(),
        size_bytes: size,
        detail: None,
    }
}

/// The person's answer for `ctx`'s app, as the error it gets when it is not yes. An app refused for
/// a wrong sequence is told so, without a `permission`: no grant lets it ask again before the next
/// boot.
pub(super) fn confirmed(ctx: &Ctx, answer: HostAnswer) -> Result<(), Error> {
    match answer {
        HostAnswer::Accepted => Ok(()),
        HostAnswer::Declined => Err(Error::new(code::USER_CANCELLED, "cancelled on the hardware overlay")),
        HostAnswer::LockedOut => Err(Error::new(code::PERMISSION_DENIED, crate::confirm::host_lockout_message(&ctx.app_id))),
        HostAnswer::Deferred => Err(Error::new(code::INTERNAL, "deferred confirmation is only supported for store.install")),
        HostAnswer::Unavailable => Err(Error::io("there is no hardware overlay here to confirm it on")),
    }
}

/// `saves.list`: each app's saves in the current profile.
pub fn saves_list(ctx: &Ctx, backend: &dyn Backend) -> Result<Value, Error> {
    let apps = ctx.profile_dir.join("apps");
    let start = Start::open(&apps)?;
    let mut saves = Vec::new();
    for name in rfs::names(start.fd.as_raw_fd()).map_err(|e| io_error(e, "apps"))? {
        if !gizlet_base::names::is_valid_id(&name) {
            continue;
        }
        let Ok(dir) = start.dir(std::slice::from_ref(&name)) else { continue };
        let (bytes, files, _) = tree_size(dir.as_raw_fd(), start.dev, 0).unwrap_or_default();
        saves.push(json!({ "app_id": name, "name": app_name(ctx, backend, &name), "bytes": bytes, "files": files }));
    }
    saves.sort_by(|a, b| a["app_id"].as_str().cmp(&b["app_id"].as_str()));
    Ok(json!({ "saves": saves }))
}

/// The saves folder of `id`, opened.
fn saves_dir(ctx: &Ctx, backend: &dyn Backend, id: &str) -> Result<(Start, OwnedFd, PathBuf, u32), Error> {
    let (path, uid) = backend.saves(ctx, id)?;
    let parent = path.parent().ok_or_else(|| Error::new(code::INTERNAL, "saves without a parent"))?;
    let start = Start::open(parent)?;
    let name = path.file_name().and_then(|n| n.to_str()).ok_or_else(|| Error::new(code::INTERNAL, "saves without a name"))?;
    let dir = start.dir(&[name.to_string()]).map_err(|e| if e.code == code::NOT_FOUND { Error::not_found(format!("{id} has no saves here")) } else { e })?;
    Ok((start, dir, path, uid))
}

/// Writes everything below `dir` into `zip` under `prefix`, counting each entry in `taken`.
fn zip_tree<W: Write>(zip: &mut gizlet_packages::zip::ZipWriter<W>, dir: RawFd, dev: u64, prefix: &str, depth: usize, taken: &mut Taken) -> io::Result<()> {
    // A backup holds everything or fails: one restored later replaces the saves whole.
    if depth > 64 {
        return Err(io::Error::other(format!("{prefix}: folders nested more than 64 deep")));
    }
    let mut names = Vec::new();
    for name in rfs::names_raw(dir)? {
        let shown = name.to_string_lossy().into_owned();
        names.push(name.into_string().map_err(|_| io::Error::other(format!("{prefix}/{shown}: a name that is not UTF-8")))?);
    }
    names.sort();
    for name in names {
        let Ok(stat) = rfs::stat_at(dir, &name) else { continue };
        let path = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
        if stat.file {
            use std::os::unix::fs::PermissionsExt;
            taken.take(stat.size)?;
            let mut file = File::from(rfs::open_at(dir, &name, libc::O_NOFOLLOW | libc::O_NONBLOCK)?);
            // One that runs is restored runnable.
            let mode = if file.metadata()?.permissions().mode() & 0o111 != 0 { 0o755 } else { 0o644 };
            zip.add_file_mode(&path, stat.modified, mode, stat.size, &mut file, &mut |_| {})?;
        } else if stat.dir && stat.dev == dev {
            taken.take(0)?;
            zip.add_dir(&path, stat.modified)?;
            let sub = rfs::open_at(dir, &name, libc::O_DIRECTORY | libc::O_NOFOLLOW)?;
            zip_tree(zip, sub.as_raw_fd(), dev, &path, depth + 1, taken)?;
        }
    }
    Ok(())
}

/// The folder in the home for the file at `parts`, made where missing, and the file's name.
fn home_parent<'a>(start: &Start, parts: &'a [String]) -> Result<(OwnedFd, &'a str), Error> {
    let (name, folder) = parts.split_last().ok_or_else(|| Error::invalid("name a file in the home folder"))?;
    let mut dir = start.dir(&[])?;
    for (n, part) in folder.iter().enumerate() {
        let what = rfs::shown(&folder[..=n]);
        let created = if rfs::stat_at(dir.as_raw_fd(), part).is_err() {
            rfs::check_name(FsKind::Other, part).map_err(fs_error)?;
            rfs::require_space(dir.as_raw_fd(), 1, rfs::DATA_RESERVE).map_err(|e| io_error(e, &what))?;
            rfs::mkdir_at(dir.as_raw_fd(), part).map_err(|e| io_error(e, &what))?;
            true
        } else {
            false
        };
        let next = rfs::open_at(dir.as_raw_fd(), part, libc::O_DIRECTORY | libc::O_NOFOLLOW).map_err(|e| io_error(e, &what))?;
        if rfs::fstat(next.as_raw_fd()).map_err(|e| io_error(e, &what))?.dev != start.dev {
            return Err(Error::invalid(format!("{what} is another filesystem mounted there")));
        }
        if created {
            rfs::home_permissions(next.as_raw_fd(), true).map_err(|e| io_error(e, &what))?;
        }
        dir = next;
    }
    rfs::check_name(FsKind::Other, name).map_err(fs_error)?;
    Ok((dir, name.as_str()))
}

/// Held while saves are read whole, replaced or cleared by this process's connections, which run at
/// once. A restore or clear also keeps the app itself, and every other process, away from the saves
/// it changes ([`Backend::exclude_runs`]).
static SAVES: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn saves_lock() -> std::sync::MutexGuard<'static, ()> {
    SAVES.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `saves.export`: `id`'s saves as a zip in the home folder.
pub fn saves_export(ctx: &Ctx, backend: &dyn Backend, id: &str, dest: &str) -> Result<Value, Error> {
    let _saves = saves_lock();
    let parts = parts(dest)?;
    if !parts.last().is_some_and(|name| name.to_lowercase().ends_with(".zip")) {
        return Err(Error::invalid("dest_in_home names a .zip file"));
    }
    let (start, dir, _, _) = saves_dir(ctx, backend, id)?;
    let journal = Journal::hold(backend.staging())?;
    let home_path = backend.home();
    let home = Start::open(&home_path)?;
    let (folder, name) = home_parent(&home, &parts)?;
    let partial = temp_name("export");
    let _partial = journal.note(&home_path, &parts[..parts.len() - 1], &partial, None).map_err(|e| io_error(e, dest))?;
    rfs::require_space(folder.as_raw_fd(), 1, rfs::DATA_RESERVE).map_err(|e| io_error(e, dest))?;
    let file = rfs::create_private_new_at(folder.as_raw_fd(), &partial).map_err(|e| io_error(e, dest))?;
    let written = (|| {
        let mut zip = gizlet_packages::zip::ZipWriter::new(rfs::ReservedWriter::new(&file, rfs::DATA_RESERVE));
        zip_tree(&mut zip, dir.as_raw_fd(), start.dev, "", 0, &mut Taken::default())?;
        zip.finish()?.flush()?;
        rfs::home_permissions(file.as_raw_fd(), false)?;
        file.sync_all()?;
        Ok::<u64, io::Error>(file.metadata()?.len())
    })()
    .map_err(|error| if error.kind() == io::ErrorKind::FileTooLarge { Error::new(code::TOO_LARGE, error.to_string()) } else { io_error(error, dest) })
    // Read back as a restore reads it, which it must take: a backup made is one that restores.
    .and_then(|bytes| {
        let mut made = File::from(rfs::open_at(folder.as_raw_fd(), &partial, libc::O_NOFOLLOW).map_err(|e| io_error(e, dest))?);
        restorable(&mut made).map_err(|e| Error::new(code::TOO_LARGE, format!("the saves are more than a backup may hold: {}", e.message)))?;
        Ok(bytes)
    });
    let bytes = match written {
        Ok(bytes) => bytes,
        Err(error) => {
            let _ = rfs::unlink_at(folder.as_raw_fd(), &partial, false);
            return Err(error);
        }
    };
    // Over whatever had the name: a rename replaces a link, never what it points to.
    rfs::rename_at(folder.as_raw_fd(), &partial, name).map_err(|e| io_error(e, dest))?;
    Ok(json!({ "path": backend.home().join(parts.join("/")), "bytes": bytes }))
}

/// An entry of a zip's central directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZipEntry {
    pub name: String,
    pub dir: bool,
    method: u16,
    compressed: u64,
    pub size: u64,
    crc: u32,
    offset: u64,
    /// A file archived on Unix with an execute bit: restored runnable.
    pub executable: bool,
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

/// The entries of the zip `file`: stored or deflated, ZIP64 too.
pub fn zip_entries(file: &mut File) -> io::Result<Vec<ZipEntry>> {
    let bad = |what: &str| io::Error::new(io::ErrorKind::InvalidData, format!("not a zip this reads: {what}"));
    let len = file.seek(SeekFrom::End(0))?;
    let tail_len = len.min(65_557) as usize;
    let mut tail = vec![0u8; tail_len];
    file.seek(SeekFrom::Start(len - tail_len as u64))?;
    file.read_exact(&mut tail)?;
    let end = (0..tail_len.saturating_sub(21)).rev().find(|&i| u32_at(&tail, i) == 0x0605_4b50).ok_or_else(|| bad("no end record"))?;
    let (mut count, mut cd_size, mut cd_offset) = (u64::from(u16_at(&tail, end + 10)), u64::from(u32_at(&tail, end + 12)), u64::from(u32_at(&tail, end + 16)));
    if (count == 0xFFFF || cd_offset == 0xFFFF_FFFF) && end >= 20 && u32_at(&tail, end - 20) == 0x0706_4b50 {
        let at = u64_at(&tail, end - 20 + 8);
        let mut end64 = [0u8; 56];
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut end64)?;
        if u32_at(&end64, 0) != 0x0606_4b50 {
            return Err(bad("no ZIP64 end record"));
        }
        count = u64_at(&end64, 32);
        cd_size = u64_at(&end64, 40);
        cd_offset = u64_at(&end64, 48);
    }
    if count > limits().entries as u64 || cd_size > 64 << 20 || cd_offset + cd_size > len {
        return Err(bad("too many entries"));
    }
    let mut cd = vec![0u8; cd_size as usize];
    file.seek(SeekFrom::Start(cd_offset))?;
    file.read_exact(&mut cd)?;
    let mut entries = Vec::new();
    let mut at = 0;
    for _ in 0..count {
        if at + 46 > cd.len() || u32_at(&cd, at) != 0x0201_4b50 {
            return Err(bad("a damaged central directory"));
        }
        let (method, crc) = (u16_at(&cd, at + 10), u32_at(&cd, at + 16));
        let (mut compressed, mut size) = (u64::from(u32_at(&cd, at + 20)), u64::from(u32_at(&cd, at + 24)));
        let (name_len, extra_len, comment_len) = (u16_at(&cd, at + 28) as usize, u16_at(&cd, at + 30) as usize, u16_at(&cd, at + 32) as usize);
        let mut offset = u64::from(u32_at(&cd, at + 42));
        let name_at = at + 46;
        let extra_at = name_at + name_len;
        if extra_at + extra_len + comment_len > cd.len() {
            return Err(bad("a damaged central directory"));
        }
        let name = String::from_utf8(cd[name_at..extra_at].to_vec()).map_err(|_| bad("a name that is not UTF-8"))?;
        // ZIP64: the sizes and offset the classic fields could not hold, in that order.
        let mut extra = &cd[extra_at..extra_at + extra_len];
        while extra.len() >= 4 {
            let (id, len) = (u16_at(extra, 0), u16_at(extra, 2) as usize);
            let body = extra.get(4..4 + len).ok_or_else(|| bad("a damaged extra field"))?;
            if id == 1 {
                let mut fields = (0..body.len() / 8).map(|i| u64_at(body, i * 8));
                if size == 0xFFFF_FFFF {
                    size = fields.next().ok_or_else(|| bad("ZIP64 sizes"))?;
                }
                if compressed == 0xFFFF_FFFF {
                    compressed = fields.next().ok_or_else(|| bad("ZIP64 sizes"))?;
                }
                if offset == 0xFFFF_FFFF {
                    offset = fields.next().ok_or_else(|| bad("ZIP64 offset"))?;
                }
            }
            extra = &extra[4 + len..];
        }
        if method != 0 && method != 8 {
            return Err(bad("an entry neither stored nor deflated"));
        }
        let dir = name.ends_with('/');
        let executable = !dir && u16_at(&cd, at + 4) >> 8 == 3 && (u32_at(&cd, at + 38) >> 16) & 0o111 != 0;
        entries.push(ZipEntry { name: name.trim_end_matches('/').to_string(), dir, method, compressed, size, crc, offset, executable });
        at = extra_at + extra_len + comment_len;
    }
    Ok(entries)
}

/// The components of an entry's name inside the folder it unpacks to.
fn entry_parts(name: &str) -> Option<Vec<String>> {
    if name.is_empty() || name.starts_with('/') || name.contains('\\') {
        return None;
    }
    rfs::split(&format!("/{name}")).ok().filter(|parts| !parts.is_empty())
}

/// The entries of the saves backup `zip` and the bytes they unpack to, if a restore takes it: within
/// [`Limits`], and every entry inside the folder it unpacks to.
fn restorable(zip: &mut File) -> Result<(Vec<ZipEntry>, u64), Error> {
    let entries = zip_entries(zip).map_err(|e| Error::invalid(e.to_string()))?;
    let mut total = 0u64;
    for entry in &entries {
        if entry_parts(&entry.name).is_none() {
            return Err(Error::invalid(format!("the backup has an entry outside its folder: {:?}", entry.name)));
        }
        total = total.saturating_add(entry.size);
    }
    if total > limits().bytes {
        return Err(Error::new(code::TOO_LARGE, "the backup unpacks to more than 4 GiB"));
    }
    Ok((entries, total))
}

/// Unpacks `entry` of `zip` to `name` in `dir`, checking its size and CRC.
fn unpack(zip: &mut File, entry: &ZipEntry, dir: RawFd, name: &str) -> io::Result<()> {
    let bad = |what: &str| io::Error::new(io::ErrorKind::InvalidData, format!("{}: {what}", entry.name));
    let mut local = [0u8; 30];
    zip.seek(SeekFrom::Start(entry.offset))?;
    zip.read_exact(&mut local)?;
    if u32_at(&local, 0) != 0x0403_4b50 {
        return Err(bad("a damaged local header"));
    }
    let skip = u64::from(u16_at(&local, 26)) + u64::from(u16_at(&local, 28));
    zip.seek(SeekFrom::Current(skip as i64))?;
    let data = (&mut *zip).take(entry.compressed);
    let mut reader: Box<dyn Read + '_> = if entry.method == 8 { Box::new(flate2::read::DeflateDecoder::new(data)) } else { Box::new(data) };
    let mut out = rfs::create_new_at(dir, name)?;
    let mut crc = flate2::Crc::new();
    let mut written = 0u64;
    let mut buf = vec![0u8; 64 << 10];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        written += n as u64;
        if written > entry.size {
            return Err(bad("larger than it says"));
        }
        crc.update(&buf[..n]);
        out.write_all(&buf[..n])?;
    }
    if written != entry.size || crc.sum() != entry.crc {
        return Err(bad("damaged"));
    }
    if entry.executable {
        use std::os::unix::fs::PermissionsExt;
        // Runnable by its app's user alone, as the rest of the saves are theirs alone.
        out.set_permissions(std::fs::Permissions::from_mode(0o700))?;
    }
    out.sync_all()
}

/// `saves.import`: `id`'s saves replaced, once the person agrees, by a zip in the home folder.
pub fn saves_import(ctx: &Ctx, backend: &dyn Backend, id: &str, src: &str) -> Result<Value, Error> {
    let _saves = saves_lock();
    let parts = parts(src)?;
    let home = Start::open(&backend.home())?;
    let (mut zip, _) = home.file(&parts)?;
    let (entries, total) = restorable(&mut zip)?;
    let (path, uid) = backend.saves(ctx, id)?;
    // Not while the app runs, nor may it start until this is done: it would write its old saves back.
    let _runs = backend.exclude_runs(id)?;
    let parent = path.parent().ok_or_else(|| Error::new(code::INTERNAL, "saves without a parent"))?.to_path_buf();
    let start = Start::open(&parent)?;
    if space(start.fd.as_raw_fd()).is_some_and(|s| s.free < total) {
        return Err(Error::new(code::SPACE_EXHAUSTED, format!("restoring needs {total} bytes free")));
    }
    confirmed(ctx, backend.confirm(ctx, request(ctx, backend, Action::RestoreSaves, id, "", total)))?;
    let name = path.file_name().and_then(|n| n.to_str()).ok_or_else(|| Error::new(code::INTERNAL, "saves without a name"))?.to_string();
    let journal = Journal::hold(backend.staging())?;
    let staging = temp_name("restore");
    let _unpacking = journal.note(&parent, &[], &staging, None).map_err(|e| io_error(e, &staging))?;
    rfs::mkdir_at(start.fd.as_raw_fd(), &staging).map_err(|e| io_error(e, &staging))?;
    let unpacked = (|| {
        let root = rfs::open_at(start.fd.as_raw_fd(), &staging, libc::O_DIRECTORY | libc::O_NOFOLLOW)?;
        let mut files = 0u64;
        let mut entries = entries.clone();
        // Folders before what is in them.
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        for entry in &entries {
            let parts = entry_parts(&entry.name).ok_or_else(|| io::Error::other("an entry outside its folder"))?;
            let (leaf, folders) = parts.split_last().unwrap();
            let mut dir = rfs::open_at(root.as_raw_fd(), ".", libc::O_DIRECTORY)?;
            for folder in folders {
                if rfs::stat_at(dir.as_raw_fd(), folder).is_err() {
                    rfs::mkdir_at(dir.as_raw_fd(), folder)?;
                }
                dir = rfs::open_at(dir.as_raw_fd(), folder, libc::O_DIRECTORY | libc::O_NOFOLLOW)?;
            }
            if entry.dir {
                if rfs::stat_at(dir.as_raw_fd(), leaf).is_err() {
                    rfs::mkdir_at(dir.as_raw_fd(), leaf)?;
                }
            } else {
                unpack(&mut zip, entry, dir.as_raw_fd(), leaf)?;
                files += 1;
            }
        }
        // The folders' names on disk too, before the backup takes the saves' place.
        sync_tree(root.as_raw_fd(), 0)?;
        Ok::<u64, io::Error>(files)
    })();
    let files = match unpacked {
        Ok(files) => files,
        Err(error) => {
            let _ = rfs::remove(start.fd.as_raw_fd(), &staging);
            return Err(Error::invalid(format!("the backup cannot be restored: {error}")));
        }
    };
    // The saves as they were go only once the backup is unpacked whole and on disk, and the two
    // trade places in one step where the filesystem can, as ext4, which holds the saves: a power
    // cut leaves the app one set of saves or the other, never none.
    let dir = start.fd.as_raw_fd();
    let had = rfs::stat_at(dir, &name).is_ok();
    // The saves set aside where they cannot trade places in one step, recorded until they are gone.
    let mut set_aside: Option<Noted> = None;
    let replaced = (|| {
        if had && rfs::exchange_at(dir, &staging, &name)? {
            // The staging name holds the old saves now.
            return Ok(Some(staging.clone()));
        }
        let old = temp_name("old");
        if had {
            // Recorded first: a request cut short before the backup takes their place puts them back.
            set_aside = Some(journal.note(&parent, &[], &old, Some(&name))?);
            rfs::rename_at(dir, &name, &old)?;
        }
        if let Err(error) = rfs::rename_at(dir, &staging, &name) {
            if had && rfs::rename_at(dir, &old, &name).is_err() {
                // Left for the next request alone, or the next boot, to put back.
                std::mem::forget(set_aside.take());
            }
            return Err(error);
        }
        Ok(had.then_some(old))
    })();
    let replaced = match replaced {
        Ok(replaced) => replaced,
        Err(error) => {
            // The backup did not take the saves' place, and goes.
            let _ = rfs::remove(dir, &staging);
            return Err(io_error(error, &name));
        }
    };
    match rfs::sync(dir) {
        // What the saves were goes once what replaced them is on disk.
        Ok(()) => {
            if let Some(replaced) = replaced {
                let _ = rfs::remove(dir, &replaced);
            }
        }
        Err(error) => eprintln!("gizlet: {id}'s restored saves may not be on disk yet ({error}); the old ones stay beside them"),
    }
    if let Err(error) = gizlet_base::ownership::fix_tree(&path, &gizlet_base::ownership::Rule::private(uid)) {
        eprintln!("gizlet: cannot give {id}'s restored saves to its user: {error}");
    }
    Ok(json!({ "restored_files": files, "bytes": total }))
}

/// `saves.clear`: `id`'s saves deleted, once the person agrees; the folder stays.
pub fn saves_clear(ctx: &Ctx, backend: &dyn Backend, id: &str) -> Result<Value, Error> {
    let _saves = saves_lock();
    let (start, dir, _, _) = saves_dir(ctx, backend, id)?;
    let _runs = backend.exclude_runs(id)?;
    let (bytes, _, _) = tree_size(dir.as_raw_fd(), start.dev, 0).map_err(|e| io_error(e, id))?;
    confirmed(ctx, backend.confirm(ctx, request(ctx, backend, Action::ClearSaves, id, "", bytes)))?;
    // Persist the user's choice before deleting .home, even across a restart.
    gizlet_packages::apps::home::record_clear(start.fd.as_raw_fd(), id).map_err(|e| io_error(e, id))?;
    for name in rfs::names_raw(dir.as_raw_fd()).map_err(|e| io_error(e, id))? {
        rfs::remove(dir.as_raw_fd(), &name).map_err(|e| io_error(e, id))?;
    }
    Ok(json!({ "cleared_bytes": bytes }))
}

/// Where a package file is.
pub enum Source<'a> {
    Home,
    External(&'a str),
}

/// `packages.install_local`: a `.gzl` from the home folder or a volume, installed once the person
/// agrees, with the asset packs a split package names (`<id>-assets-<name>.gzla`) when they are
/// beside it, as `gizlet install` takes them. Each is copied where only root reaches first, so what
/// is installed is what was asked about.
pub fn install_local(ctx: &Ctx, backend: &dyn Backend, source: Source<'_>, path: &str) -> Result<Value, Error> {
    let parts = parts(path)?;
    if !parts.last().is_some_and(|name| name.to_lowercase().ends_with(".gzl")) {
        return Err(Error::invalid("path names a .gzl package"));
    }
    let start = match source {
        Source::Home => Start::open(&backend.home())?,
        Source::External(id) => Start::open(&volume(&backend.volumes(), id)?.mount)?,
    };
    let (file, stat) = start.file(&parts)?;
    let staging = backend.staging();
    let _journal = Journal::hold(staging.clone())?;
    // A folder of this request's own: another one, of the same package or not, never shares it, and
    // what this request removes below is only what it made.
    let work = staging.join(format!("install-{}", unique()));
    std::fs::create_dir(&work).map_err(|e| Error::io(format!("{}: {e}", work.display())))?;
    let result = (|| {
        let copy = work.join("package.gzl");
        stage(file, &copy).map_err(|e| io_error(e, path))?;
        let manifest = gizlet_packages::apps::package_manifest(&copy).map_err(Error::invalid)?;
        if manifest.kind() != gizlet_packages::apps::Kind::App {
            return Err(Error::invalid(format!("{} is not an app; install services and runtimes in the Launcher", manifest.id)));
        }
        let mut size = stat.size;
        let folder = &parts[..parts.len() - 1];
        for asset in manifest.assets.iter().filter(|asset| asset.download) {
            let name = gizlet_packages::apps::asset_file(&manifest.id, &asset.name);
            let pack_parts: Vec<String> = folder.iter().cloned().chain([name.clone()]).collect();
            let (pack, pack_stat) = match start.file(&pack_parts) {
                Ok(found) => found,
                // Not beside it: the install reuses the pack installed already, or says it is missing.
                Err(error) if error.code == code::NOT_FOUND => continue,
                Err(error) => return Err(error),
            };
            stage(pack, &work.join(&name)).map_err(|e| io_error(e, &rfs::shown(&pack_parts)))?;
            size += pack_stat.size;
        }
        let mut ask = request(ctx, backend, Action::InstallLocal, &manifest.id, &manifest.version, size);
        ask.target_name = manifest.name_for(&ctx.lang).to_string();
        confirmed(ctx, backend.confirm(ctx, ask))?;
        let (id, version) = backend.install_local(&copy)?;
        Ok(json!({ "id": id, "version": version }))
    })();
    let _ = std::fs::remove_dir_all(&work);
    result
}

/// The lock in a staging folder: each request that makes temporary entries holds it shared while it works.
const STAGING_LOCK: &str = ".lock";

/// A request's hold on the staging folder (`Backend::staging`), shared with the other requests, where
/// it stages packages and records each temporary entry it makes elsewhere before making it: a copy, a
/// backup or a restore under way, or what a replaced file or the saves before a restore were, set
/// aside. A request cut short (its app quit with FN) leaves its work and records behind, and one that
/// finds no other request there first undoes them: its staged packages and entries are deleted, and
/// what was set aside is put back where its name is free, so one cut short leaves what was there or
/// what replaced it, never neither. Every boot does the same ([`reclaim_staging`]).
pub struct Journal {
    staging: PathBuf,
    _lock: File,
}

/// One temporary entry, as recorded: the folder `parts` below `start`, as [`Start::dir`] walks it.
#[derive(serde::Serialize, serde::Deserialize)]
struct Work {
    start: PathBuf,
    parts: Vec<String>,
    temp: String,
    /// The name whose content it holds, set aside.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    restore: Option<String>,
}

/// A temporary entry's record, deleted when dropped: by then the entry is gone, renamed to what it
/// made or deleted.
pub(super) struct Noted(PathBuf);

impl Drop for Noted {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

impl Journal {
    pub fn hold(staging: PathBuf) -> Result<Journal, Error> {
        let failed = |e: io::Error| Error::io(format!("{}: {e}", staging.display()));
        std::fs::create_dir_all(&staging).map_err(failed)?;
        let lock = staging_lock(&staging).map_err(failed)?;
        if lock.try_lock().is_ok() {
            clear_staging(&staging);
            lock.unlock().map_err(failed)?;
        }
        lock.lock_shared().map_err(failed)?;
        Ok(Journal { staging, _lock: lock })
    }

    /// Records, on disk, that `temp` is about to be made in the folder `parts` below `start`, holding
    /// what `restore` held there if named.
    pub(super) fn note(&self, start: &Path, parts: &[String], temp: &str, restore: Option<&str>) -> io::Result<Noted> {
        let work = Work { start: start.to_path_buf(), parts: parts.to_vec(), temp: temp.to_string(), restore: restore.map(str::to_string) };
        let path = self.staging.join(format!("work-{}.json", unique()));
        gizlet_base::write_atomic(&path, &serde_json::to_vec(&work).map_err(io::Error::other)?)?;
        Ok(Noted(path))
    }
}

/// Undoes what requests cut short left in `staging`, unless a request works now; at boot, so nothing
/// they left outlives a restart, and before each request that finds none other.
pub fn reclaim_staging(staging: &Path) {
    if !staging.is_dir() {
        return;
    }
    // Held alone until the work is undone: a request starting meanwhile, as one at boot may, waits.
    let Ok(lock) = staging_lock(staging) else { return };
    if lock.try_lock().is_ok() {
        clear_staging(staging);
    }
}

fn staging_lock(staging: &Path) -> io::Result<File> {
    File::options().create(true).truncate(false).write(true).open(staging.join(STAGING_LOCK))
}

/// Undoes every request's work in `staging`, as [`Journal`] says: what it staged there (a package's
/// folder, or the lone package earlier versions staged), and each recorded entry elsewhere, whose
/// record is kept while its folder cannot be reached, as on a card taken out.
fn clear_staging(staging: &Path) {
    #[cfg(test)]
    assert!(
        staging_lock(staging).is_ok_and(|other| other.try_lock_shared().is_err()),
        "work undone in {} without holding it alone",
        staging.display()
    );
    for entry in std::fs::read_dir(staging).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("work-") && name.ends_with(".json") {
            let work = std::fs::read(entry.path()).ok().and_then(|bytes| serde_json::from_slice::<Work>(&bytes).ok());
            if work.is_some_and(|work| !undo(&work)) {
                continue;
            }
        } else if !(name.starts_with("install-") || name.starts_with(".work-")) {
            continue;
        }
        let path = entry.path();
        let removed = match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(&path),
            Ok(_) => std::fs::remove_file(&path),
            Err(e) => Err(e),
        };
        if let Err(e) = removed {
            eprintln!("gizlet host: cannot delete {}: {e}", path.display());
        }
    }
}

/// Undoes `work`: what was set aside is put back where its name is free, and anything else deleted.
/// False when its folder cannot be reached now, or what was set aside cannot be put back.
fn undo(work: &Work) -> bool {
    // Only a temporary entry of this module's, in its folder.
    let ours = |name: &str| !name.is_empty() && !name.contains('/') && name != "." && name != "..";
    if !(ours(&work.temp) && work.temp.starts_with(".gizlet-") && work.temp.ends_with(rfs::PART_SUFFIX)) {
        return true;
    }
    let Ok(start) = Start::open(&work.start) else { return false };
    let Ok(dir) = start.dir(&work.parts) else { return false };
    let dir = dir.as_raw_fd();
    if rfs::stat_at(dir, &work.temp).is_err() {
        return true;
    }
    if let Some(name) = work.restore.as_deref().filter(|name| ours(name) && rfs::stat_at(dir, name).is_err()) {
        return rename_between(dir, &work.temp, dir, name).is_ok();
    }
    if let Err(e) = rfs::remove(dir, &work.temp) {
        eprintln!("gizlet host: cannot delete {}: {e}", work.temp);
    }
    true
}

/// Copies `file` to the new file `to`, on disk once this returns.
fn stage(mut file: File, to: &Path) -> io::Result<()> {
    let mut out = File::options().write(true).create_new(true).open(to)?;
    io::copy(&mut file, &mut out)?;
    out.sync_all()
}

/// `packages.uninstall`: an installed app removed, once the person agrees; never one that runs.
pub fn uninstall(ctx: &Ctx, backend: &dyn Backend, id: &str) -> Result<Value, Error> {
    let app = backend
        .apps(ctx)
        .into_iter()
        .find(|app| app["id"] == id && app["kind"] == "app")
        .ok_or_else(|| Error::not_found(format!("no app {id} is installed")))?;
    if backend.in_use(id) {
        return Err(Error::new(code::BUSY, format!("{id} is running")));
    }
    let version = app["version"].as_str().unwrap_or_default().to_string();
    let size = backend.package_size(id);
    confirmed(ctx, backend.confirm(ctx, request(ctx, backend, Action::Uninstall, id, &version, size)))?;
    let gc = backend.uninstall(id)?;
    Ok(json!({ "id": id, "gc_runtimes": gc }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn putting_without_replacing_never_takes_a_name_someone_else_took() {
        let dir = std::env::temp_dir().join(format!("gizlet-host-put-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("staged"), b"mine").unwrap();
        std::fs::write(dir.join("taken"), b"theirs").unwrap();
        let folder = rfs::open_at(libc::AT_FDCWD, &dir, libc::O_DIRECTORY).unwrap();
        let staging = dir.with_extension("staging");
        let journal = Journal::hold(staging.clone()).unwrap();
        let note = |temp: &str, restore: Option<&str>| journal.note(&dir, &[], temp, restore);
        let error = put(folder.as_raw_fd(), "staged", folder.as_raw_fd(), "taken", false, &note).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::EEXIST));
        assert_eq!(std::fs::read(dir.join("taken")).unwrap(), b"theirs");
        put(folder.as_raw_fd(), "staged", folder.as_raw_fd(), "free", false, &note).unwrap();
        assert_eq!(std::fs::read(dir.join("free")).unwrap(), b"mine");
        // Replacing sets the old one aside, recorded, and removes it only once the new one is in place.
        put(folder.as_raw_fd(), "free", folder.as_raw_fd(), "taken", true, &note).unwrap();
        assert_eq!(std::fs::read(dir.join("taken")).unwrap(), b"mine");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        assert_eq!(std::fs::read_dir(&staging).unwrap().count(), 1, "the lock alone: no record left");
        drop(journal);
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(staging);
    }

    #[test]
    fn inspect_transfer_tree_checks_windows_names_and_depth_limit() {
        let root = std::env::temp_dir().join(format!("gizlet-host-inspect-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("ok/sub")).unwrap();
        std::fs::write(root.join("ok/sub/file.sav"), b"12345").unwrap();
        let start = Start::open(&root).unwrap();
        let ok_dir = start.dir(&["ok".into()]).unwrap();
        assert_eq!(inspect_transfer_tree(ok_dir.as_raw_fd(), start.dev, FsKind::Fat32, true, 0).unwrap(), (5, 5));

        std::fs::create_dir_all(root.join("bad/sub")).unwrap();
        std::fs::write(root.join("bad/sub/what?.sav"), b"x").unwrap();
        let bad_dir = start.dir(&["bad".into()]).unwrap();
        assert!(inspect_transfer_tree(bad_dir.as_raw_fd(), start.dev, FsKind::Ext4, false, 0).is_ok());
        assert_eq!(
            inspect_transfer_tree(bad_dir.as_raw_fd(), start.dev, FsKind::Fat32, false, 0).unwrap_err().code,
            code::INVALID_PARAMS
        );
        assert_eq!(
            inspect_transfer_tree(bad_dir.as_raw_fd(), start.dev, FsKind::Exfat, true, 0).unwrap_err().code,
            code::INVALID_PARAMS
        );

        let mut deep = root.join("deep");
        for i in 0..70 {
            deep = deep.join(format!("d{i}"));
        }
        std::fs::create_dir_all(&deep).unwrap();
        let deep_dir = start.dir(&["deep".into()]).unwrap();
        assert_eq!(
            inspect_transfer_tree(deep_dir.as_raw_fd(), start.dev, FsKind::Ext4, false, 0).unwrap_err().code,
            code::IO_ERROR
        );

        let _ = std::fs::remove_dir_all(root);
    }
}
