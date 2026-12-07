//! The two places Wi-Fi Transfer reaches, and every way into them.
//!
//! A path is relative to its place's root, `/`-separated, with no empty,
//! `.` or `..` component. Each component is opened from the one before with
//! `O_NOFOLLOW`, so a symbolic link anywhere in a path is refused instead of
//! followed, and nothing outside the root is reachable. Listings show only
//! folders and regular files.

use std::ffi::{CStr, CString};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The data partition keeps this much free for the system: the home folder
/// shares it with `/data/device`.
pub const HOME_RESERVE: u64 = 256 << 20;
/// FAT32's largest file.
pub const FAT32_MAX_FILE: u64 = (4 << 30) - 1;
/// The longest name most filesystems take, in bytes.
const NAME_MAX: usize = 255;
/// Unfinished uploads end with this; listings never show them.
pub const PART_SUFFIX: &str = ".gizlet-part";
/// A folder's items are counted up to this.
const COUNT_LIMIT: u32 = 10_000;

pub use super::PlaceId;

/// Why an operation on a place failed, as the web page's error codes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FsError {
    /// Outside the place, through a symbolic link, or not a folder or regular file.
    Forbidden(String),
    NotFound(String),
    Exists(String),
    /// Not enough room.
    Space(String),
    /// Too large for the filesystem.
    TooLarge(String),
    /// A name the filesystem does not take.
    Name(String),
    Invalid(String),
    Io(String),
}

impl FsError {
    pub fn code(&self) -> &'static str {
        match self {
            FsError::Forbidden(_) => "forbidden",
            FsError::NotFound(_) => "not_found",
            FsError::Exists(_) => "exists",
            FsError::Space(_) => "space",
            FsError::TooLarge(_) => "too_large",
            FsError::Name(_) => "name",
            FsError::Invalid(_) => "invalid",
            FsError::Io(_) => "io",
        }
    }

    pub fn message(&self) -> &str {
        match self {
            FsError::Forbidden(m) | FsError::NotFound(m) | FsError::Exists(m) | FsError::Space(m) | FsError::TooLarge(m)
            | FsError::Name(m) | FsError::Invalid(m) | FsError::Io(m) => m,
        }
    }

    /// An error from the system, for `what`.
    pub fn from_io(error: io::Error, what: &str) -> FsError {
        match error.raw_os_error() {
            Some(libc::ENOENT) | Some(libc::ENOTDIR) => FsError::NotFound(format!("{what} does not exist")),
            Some(libc::ELOOP) | Some(libc::EMLINK) => FsError::Forbidden(format!("{what} is a symbolic link")),
            Some(libc::EEXIST) | Some(libc::ENOTEMPTY) => FsError::Exists(format!("{what} already exists")),
            Some(libc::ENOSPC) | Some(libc::EDQUOT) => FsError::Space(format!("no room for {what}")),
            Some(libc::EFBIG) => FsError::TooLarge(format!("{what} is too large for this filesystem")),
            Some(libc::ENAMETOOLONG) => FsError::Name(format!("the name of {what} is too long")),
            Some(libc::EINVAL) | Some(libc::EILSEQ) => FsError::Name(format!("the filesystem does not take the name of {what}")),
            Some(libc::EACCES) | Some(libc::EPERM) | Some(libc::EROFS) => FsError::Forbidden(format!("{what}: {error}")),
            _ => FsError::Io(format!("{what}: {error}")),
        }
    }
}

pub type Result<T> = std::result::Result<T, FsError>;

/// The kind of filesystem a place is on, for its limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FsKind {
    Ext4,
    Fat32,
    Exfat,
    Ntfs,
    Other,
}

impl FsKind {
    pub fn label(self) -> &'static str {
        match self {
            FsKind::Ext4 => "ext4",
            FsKind::Fat32 => "FAT32",
            FsKind::Exfat => "exFAT",
            FsKind::Ntfs => "NTFS",
            FsKind::Other => "other",
        }
    }

    /// Whether names follow Windows' rules: FAT32, exFAT and NTFS.
    pub fn windows_names(self) -> bool {
        matches!(self, FsKind::Fat32 | FsKind::Exfat | FsKind::Ntfs)
    }

    pub fn max_file(self) -> Option<u64> {
        (self == FsKind::Fat32).then_some(FAT32_MAX_FILE)
    }
}

/// A place: its root, and how much of its filesystem stays free.
#[derive(Clone, Debug)]
pub struct Place {
    pub id: PlaceId,
    pub root: PathBuf,
    pub reserve: u64,
}

/// Free and total bytes, and the filesystem.
#[derive(Clone, Copy, Debug)]
pub struct Space {
    pub free: u64,
    pub total: u64,
    pub kind: FsKind,
}

impl Place {
    pub fn new(id: PlaceId, root: PathBuf) -> Place {
        let reserve = if id == PlaceId::Home { HOME_RESERVE } else { 0 };
        Place { id, root, reserve }
    }

    /// Whether the place is there: the home folder always, the TF2 card while mounted.
    pub fn present(&self) -> bool {
        match self.id {
            PlaceId::Home => self.root.is_dir(),
            PlaceId::Tf2 => mounted(&self.root),
        }
    }

    pub fn open_root(&self) -> Result<OwnedFd> {
        if !self.present() {
            return Err(FsError::NotFound(format!("the {} is not there", self.label())));
        }
        open_path(None, &self.root, libc::O_DIRECTORY).map_err(|e| FsError::from_io(e, self.label()))
    }

    fn label(&self) -> &'static str {
        match self.id {
            PlaceId::Home => "home folder",
            PlaceId::Tf2 => "TF2 card",
        }
    }

    pub fn space(&self) -> Result<Space> {
        let root = self.open_root()?;
        space_of(root.as_raw_fd()).map_err(|e| FsError::from_io(e, self.label()))
    }

    /// The folder at `parts`, opened from the root without following links.
    pub fn open_dir(&self, parts: &[String]) -> Result<OwnedFd> {
        let mut dir = self.open_root()?;
        for (i, part) in parts.iter().enumerate() {
            dir = open_at(dir.as_raw_fd(), part, libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .map_err(|e| refused(dir.as_raw_fd(), part, e, &shown(&parts[..=i])))?;
        }
        Ok(dir)
    }

    /// The folder at `parts`, creating the folders missing on the way.
    pub fn make_dirs(&self, parts: &[String]) -> Result<OwnedFd> {
        let kind = self.space()?.kind;
        let mut dir = self.open_root()?;
        for (i, part) in parts.iter().enumerate() {
            let what = shown(&parts[..=i]);
            dir = match open_at(dir.as_raw_fd(), part, libc::O_DIRECTORY | libc::O_NOFOLLOW) {
                Ok(next) => next,
                Err(e) if e.raw_os_error() == Some(libc::ENOENT) => {
                    check_name(kind, part)?;
                    mkdir_at(dir.as_raw_fd(), part).or_else(|e| if e.raw_os_error() == Some(libc::EEXIST) { Ok(()) } else { Err(e) })
                        .map_err(|e| FsError::from_io(e, &what))?;
                    open_at(dir.as_raw_fd(), part, libc::O_DIRECTORY | libc::O_NOFOLLOW).map_err(|e| FsError::from_io(e, &what))?
                }
                Err(e) => return Err(refused(dir.as_raw_fd(), part, e, &what)),
            };
        }
        Ok(dir)
    }

    /// The regular file at `parts`, open for reading, with its size and time.
    pub fn open_file(&self, parts: &[String]) -> Result<(File, Stat)> {
        let (name, folder) = parts.split_last().ok_or_else(|| FsError::Invalid("no file named".into()))?;
        let dir = self.open_dir(folder)?;
        let what = shown(parts);
        // Not blocking, so a FIFO is refused rather than waited on.
        let fd = open_at(dir.as_raw_fd(), name, libc::O_NOFOLLOW | libc::O_NONBLOCK).map_err(|e| refused(dir.as_raw_fd(), name, e, &what))?;
        let stat = fstat(fd.as_raw_fd()).map_err(|e| FsError::from_io(e, &what))?;
        if !stat.file {
            return Err(FsError::Forbidden(format!("{what} is not a regular file")));
        }
        Ok((File::from(fd), stat))
    }
}

/// Why `name` in `dir` could not be opened: a symbolic link is refused
/// (systems differ in the error they give for one), anything else as it failed.
fn refused(dir: RawFd, name: &str, error: io::Error, what: &str) -> FsError {
    let link = {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        c_name(name).is_ok_and(|c| unsafe { libc::fstatat(dir, c.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } == 0
            && st.st_mode as u32 & libc::S_IFMT as u32 == libc::S_IFLNK as u32)
    };
    if link {
        FsError::Forbidden(format!("{what} is a symbolic link"))
    } else if error.raw_os_error() == Some(libc::ENOTDIR) {
        FsError::NotFound(format!("{what} is not a folder"))
    } else {
        FsError::from_io(error, what)
    }
}

/// Splits a path from the web page into its components.
pub fn split(path: &str) -> Result<Vec<String>> {
    if path.is_empty() {
        return Ok(Vec::new());
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return Err(FsError::Forbidden(format!("{path} leaves its place")));
        }
        if part.contains('\0') {
            return Err(FsError::Invalid("a path cannot hold NUL".into()));
        }
        if part.len() > NAME_MAX {
            return Err(FsError::Name(format!("{part} is longer than {NAME_MAX} bytes")));
        }
        parts.push(part.to_string());
    }
    Ok(parts)
}

/// How a path reads to people: its components joined with `/`.
pub fn shown(parts: &[String]) -> String {
    parts.join("/")
}

/// Whether `name` can be created on a `kind` filesystem.
pub fn check_name(kind: FsKind, name: &str) -> Result<()> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\0') {
        return Err(FsError::Name(format!("{name:?} is not a name")));
    }
    if name.len() > NAME_MAX {
        return Err(FsError::Name(format!("{name} is longer than {NAME_MAX} bytes")));
    }
    if name.ends_with(PART_SUFFIX) {
        return Err(FsError::Name(format!("names ending in {PART_SUFFIX} are kept for unfinished uploads")));
    }
    if kind.windows_names() {
        if let Some(c) = name.chars().find(|c| r#"\:*?"<>|"#.contains(*c) || (*c as u32) < 0x20) {
            return Err(FsError::Name(format!("{} does not take {c:?} in a name", kind.label())));
        }
    }
    Ok(())
}

/// What `fstat` says of a file.
#[derive(Clone, Copy, Debug)]
pub struct Stat {
    pub dir: bool,
    pub file: bool,
    pub size: u64,
    pub modified: SystemTime,
    pub dev: u64,
    pub ino: u64,
}

fn stat_of(st: &libc::stat) -> Stat {
    let kind = st.st_mode as u32 & libc::S_IFMT as u32;
    #[cfg(target_os = "linux")]
    let (secs, nanos) = (st.st_mtime, st.st_mtime_nsec);
    #[cfg(not(target_os = "linux"))]
    let (secs, nanos) = (st.st_mtime, st.st_mtime_nsec);
    let modified = if secs >= 0 {
        UNIX_EPOCH + Duration::new(secs as u64, nanos.clamp(0, 999_999_999) as u32)
    } else {
        UNIX_EPOCH
    };
    Stat {
        dir: kind == libc::S_IFDIR as u32,
        file: kind == libc::S_IFREG as u32,
        size: st.st_size.max(0) as u64,
        modified,
        dev: st.st_dev as u64,
        ino: st.st_ino as u64,
    }
}

pub fn fstat(fd: RawFd) -> io::Result<Stat> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut st) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(stat_of(&st))
}

/// `name` in the folder `dir`, without following a link.
pub fn stat_at(dir: RawFd, name: &str) -> io::Result<Stat> {
    let name = c_name(name)?;
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatat(dir, name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(stat_of(&st))
}

fn c_name(name: &str) -> io::Result<CString> {
    CString::new(name).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))
}

fn open_path(dir: Option<RawFd>, path: &Path, flags: i32) -> io::Result<OwnedFd> {
    use std::os::unix::ffi::OsStrExt;
    let path = CString::new(path.as_os_str().as_bytes()).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))?;
    let fd = unsafe {
        match dir {
            Some(dir) => libc::openat(dir, path.as_ptr(), flags | libc::O_RDONLY | libc::O_CLOEXEC),
            None => libc::open(path.as_ptr(), flags | libc::O_RDONLY | libc::O_CLOEXEC),
        }
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Opens `name` in `dir` for reading.
pub fn open_at(dir: RawFd, name: &str, flags: i32) -> io::Result<OwnedFd> {
    open_path(Some(dir), Path::new(name), flags)
}

/// Creates `name` in `dir` for writing; fails if anything is there already.
pub fn create_new_at(dir: RawFd, name: &str) -> io::Result<File> {
    let name = c_name(name)?;
    let fd = unsafe {
        libc::openat(dir, name.as_ptr(), libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC, 0o644 as libc::c_uint)
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

pub fn mkdir_at(dir: RawFd, name: &str) -> io::Result<()> {
    let name = c_name(name)?;
    if unsafe { libc::mkdirat(dir, name.as_ptr(), 0o755) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn rename_at(dir: RawFd, from: &str, to: &str) -> io::Result<()> {
    let (from, to) = (c_name(from)?, c_name(to)?);
    if unsafe { libc::renameat(dir, from.as_ptr(), dir, to.as_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Held while a name is checked and taken, so two renames, or a rename and an
/// upload taking its name, cannot both find a name free and one replace the other.
pub static NAMES: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Renames `from` to `to` in `dir`, failing with `EEXIST` when `to` exists:
/// atomically on Linux, else checked first (callers hold [`NAMES`]).
pub fn rename_noreplace_at(dir: RawFd, from: &str, to: &str) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        let (f, t) = (c_name(from)?, c_name(to)?);
        if unsafe { libc::renameat2(dir, f.as_ptr(), dir, t.as_ptr(), libc::RENAME_NOREPLACE) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        // A filesystem without RENAME_NOREPLACE: checked below instead.
        if !matches!(error.raw_os_error(), Some(libc::EINVAL) | Some(libc::ENOSYS)) {
            return Err(error);
        }
    }
    if stat_at(dir, to).is_ok() {
        return Err(io::Error::from_raw_os_error(libc::EEXIST));
    }
    rename_at(dir, from, to)
}

/// Renames the folder or regular file `old` in `dir` to `new`, never over
/// another item. Changing only the case of a name on a card that ignores case
/// finds the item itself under the new name, which is allowed.
pub fn rename_entry(dir: RawFd, old: &str, new: &str, what: &str) -> Result<()> {
    let _names = NAMES.lock().unwrap();
    let source = stat_at(dir, old).map_err(|e| FsError::from_io(e, what))?;
    if !source.dir && !source.file {
        return Err(FsError::Forbidden(format!("{what} is not a folder or a regular file")));
    }
    match stat_at(dir, new) {
        Ok(existing) if (existing.dev, existing.ino) == (source.dev, source.ino) => rename_at(dir, old, new),
        Ok(_) => return Err(FsError::Exists(format!("{new} already exists"))),
        Err(_) => rename_noreplace_at(dir, old, new),
    }
    .map_err(|e| FsError::from_io(e, what))
}

pub fn unlink_at(dir: RawFd, name: &str, folder: bool) -> io::Result<()> {
    let name = c_name(name)?;
    let flags = if folder { libc::AT_REMOVEDIR } else { 0 };
    if unsafe { libc::unlinkat(dir, name.as_ptr(), flags) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The names in a folder, but `.` and `..`, and names that are not UTF-8,
/// which the web page could not send back.
pub fn names(dir: RawFd) -> io::Result<Vec<String>> {
    let copy = unsafe { libc::dup(dir) };
    if copy < 0 {
        return Err(io::Error::last_os_error());
    }
    let stream = unsafe { libc::fdopendir(copy) };
    if stream.is_null() {
        let error = io::Error::last_os_error();
        unsafe { libc::close(copy) };
        return Err(error);
    }
    // The copy shares the offset with `dir`: start from the beginning.
    unsafe { libc::rewinddir(stream) };
    let mut names = Vec::new();
    loop {
        let entry = unsafe { libc::readdir(stream) };
        if entry.is_null() {
            break;
        }
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
        let Ok(name) = name.to_str() else { continue };
        if name != "." && name != ".." {
            names.push(name.to_string());
        }
    }
    unsafe { libc::closedir(stream) };
    Ok(names)
}

/// An item in a listing.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Entry {
    pub name: String,
    pub dir: bool,
    /// A file's size.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// How many visible items a folder holds, up to [`COUNT_LIMIT`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub items: Option<u32>,
    /// RFC 3339, UTC.
    pub modified: String,
}

/// The folders and regular files in `dir`, unfinished uploads left out.
pub fn list(dir: RawFd) -> io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for name in names(dir)? {
        if name.ends_with(PART_SUFFIX) {
            continue;
        }
        let Ok(stat) = stat_at(dir, &name) else { continue };
        if stat.dir {
            let items = open_at(dir, &name, libc::O_DIRECTORY | libc::O_NOFOLLOW).ok()
                .and_then(|sub| names(sub.as_raw_fd()).ok())
                .map(|names| names.iter().filter(|n| !n.starts_with('.')).take(COUNT_LIMIT as usize).count() as u32);
            entries.push(Entry { name, dir: true, size: None, items: Some(items.unwrap_or(0)), modified: rfc3339(stat.modified) });
        } else if stat.file {
            entries.push(Entry { name, dir: false, size: Some(stat.size), items: None, modified: rfc3339(stat.modified) });
        }
    }
    Ok(entries)
}

/// Deletes `name` in `dir`, with everything in it if it is a folder. Links
/// are removed themselves, never followed.
pub fn remove(dir: RawFd, name: &str) -> io::Result<()> {
    let stat = stat_at(dir, name)?;
    if stat.dir {
        let sub = open_at(dir, name, libc::O_DIRECTORY | libc::O_NOFOLLOW)?;
        for child in names(sub.as_raw_fd())? {
            remove(sub.as_raw_fd(), &child)?;
        }
        unlink_at(dir, name, true)
    } else {
        unlink_at(dir, name, false)
    }
}

/// Free and total bytes of the filesystem holding `fd`, and its kind.
pub fn space_of(fd: RawFd) -> io::Result<Space> {
    let mut vfs: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatvfs(fd, &mut vfs) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let unit = vfs.f_frsize as u64;
    Ok(Space { free: vfs.f_bavail as u64 * unit, total: vfs.f_blocks as u64 * unit, kind: fs_kind(fd) })
}

#[cfg(target_os = "linux")]
fn fs_kind(fd: RawFd) -> FsKind {
    let mut fs: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatfs(fd, &mut fs) } != 0 {
        return FsKind::Other;
    }
    match fs.f_type as i64 {
        0xEF53 => FsKind::Ext4,
        0x4d44 => FsKind::Fat32,
        0x2011_BAB0 => FsKind::Exfat,
        0x5346_544e | 0x7366_746e => FsKind::Ntfs,
        _ => FsKind::Other,
    }
}

#[cfg(not(target_os = "linux"))]
fn fs_kind(fd: RawFd) -> FsKind {
    let mut fs: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatfs(fd, &mut fs) } != 0 {
        return FsKind::Other;
    }
    let name = unsafe { CStr::from_ptr(fs.f_fstypename.as_ptr()) }.to_string_lossy();
    match name.as_ref() {
        "msdos" => FsKind::Fat32,
        "exfat" => FsKind::Exfat,
        "ntfs" => FsKind::Ntfs,
        _ => FsKind::Other,
    }
}

/// Whether a filesystem is mounted at `path` itself, not just the folder under it.
fn mounted(path: &Path) -> bool {
    let (Ok(here), Some(parent)) = (std::fs::symlink_metadata(path), path.parent()) else { return false };
    let Ok(above) = std::fs::metadata(parent) else { return false };
    use std::os::unix::fs::MetadataExt;
    here.is_dir() && here.dev() != above.dev()
}

/// `time` as RFC 3339 in UTC, to the second.
pub fn rfc3339(time: SystemTime) -> String {
    let secs = time.duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let (days, rest) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (y, m, d) = civil(days);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rest / 3600, rest % 3600 / 60, rest % 60)
}

/// The proleptic Gregorian date `days` after 1970-01-01 (Howard Hinnant's algorithm).
pub fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("gizlet-files-fs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn parts(path: &str) -> Vec<String> {
        split(path).unwrap()
    }

    #[test]
    fn paths_stay_inside_their_place() {
        assert_eq!(split("").unwrap(), Vec::<String>::new());
        assert_eq!(split("roms/gba/a.gba").unwrap(), ["roms", "gba", "a.gba"]);
        for bad in ["/etc", "a//b", "a/../b", "..", "./a", "a/"] {
            assert_eq!(split(bad).unwrap_err().code(), "forbidden", "{bad}");
        }
        assert_eq!(split(&"x".repeat(256)).unwrap_err().code(), "name");
    }

    #[test]
    fn symbolic_links_are_refused_anywhere_in_a_path() {
        let root = temp("links");
        let outside = temp("links-outside");
        std::fs::write(outside.join("secret"), "x").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("out")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret"), root.join("secret")).unwrap();
        std::fs::create_dir(root.join("music")).unwrap();
        std::fs::write(root.join("music/a.mp3"), "abc").unwrap();
        let place = Place::new(PlaceId::Home, root.clone());
        assert_eq!(place.open_dir(&parts("out")).unwrap_err().code(), "forbidden");
        assert_eq!(place.open_file(&parts("out/secret")).unwrap_err().code(), "forbidden");
        assert_eq!(place.open_file(&parts("secret")).unwrap_err().code(), "forbidden");
        assert_eq!(place.open_file(&parts("music")).unwrap_err().code(), "forbidden");
        assert_eq!(place.open_file(&parts("missing")).unwrap_err().code(), "not_found");
        let (_, stat) = place.open_file(&parts("music/a.mp3")).unwrap();
        assert_eq!(stat.size, 3);
        // Links, like other special files, are not listed.
        let names: Vec<String> = list(place.open_root().unwrap().as_raw_fd()).unwrap().into_iter().map(|e| e.name).collect();
        assert_eq!(names, ["music"]);
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(outside);
    }

    #[test]
    fn a_fifo_is_refused_without_waiting_for_a_writer() {
        let root = temp("fifo");
        let path = CString::new(root.join("pipe").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o644) }, 0);
        let place = Place::new(PlaceId::Home, root.clone());
        assert_eq!(place.open_file(&parts("pipe")).unwrap_err().code(), "forbidden");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn listings_count_visible_items_and_hide_unfinished_uploads() {
        let root = temp("list");
        std::fs::create_dir_all(root.join("music/.cache")).unwrap();
        std::fs::write(root.join("music/a.mp3"), "a").unwrap();
        std::fs::write(root.join("music/.b"), "b").unwrap();
        std::fs::write(root.join(".a.gba.gizlet-part"), "").unwrap();
        std::fs::write(root.join(".hidden"), "h").unwrap();
        let mut entries = list(Place::new(PlaceId::Home, root.clone()).open_root().unwrap().as_raw_fd()).unwrap();
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, [".hidden", "music"]);
        assert_eq!(entries[1].items, Some(1));
        assert!(entries[1].dir && entries[1].size.is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn make_dirs_creates_the_missing_folders_and_remove_deletes_trees() {
        let root = temp("dirs");
        let place = Place::new(PlaceId::Home, root.clone());
        place.make_dirs(&parts("a/b/c")).unwrap();
        assert!(root.join("a/b/c").is_dir());
        std::fs::write(root.join("a/b/c/f"), "f").unwrap();
        std::os::unix::fs::symlink("/", root.join("a/b/root")).unwrap();
        remove(place.open_root().unwrap().as_raw_fd(), "a").unwrap();
        assert!(!root.join("a").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn two_renames_to_one_name_never_replace_each_other() {
        let root = temp("rename-race");
        let place = Place::new(PlaceId::Home, root.clone());
        for round in 0..30 {
            std::fs::write(root.join("a.txt"), "a").unwrap();
            std::fs::write(root.join("b.txt"), "b").unwrap();
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
            let results: Vec<_> = ["a.txt", "b.txt"].map(|old| {
                let (place, barrier) = (place.clone(), barrier.clone());
                std::thread::spawn(move || {
                    let dir = place.open_root().unwrap();
                    barrier.wait();
                    rename_entry(dir.as_raw_fd(), old, "c.txt", old).map_err(|e| e.code())
                })
            }).into_iter().map(|t| t.join().unwrap()).collect();
            assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1, "round {round}: {results:?}");
            assert!(results.contains(&Err("exists")));
            let left = ["a.txt", "b.txt"].iter().filter(|n| root.join(n).exists()).count();
            assert_eq!(left, 1, "the other file is still there");
            for name in ["a.txt", "b.txt", "c.txt"] {
                let _ = std::fs::remove_file(root.join(name));
            }
        }
        // Renaming to the same name is not a collision with itself.
        std::fs::write(root.join("x.txt"), "x").unwrap();
        let dir = place.open_root().unwrap();
        assert!(rename_entry(dir.as_raw_fd(), "x.txt", "x.txt", "x.txt").is_ok());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn windows_filesystems_refuse_their_reserved_characters() {
        assert!(check_name(FsKind::Ext4, "what?.txt").is_ok());
        assert_eq!(check_name(FsKind::Fat32, "what?.txt").unwrap_err().code(), "name");
        assert_eq!(check_name(FsKind::Exfat, "a:b").unwrap_err().code(), "name");
        assert_eq!(check_name(FsKind::Ext4, "x.gizlet-part").unwrap_err().code(), "name");
        assert!(check_name(FsKind::Fat32, "小王子 第1章.mp3").is_ok());
        assert_eq!(FsKind::Fat32.max_file(), Some(4294967295));
        assert_eq!(FsKind::Exfat.max_file(), None);
    }

    #[test]
    fn times_are_written_in_utc() {
        assert_eq!(rfc3339(UNIX_EPOCH), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(UNIX_EPOCH + Duration::from_secs(1_796_636_460)), "2026-12-07T09:41:00Z");
        assert_eq!(civil(-1), (1969, 12, 31));
        assert_eq!(civil(11_016), (2000, 2, 29));
    }
}
