//! The handheld's files, as Wi-Fi Access's web page and the host broker reach
//! them: every path is absolute, from the service's root (`/` on Gizlet OS).
//!
//! A path is `/`-separated with no empty, `.` or `..` component. Each
//! component is opened from the one before, following symbolic links as a
//! shell does. Deleting never follows a link, and never descends into another
//! filesystem mounted below the folder deleted.

use sha2::{Digest, Sha256};
use std::ffi::{CStr, CString, OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The data partition keeps this much free for the system.
pub const DATA_RESERVE: u64 = 256 << 20;
/// FAT32's largest file.
pub const FAT32_MAX_FILE: u64 = (4 << 30) - 1;
/// The longest name most filesystems take, in bytes.
const NAME_MAX: usize = 255;
/// Unfinished uploads end with this; listings never show them.
pub const PART_SUFFIX: &str = ".gizlet-part";
/// A folder's items are counted up to this.
const COUNT_LIMIT: u32 = 10_000;

/// Why an operation failed, as the web page's error codes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FsError {
    /// Not permitted, on a read-only filesystem, or not a folder or regular file.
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
            Some(libc::ENOENT) => FsError::NotFound(format!("{what} does not exist")),
            Some(libc::ENOTDIR) => FsError::NotFound(format!("{what} is not a folder")),
            Some(libc::ELOOP) => FsError::Forbidden(format!("{what}: too many symbolic links")),
            Some(libc::EEXIST) | Some(libc::ENOTEMPTY) => FsError::Exists(format!("{what} already exists")),
            Some(libc::ENOSPC) | Some(libc::EDQUOT) => FsError::Space(format!("no room for {what}")),
            Some(libc::EFBIG) => FsError::TooLarge(format!("{what} is too large for this filesystem")),
            Some(libc::ENAMETOOLONG) => FsError::Name(format!("the name of {what} is too long")),
            Some(libc::EINVAL) | Some(libc::EILSEQ) => FsError::Name(format!("the filesystem does not take the name of {what}")),
            Some(libc::EROFS) => FsError::Forbidden(format!("{what}: read-only file system")),
            Some(libc::EACCES) | Some(libc::EPERM) | Some(libc::EBUSY) | Some(libc::EXDEV) => FsError::Forbidden(format!("{what}: {error}")),
            _ => FsError::Io(format!("{what}: {error}")),
        }
    }
}

pub type Result<T> = std::result::Result<T, FsError>;

/// The kind of filesystem a folder is on, for its limits.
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

/// Where paths start, and which filesystem keeps room for the system.
#[derive(Clone, Debug)]
pub struct Root {
    pub path: PathBuf,
    /// Bytes the filesystem with the device ID `reserve_dev` keeps free.
    pub reserve: u64,
    pub reserve_dev: Option<u64>,
}

/// Free and total bytes, the filesystem, its device ID and whether it is mounted read-only.
#[derive(Clone, Copy, Debug)]
pub struct Space {
    pub free: u64,
    pub total: u64,
    pub kind: FsKind,
    pub dev: u64,
    pub read_only: bool,
}

impl Root {
    pub fn new(path: PathBuf) -> Root {
        Root { path, reserve: 0, reserve_dev: None }
    }

    /// The filesystem holding `data` keeps [`DATA_RESERVE`] free.
    pub fn reserving(mut self, data: &Path) -> Root {
        use std::os::unix::fs::MetadataExt;
        if let Ok(meta) = std::fs::metadata(data) {
            self.reserve = DATA_RESERVE;
            self.reserve_dev = Some(meta.dev());
        }
        self
    }

    /// What the filesystem with the device ID `dev` keeps free.
    pub fn reserve_for(&self, dev: u64) -> u64 {
        if self.reserve_dev == Some(dev) { self.reserve } else { 0 }
    }

    pub fn open_root(&self) -> Result<OwnedFd> {
        open_path(None, &self.path, libc::O_DIRECTORY).map_err(|e| FsError::from_io(e, "/"))
    }

    /// Maps `/media/tf1/...` to the root-private RW mountpoint `/run/gizlet/tf1-rw/mnt/...`
    /// when operating from `/` on a 4-partition storage-v2 card so Wi-Fi Remote Connection
    /// file uploads, renames, and deletes succeed on `/media/tf1`.
    fn open_start<'a>(&self, parts: &'a [String]) -> Result<(OwnedFd, &'a [String])> {
        if self.path == Path::new("/")
            && parts.len() >= 2
            && parts[0] == "media"
            && parts[1] == "tf1"
            && Path::new(crate::storage_v2::TF1_READY_MARKER).exists()
        {
            let rw = Path::new(crate::storage_v2::TF1_RW_ROOT);
            if rw.is_dir() {
                let fd = open_path(None, rw, libc::O_DIRECTORY)
                    .map_err(|e| FsError::from_io(e, crate::storage_v2::TF1_PUBLIC_ROOT))?;
                return Ok((fd, &parts[2..]));
            }
        }
        Ok((self.open_root()?, parts))
    }

    /// The folder at `parts`.
    pub fn open_dir(&self, parts: &[String]) -> Result<OwnedFd> {
        let (mut dir, rel) = self.open_start(parts)?;
        let base_off = parts.len() - rel.len();
        for (i, part) in rel.iter().enumerate() {
            dir = open_at(dir.as_raw_fd(), part, libc::O_DIRECTORY)
                .map_err(|e| FsError::from_io(e, &shown(&parts[..=base_off + i])))?;
        }
        Ok(dir)
    }

    /// Mutations follow system aliases such as `/data` only above user-writable trees.
    pub fn open_dir_write(&self, parts: &[String]) -> Result<OwnedFd> {
        self.walk_write(parts, Missing::Fail)
    }

    /// The folder whose filesystem will hold an upload.
    pub fn nearest_dir(&self, parts: &[String]) -> Result<OwnedFd> {
        self.walk_write(parts, Missing::Stop)
    }

    pub fn make_dirs(&self, parts: &[String]) -> Result<OwnedFd> {
        self.walk_write(parts, Missing::Create)
    }

    fn walk_write(&self, parts: &[String], missing: Missing) -> Result<OwnedFd> {
        let (mut dir, rel) = self.open_start(parts)?;
        let base_off = parts.len() - rel.len();
        let trusted_uid = unsafe { libc::geteuid() };
        let mut nofollow = false;
        for (i, part) in rel.iter().enumerate() {
            let parent = dir.as_raw_fd();
            let what = shown(&parts[..=base_off + i]);
            if !nofollow {
                let st = fstat(parent).map_err(|e| FsError::from_io(e, &what))?;
                nofollow = (st.uid != 0 && st.uid != trusted_uid) || st.mode & 0o022 != 0;
            }
            let flags = libc::O_DIRECTORY | if nofollow { libc::O_NOFOLLOW } else { 0 };
            dir = match open_at(parent, part, flags) {
                Ok(next) => next,
                Err(e) if e.kind() == io::ErrorKind::NotFound => match missing {
                    Missing::Fail => return Err(FsError::from_io(e, &what)),
                    Missing::Stop => break,
                    Missing::Create => {
                        check_name(space_of(parent).map(|s| s.kind).unwrap_or(FsKind::Other), part)?;
                        if let Err(e) = mkdir_at(parent, part) {
                            if e.kind() != io::ErrorKind::AlreadyExists { return Err(FsError::from_io(e, &what)); }
                        }
                        open_at(parent, part, libc::O_DIRECTORY | libc::O_NOFOLLOW)
                            .map_err(|e| nofollow_error(parent, part, true, e, &what))?
                    }
                },
                Err(e) => return Err(nofollow_error(parent, part, nofollow, e, &what)),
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
        let fd = open_at(dir.as_raw_fd(), name, libc::O_NONBLOCK).map_err(|e| FsError::from_io(e, &what))?;
        let stat = fstat(fd.as_raw_fd()).map_err(|e| FsError::from_io(e, &what))?;
        if !stat.file {
            return Err(FsError::Forbidden(format!("{what} is not a regular file")));
        }
        Ok((File::from(fd), stat))
    }
}

/// Splits an absolute path from the web page into its components.
pub fn split(path: &str) -> Result<Vec<String>> {
    let Some(rest) = path.strip_prefix('/') else {
        return Err(FsError::Invalid(format!("{path:?} is not an absolute path")));
    };
    let rest = rest.trim_end_matches('/');
    if rest.is_empty() {
        return Ok(Vec::new());
    }
    let mut parts = Vec::new();
    for part in rest.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return Err(FsError::Invalid(format!("{path} has an empty, . or .. component")));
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

/// How a path reads to people: absolute.
pub fn shown(parts: &[String]) -> String {
    format!("/{}", parts.join("/"))
}

/// Whether `name` uses only characters allowed on a `kind` filesystem.
pub fn check_fs_chars(kind: FsKind, name: &str) -> Result<()> {
    if kind.windows_names() {
        if let Some(c) = name.chars().find(|c| r#"\:*?"<>|"#.contains(*c) || (*c as u32) < 0x20) {
            return Err(FsError::Name(format!("{} does not take {c:?} in a name", kind.label())));
        }
    }
    Ok(())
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
    check_fs_chars(kind, name)
}

/// What `stat` says of a file.
#[derive(Clone, Copy, Debug)]
pub struct Stat {
    pub dir: bool,
    pub file: bool,
    pub link: bool,
    pub size: u64,
    pub modified: SystemTime,
    pub dev: u64,
    pub ino: u64,
    /// Permission bits, and the owner.
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
}

fn stat_of(st: &libc::stat) -> Stat {
    let kind = st.st_mode as u32 & libc::S_IFMT as u32;
    let (secs, nanos) = (st.st_mtime, st.st_mtime_nsec);
    let modified = if secs >= 0 {
        UNIX_EPOCH + Duration::new(secs as u64, nanos.clamp(0, 999_999_999) as u32)
    } else {
        UNIX_EPOCH
    };
    Stat {
        dir: kind == libc::S_IFDIR as u32,
        file: kind == libc::S_IFREG as u32,
        link: kind == libc::S_IFLNK as u32,
        size: st.st_size.max(0) as u64,
        modified,
        dev: st.st_dev as u64,
        ino: st.st_ino,
        mode: st.st_mode as u32 & 0o7777,
        uid: st.st_uid,
        gid: st.st_gid,
    }
}

enum Missing { Fail, Stop, Create }

/// A no-follow directory open can report either ELOOP or ENOTDIR for a link.
fn nofollow_error(dir: RawFd, part: &str, nofollow: bool, err: io::Error, what: &str) -> FsError {
    if nofollow
        && matches!(err.raw_os_error(), Some(libc::ELOOP) | Some(libc::ENOTDIR))
        && stat_at(dir, part).is_ok_and(|s| s.link)
    {
        return FsError::Forbidden(format!("{what} is a symbolic link, which is not followed"));
    }
    FsError::from_io(err, what)
}

/// Gives the open file `fd` the owner and permission bits (`0777` only, never setuid/setgid/sticky)
/// of `like`, as far as the filesystem keeps them: a file replaced keeps being executable. Through
/// the descriptor, never a name: an app may swap a name in a folder it can write for a link to a
/// file of root's.
pub fn take_owner_and_mode(fd: RawFd, like: &Stat) {
    let mode = like.mode & 0o0777;
    unsafe {
        libc::fchown(fd, like.uid, like.gid);
        libc::fchmod(fd, mode as libc::mode_t);
    }
}

pub fn fstat(fd: RawFd) -> io::Result<Stat> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut st) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(stat_of(&st))
}

/// `name` in the folder `dir`, the link itself where it is one.
pub fn stat_at(dir: RawFd, name: impl AsRef<OsStr>) -> io::Result<Stat> {
    stat_flags(dir, name, libc::AT_SYMLINK_NOFOLLOW)
}

/// `name` in the folder `dir`, or what it links to.
pub fn stat_follow(dir: RawFd, name: impl AsRef<OsStr>) -> io::Result<Stat> {
    stat_flags(dir, name, 0)
}

fn stat_flags(dir: RawFd, name: impl AsRef<OsStr>, flags: i32) -> io::Result<Stat> {
    let name = c_name(name)?;
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatat(dir, name.as_ptr(), &mut st, flags) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(stat_of(&st))
}

/// Where the link `name` in `dir` points.
pub fn read_link_at(dir: RawFd, name: &str) -> Option<String> {
    let name = c_name(name).ok()?;
    let mut buf = vec![0u8; 4096];
    let n = unsafe { libc::readlinkat(dir, name.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
    if n < 0 {
        return None;
    }
    buf.truncate(n as usize);
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn c_name(name: impl AsRef<OsStr>) -> io::Result<CString> {
    use std::os::unix::ffi::OsStrExt;
    CString::new(name.as_ref().as_bytes()).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))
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
pub fn open_at(dir: RawFd, name: impl AsRef<OsStr>, flags: i32) -> io::Result<OwnedFd> {
    open_path(Some(dir), Path::new(name.as_ref()), flags)
}

/// Creates `name` in `dir` for writing; fails if anything is there already.
/// In a profile's home it is the home user's, 0640, readable and non-executable for apps; in an
/// app's saves or a service's state it is that package's user's.
pub fn create_new_at(dir: RawFd, name: impl AsRef<OsStr>) -> io::Result<File> {
    let name = c_name(name)?;
    let fd = unsafe {
        libc::openat(dir, name.as_ptr(), libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC, 0o644 as libc::c_uint)
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let file = unsafe { File::from_raw_fd(fd) };
    if let Some(owner) = owner_of(dir) {
        owner.give(file.as_raw_fd(), false)?;
    }
    Ok(file)
}

/// Creates a private staging file (`0600`, owned by the service user) in `dir` without exposing
/// it to apps while chunks are still arriving. Call [`apply_upload_perms`] right before renaming
/// it to its final name.
pub fn create_private_new_at(dir: RawFd, name: impl AsRef<OsStr>) -> io::Result<File> {
    let name = c_name(name)?;
    let fd = unsafe {
        libc::openat(dir, name.as_ptr(), libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC, 0o600 as libc::c_uint)
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let file = unsafe { File::from_raw_fd(fd) };
    // Enforce 0600 regardless of process umask (ignore errors on FAT/exFAT).
    unsafe { libc::fchmod(file.as_raw_fd(), 0o600) };
    Ok(file)
}

/// Sets final ownership and permissions on a completed upload file `fd` right before it is
/// published in `dir`.
pub fn apply_upload_perms(dir: RawFd, fd: RawFd, existing_regular: Option<&Stat>) -> io::Result<()> {
    match owner_of(dir) {
        Some(Owner::Home) => Owner::Home.give(fd, false),
        Some(Owner::Package(uid)) => {
            Owner::Package(uid).give(fd, false)?;
            let mode = existing_regular.map_or(0o644, |e| e.mode & 0o0777);
            unsafe { libc::fchmod(fd, mode as libc::mode_t) };
            Ok(())
        }
        None => {
            if let Some(existing) = existing_regular {
                take_owner_and_mode(fd, existing);
            } else {
                // New file outside home/saves (ignore EPERM/ENOTSUP on FAT/exFAT).
                unsafe { libc::fchmod(fd, 0o644) };
            }
            Ok(())
        }
    }
}

/// Creates the folder `name` in `dir`; in a profile's home it is the home
/// user's, 0750, and in an app's saves or a service's state that package's user's.
pub fn mkdir_at(dir: RawFd, name: impl AsRef<OsStr>) -> io::Result<()> {
    let name = name.as_ref();
    let c = c_name(name)?;
    if unsafe { libc::mkdirat(dir, c.as_ptr(), 0o755) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if let Some(owner) = owner_of(dir) {
        // Opened without following a link: the folder is the apps' to change meanwhile.
        let made = open_at(dir, name, libc::O_DIRECTORY | libc::O_NOFOLLOW)?;
        owner.give(made.as_raw_fd(), true)?;
    }
    Ok(())
}

/// Who what Remote Connection makes in a folder belongs to, on Gizlet OS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Owner {
    /// A profile's home, which every app reads.
    Home,
    /// An app's saves or a service's state: its user's.
    Package(u32),
}

/// Apply the same profile home policy to remote uploads, copies and save exports.
pub fn home_permissions(fd: RawFd, dir: bool) -> io::Result<()> {
    if gizlet_base::users::enforced() {
        return Owner::Home.give(fd, dir);
    }
    let mode = gizlet_base::ownership::wanted(gizlet_base::ownership::Modes::Home, dir, 0);
    if unsafe { libc::fchmod(fd, mode as libc::mode_t) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

impl Owner {
    /// Gives what `fd` is to this owner: the home's with its modes (0750,
    /// 0640), or a package user's with the mode it was made with.
    fn give(self, fd: RawFd, dir: bool) -> io::Result<()> {
        use gizlet_base::users::{HOME_GID, HOME_UID};
        let (uid, gid, mode) = match self {
            Owner::Home => (HOME_UID, HOME_GID, Some(gizlet_base::ownership::wanted(gizlet_base::ownership::Modes::Home, dir, 0))),
            Owner::Package(uid) => (uid, uid, None),
        };
        if unsafe { libc::fchown(fd, uid, gid) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if let Some(mode) = mode {
            if unsafe { libc::fchmod(fd, mode as libc::mode_t) } != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }
}

/// Who owns what is made in the folder `dir`, whichever path reached it
/// (`/home`, `/run/gizlet/profile/...` or `/data/profiles/<id>/...`): the
/// home user inside a profile's home, the package's user inside its saves or
/// state folder, else nobody but root (`None`). Only on Gizlet OS.
fn owner_of(dir: RawFd) -> Option<Owner> {
    if !gizlet_base::users::enforced() {
        return None;
    }
    use std::os::unix::fs::MetadataExt;
    let prefix = gizlet_base::paths::prefix();
    let key = |path: &Path| std::fs::metadata(path).ok().map(|m| (m.dev(), m.ino()));
    let mut owners: Vec<((u64, u64), Owner)> = Vec::new();
    let table = gizlet_base::users::Table::read(&prefix).unwrap_or_default();
    for profile in std::fs::read_dir(prefix.join("profiles")).into_iter().flatten().flatten() {
        owners.extend(key(&profile.path().join("home")).map(|k| (k, Owner::Home)));
        for kind in ["apps", "services"] {
            for folder in std::fs::read_dir(profile.path().join(kind)).into_iter().flatten().flatten() {
                let uid = folder.file_name().to_str().and_then(|id| table.get(id));
                if let (Some(uid), Some(k)) = (uid, key(&folder.path())) {
                    owners.push((k, Owner::Package(uid)));
                }
            }
        }
    }
    owners.extend(key(Path::new("/home")).map(|k| (k, Owner::Home)));
    let mut at = open_at(dir, ".", libc::O_DIRECTORY).ok()?;
    for _ in 0..256 {
        let here = fstat(at.as_raw_fd()).ok()?;
        if let Some((_, owner)) = owners.iter().find(|(k, _)| *k == (here.dev, here.ino)) {
            return Some(*owner);
        }
        let up = open_at(at.as_raw_fd(), "..", libc::O_DIRECTORY).ok()?;
        match fstat(up.as_raw_fd()) {
            Ok(parent) if (parent.dev, parent.ino) != (here.dev, here.ino) => at = up,
            _ => return None,
        }
    }
    None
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

/// Swaps the names `a` and `b` in `dir` in one step, so neither is ever missing: true when done,
/// false where the system or the filesystem cannot (then nothing changed).
pub fn exchange_at(dir: RawFd, a: &str, b: &str) -> io::Result<bool> {
    #[cfg(target_os = "linux")]
    {
        let (a, b) = (c_name(a)?, c_name(b)?);
        if unsafe { libc::renameat2(dir, a.as_ptr(), dir, b.as_ptr(), libc::RENAME_EXCHANGE) } == 0 {
            return Ok(true);
        }
        let error = io::Error::last_os_error();
        if !matches!(error.raw_os_error(), Some(libc::EINVAL) | Some(libc::ENOSYS)) {
            return Err(error);
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (dir, a, b);
    Ok(false)
}

/// Writes what `fd` holds to disk; for a folder, the names in it.
pub fn sync(fd: RawFd) -> io::Result<()> {
    // SAFETY: an open descriptor.
    if unsafe { libc::fsync(fd) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Renames `old` in `dir` to `new`, never over another item. Changing only
/// the case of a name on a card that ignores case finds the item itself under
/// the new name, which is allowed.
pub fn rename_entry(dir: RawFd, old: &str, new: &str, what: &str) -> Result<()> {
    let _names = NAMES.lock().unwrap();
    let source = stat_at(dir, old).map_err(|e| FsError::from_io(e, what))?;
    match stat_at(dir, new) {
        Ok(existing) if (existing.dev, existing.ino) == (source.dev, source.ino) => rename_at(dir, old, new),
        Ok(_) => return Err(FsError::Exists(format!("{new} already exists"))),
        Err(_) => rename_noreplace_at(dir, old, new),
    }
    .map_err(|e| FsError::from_io(e, what))
}

pub fn unlink_at(dir: RawFd, name: impl AsRef<OsStr>, folder: bool) -> io::Result<()> {
    let name = c_name(name)?;
    let flags = if folder { libc::AT_REMOVEDIR } else { 0 };
    if unsafe { libc::unlinkat(dir, name.as_ptr(), flags) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Every name in a folder but `.` and `..`, as the filesystem has it, for
/// walking a tree whatever its names are.
pub fn names_raw(dir: RawFd) -> io::Result<Vec<OsString>> {
    use std::os::unix::ffi::OsStrExt;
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
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
        if name != b"." && name != b".." {
            names.push(OsStr::from_bytes(name).to_os_string());
        }
    }
    unsafe { libc::closedir(stream) };
    Ok(names)
}

/// The names in a folder that are UTF-8, which the web page can show and
/// send back: a listing's.
pub fn names(dir: RawFd) -> io::Result<Vec<String>> {
    Ok(names_raw(dir)?.into_iter().filter_map(|name| name.into_string().ok()).collect())
}

/// An item in a listing.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Entry {
    pub name: String,
    /// A folder, or a link to one.
    pub dir: bool,
    /// A regular file's size, or that of the file it links to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// How many visible items a folder holds, up to [`COUNT_LIMIT`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub items: Option<u32>,
    /// RFC 3339, UTC.
    pub modified: String,
    /// Where a symbolic link points.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// Neither a folder nor a regular file: a device, socket, FIFO or broken link.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub special: bool,
}

/// Everything in `dir`, links shown as what they point to; unfinished uploads left out.
pub fn list(dir: RawFd) -> io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for name in names(dir)? {
        if name.ends_with(PART_SUFFIX) {
            continue;
        }
        let Ok(own) = stat_at(dir, &name) else { continue };
        let link = own.link.then(|| read_link_at(dir, &name)).flatten();
        let stat = if own.link { stat_follow(dir, &name).unwrap_or(own) } else { own };
        let modified = rfc3339(stat.modified);
        if stat.dir {
            let items = open_at(dir, &name, libc::O_DIRECTORY).ok()
                .and_then(|sub| names(sub.as_raw_fd()).ok())
                .map(|names| names.iter().filter(|n| !n.starts_with('.')).take(COUNT_LIMIT as usize).count() as u32);
            entries.push(Entry { name, dir: true, size: None, items, modified, link, special: false });
        } else if stat.file {
            entries.push(Entry { name, dir: false, size: Some(stat.size), items: None, modified, link, special: false });
        } else {
            entries.push(Entry { name, dir: false, size: None, items: None, modified, link, special: true });
        }
    }
    Ok(entries)
}

/// Deletes `name` in `dir`, with everything in it if it is a folder. Links
/// are removed themselves, never followed, and a filesystem mounted below is
/// refused rather than emptied.
pub fn remove(dir: RawFd, name: impl AsRef<OsStr>) -> io::Result<()> {
    let name = name.as_ref();
    let stat = stat_at(dir, name)?;
    if !stat.dir {
        return unlink_at(dir, name, false);
    }
    if stat.dev != fstat(dir)?.dev {
        return Err(io::Error::from_raw_os_error(libc::EBUSY));
    }
    let sub = open_at(dir, name, libc::O_DIRECTORY | libc::O_NOFOLLOW)?;
    for child in names_raw(sub.as_raw_fd())? {
        remove(sub.as_raw_fd(), &child)?;
    }
    unlink_at(dir, name, true)
}

/// Leave the data partition's reserve intact. Count partial blocks in full.
pub fn require_space(fd: RawFd, bytes: u64, reserve: u64) -> io::Result<()> {
    let available = space_of(fd)?.free;
    let allocation = bytes.div_ceil(4096).saturating_mul(4096);
    if available < reserve.saturating_add(allocation) {
        return Err(io::Error::from_raw_os_error(libc::ENOSPC));
    }
    Ok(())
}

/// Recheck after other writers could have used the space. Buffer small writes
/// so a large save or archive needs only one check per 256 KiB.
pub struct ReservedWriter<'a> {
    file: &'a File,
    reserve: u64,
}

impl<'a> ReservedWriter<'a> {
    pub fn new(file: &'a File, reserve: u64) -> io::BufWriter<Self> {
        io::BufWriter::with_capacity(256 << 10, Self { file, reserve })
    }
}

impl io::Write for ReservedWriter<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let n = data.len().min(256 << 10);
        require_space(self.file.as_raw_fd(), n as u64, self.reserve)?;
        io::Write::write(&mut self.file, &data[..n])
    }

    fn flush(&mut self) -> io::Result<()> {
        require_space(self.file.as_raw_fd(), 0, self.reserve)
    }
}

/// Computes the SHA-256 digest of `reader` to EOF.
pub fn sha256_reader(reader: &mut impl io::Read) -> io::Result<[u8; 32]> {
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 << 10];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().into())
}

/// Copies all bytes from `reader` into `writer`, returning the SHA-256 digest of the copied bytes.
pub fn copy_with_sha256(reader: &mut impl io::Read, writer: &mut impl io::Write) -> io::Result<[u8; 32]> {
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 << 10];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        writer.write_all(&buf[..n])?;
    }
    Ok(hasher.finalize().into())
}

/// Free and total bytes of the filesystem holding `fd`, its kind, device ID and read-only flag.
pub fn space_of(fd: RawFd) -> io::Result<Space> {
    let mut vfs: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatvfs(fd, &mut vfs) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let unit = vfs.f_frsize as u64;
    let read_only = vfs.f_flag & (libc::ST_RDONLY as libc::c_ulong) != 0;
    Ok(Space { free: vfs.f_bavail as u64 * unit, total: vfs.f_blocks as u64 * unit, kind: fs_kind(fd), dev: fstat(fd)?.dev, read_only })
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

/// Whether the file at `fd` is on a filesystem the kernel makes up as it is
/// read, such as `/proc` and `/sys`, whose sizes say nothing of what reads give.
#[cfg(target_os = "linux")]
pub fn virtual_fs(fd: RawFd) -> bool {
    let mut fs: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatfs(fd, &mut fs) } != 0 {
        return false;
    }
    // proc, sysfs, debugfs, tracefs, configfs, securityfs, cgroup, cgroup2, pstore, bpf
    matches!(fs.f_type as i64, 0x9fa0 | 0x6265_6572 | 0x6462_6720 | 0x7472_6163 | 0x6265_6570 | 0x7363_6673 | 0x0027_e0eb | 0x6367_7270 | 0x6165_676c | 0xcafe_4a11)
}

#[cfg(not(target_os = "linux"))]
pub fn virtual_fs(_fd: RawFd) -> bool {
    false
}

/// Files read whole, when their size cannot be trusted, up to this much.
pub const WHOLE_MAX: u64 = 32 << 20;

/// Whether `file`'s size cannot be trusted for how much reading gives: it
/// reports none, or its filesystem makes it up as it is read.
pub fn size_unknown(file: &File, stat: &Stat) -> bool {
    stat.size == 0 || virtual_fs(file.as_raw_fd())
}

/// Reads `file` to its end, up to [`WHOLE_MAX`].
pub fn read_whole(file: &mut File) -> io::Result<Vec<u8>> {
    use std::io::Read;
    let mut data = Vec::new();
    file.take(WHOLE_MAX).read_to_end(&mut data)?;
    Ok(data)
}

/// Whether a filesystem is mounted at `path` itself, not just the folder under it.
pub fn mounted(path: &Path) -> bool {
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
        let dir = std::env::temp_dir().join(format!("gizlet-remote-fs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn parts(path: &str) -> Vec<String> {
        split(path).unwrap()
    }

    #[test]
    fn an_exchange_swaps_two_folders_in_one_step_or_changes_nothing() {
        let dir = temp("exchange");
        std::fs::create_dir_all(dir.join("old")).unwrap();
        std::fs::create_dir_all(dir.join("new")).unwrap();
        std::fs::write(dir.join("old/a.sav"), b"old").unwrap();
        std::fs::write(dir.join("new/a.sav"), b"new").unwrap();
        let fd = File::open(&dir).unwrap();
        let swapped = exchange_at(fd.as_raw_fd(), "new", "old").unwrap();
        assert_eq!(swapped, cfg!(target_os = "linux"), "Linux and its filesystems in the tests can");
        let (old, new) = if swapped { (&b"new"[..], &b"old"[..]) } else { (&b"old"[..], &b"new"[..]) };
        assert_eq!(std::fs::read(dir.join("old/a.sav")).unwrap(), old);
        assert_eq!(std::fs::read(dir.join("new/a.sav")).unwrap(), new);
        sync(fd.as_raw_fd()).unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn paths_are_absolute_and_plain() {
        assert_eq!(split("/").unwrap(), Vec::<String>::new());
        assert_eq!(split("/media/tf2/roms/").unwrap(), ["media", "tf2", "roms"]);
        for bad in ["etc", "", "/a//b", "/a/../b", "/..", "/./a"] {
            assert_eq!(split(bad).unwrap_err().code(), "invalid", "{bad}");
        }
        assert_eq!(split(&format!("/{}", "x".repeat(256))).unwrap_err().code(), "name");
        assert_eq!(shown(&parts("/data/device")), "/data/device");
        assert_eq!(shown(&[]), "/");
    }

    #[test]
    fn links_are_followed_and_listed_with_their_target() {
        let root = temp("links");
        std::fs::create_dir(root.join("music")).unwrap();
        std::fs::write(root.join("music/a.mp3"), "abc").unwrap();
        std::os::unix::fs::symlink("music", root.join("tunes")).unwrap();
        std::os::unix::fs::symlink("music/a.mp3", root.join("song")).unwrap();
        std::os::unix::fs::symlink("missing", root.join("broken")).unwrap();
        let r = Root::new(root.clone());
        let (_, stat) = r.open_file(&parts("/tunes/a.mp3")).unwrap();
        assert_eq!(stat.size, 3);
        assert_eq!(r.open_file(&parts("/song")).unwrap().1.size, 3);
        assert_eq!(r.open_file(&parts("/music")).unwrap_err().code(), "forbidden");
        assert_eq!(r.open_file(&parts("/missing")).unwrap_err().code(), "not_found");
        let mut entries = list(r.open_root().unwrap().as_raw_fd()).unwrap();
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        let shown: Vec<(&str, bool, Option<&str>, bool)> = entries.iter().map(|e| (e.name.as_str(), e.dir, e.link.as_deref(), e.special)).collect();
        assert_eq!(shown, [("broken", false, Some("missing"), true), ("music", true, None, false), ("song", false, Some("music/a.mp3"), false), ("tunes", true, Some("music"), false)]);
        assert_eq!(entries[2].size, Some(3));
        // Deleting a link deletes the link, not what it points to.
        remove(r.open_root().unwrap().as_raw_fd(), "tunes").unwrap();
        assert!(root.join("music/a.mp3").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_fifo_is_refused_without_waiting_for_a_writer() {
        let root = temp("fifo");
        let path = CString::new(root.join("pipe").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o644) }, 0);
        let r = Root::new(root.clone());
        assert_eq!(r.open_file(&parts("/pipe")).unwrap_err().code(), "forbidden");
        let entries = list(r.open_root().unwrap().as_raw_fd()).unwrap();
        assert!(entries[0].special);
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
        let mut entries = list(Root::new(root.clone()).open_root().unwrap().as_raw_fd()).unwrap();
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
        let r = Root::new(root.clone());
        assert_eq!(r.nearest_dir(&parts("/a/b/c")).map(|fd| fstat(fd.as_raw_fd()).unwrap().ino).unwrap(), fstat(r.open_root().unwrap().as_raw_fd()).unwrap().ino);
        r.make_dirs(&parts("/a/b/c")).unwrap();
        assert!(root.join("a/b/c").is_dir());
        std::fs::write(root.join("a/b/c/f"), "f").unwrap();
        std::os::unix::fs::symlink("/", root.join("a/b/root")).unwrap();
        remove(r.open_root().unwrap().as_raw_fd(), "a").unwrap();
        assert!(!root.join("a").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn two_renames_to_one_name_never_replace_each_other() {
        let root = temp("rename-race");
        let r = Root::new(root.clone());
        for round in 0..30 {
            std::fs::write(root.join("a.txt"), "a").unwrap();
            std::fs::write(root.join("b.txt"), "b").unwrap();
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
            let results: Vec<_> = ["a.txt", "b.txt"].map(|old| {
                let (r, barrier) = (r.clone(), barrier.clone());
                std::thread::spawn(move || {
                    let dir = r.open_root().unwrap();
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
        let dir = r.open_root().unwrap();
        assert!(rename_entry(dir.as_raw_fd(), "x.txt", "x.txt", "x.txt").is_ok());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn windows_filesystems_refuse_their_reserved_characters() {
        assert!(check_name(FsKind::Ext4, "what?.txt").is_ok());
        assert!(check_fs_chars(FsKind::Ext4, "what?.txt").is_ok());
        assert_eq!(check_name(FsKind::Fat32, "what?.txt").unwrap_err().code(), "name");
        assert_eq!(check_fs_chars(FsKind::Fat32, "what?.txt").unwrap_err().code(), "name");
        assert_eq!(check_name(FsKind::Exfat, "a:b").unwrap_err().code(), "name");
        assert_eq!(check_fs_chars(FsKind::Ntfs, "a<b").unwrap_err().code(), "name");
        assert_eq!(check_name(FsKind::Ext4, "x.gizlet-part").unwrap_err().code(), "name");
        assert!(check_name(FsKind::Fat32, "小王子 第1章.mp3").is_ok());
        assert_eq!(FsKind::Fat32.max_file(), Some(4294967295));
        assert_eq!(FsKind::Exfat.max_file(), None);
        let root = temp("space-ro");
        let space = space_of(Root::new(root.clone()).open_root().unwrap().as_raw_fd()).unwrap();
        assert!(!space.read_only);
        let mut dst = Vec::new();
        let copy_hash = copy_with_sha256(&mut &b"hello gizlet"[..], &mut dst).unwrap();
        assert_eq!(dst, b"hello gizlet");
        assert_eq!(copy_hash, sha256_reader(&mut &dst[..]).unwrap());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_reserve_belongs_to_one_filesystem() {
        let root = temp("reserve");
        let r = Root::new(root.clone()).reserving(&root);
        let dev = space_of(r.open_root().unwrap().as_raw_fd()).unwrap().dev;
        assert_eq!(r.reserve_for(dev), DATA_RESERVE);
        assert_eq!(r.reserve_for(dev.wrapping_add(1)), 0);
        assert_eq!(Root::new(root.clone()).reserve_for(dev), 0);
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn folders_with_names_that_are_not_utf8_are_deleted_whole() {
        use std::os::unix::ffi::OsStrExt;
        let root = temp("raw-names");
        std::fs::create_dir(root.join("saves")).unwrap();
        std::fs::write(root.join("saves").join(OsStr::from_bytes(b"save-\xff.srm")), "x").unwrap();
        std::fs::write(root.join("saves/ok.srm"), "y").unwrap();
        let dir = Root::new(root.clone()).open_dir(&[]).unwrap();
        let sub = open_at(dir.as_raw_fd(), "saves", libc::O_DIRECTORY).unwrap();
        assert_eq!(names(sub.as_raw_fd()).unwrap(), ["ok.srm"], "a listing shows what the page can name");
        assert_eq!(names_raw(sub.as_raw_fd()).unwrap().len(), 2);
        remove(dir.as_raw_fd(), "saves").unwrap();
        assert!(!root.join("saves").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn files_the_kernel_makes_up_are_read_to_their_end() {
        let mut file = File::open("/proc/self/status").unwrap();
        let stat = fstat(file.as_raw_fd()).unwrap();
        assert!(size_unknown(&file, &stat));
        assert!(String::from_utf8_lossy(&read_whole(&mut file).unwrap()).contains("Name:"));
    }

    #[test]
    fn times_are_written_in_utc() {
        assert_eq!(rfc3339(UNIX_EPOCH), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(UNIX_EPOCH + Duration::from_secs(1_796_636_460)), "2026-12-07T09:41:00Z");
        assert_eq!(civil(-1), (1969, 12, 31));
        assert_eq!(civil(11_016), (2000, 2, 29));
    }

    #[test]
    fn mutating_dir_opens_refuse_symlinks_inside_untrusted_dirs() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp("nofollow-untrusted");
        let shared = root.join("public");
        let target = root.join("secret");
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        // World-writable directory (like /tmp) triggers untrusted-dir symlink refusal.
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o777)).unwrap();
        std::os::unix::fs::symlink(&target, shared.join("escape")).unwrap();

        let r = Root::new(root.clone());
        let err = r.open_dir_write(&split("/public/escape").unwrap()).unwrap_err();
        assert_eq!(err.code(), "forbidden", "{err:?}");
        let err = r.make_dirs(&split("/public/escape/sub").unwrap()).unwrap_err();
        assert_eq!(err.code(), "forbidden", "{err:?}");
        assert!(!target.join("sub").exists(), "symlink target must not be mutated");

        let _ = std::fs::remove_dir_all(root);
    }
}
