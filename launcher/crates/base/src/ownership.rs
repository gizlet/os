//! Owners and modes of files and folders: what a tree should have, and giving it that.

use crate::users::{HOME_GID, HOME_UID};
use std::fs;
use std::io;
use std::path::Path;

/// Deeper folders are left as they are.
const MAX_DEPTH: usize = 128;

/// How a tree's folders and files below its top should be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Modes {
    /// As they are; only the owner changes.
    Keep,
    /// Preserve only the assigned subordinate owners inside a container desktop app's `overlay/`.
    Desktop,
    /// An installed package: folders 0755, files 0755 when anyone may run them, else 0644.
    Package,
    /// A profile's shared home: folders 0750, files 0640 (read-only and never executable for apps).
    Home,
    /// Read-only user asset data or ROM cache: root-owned folders 0755, files 0644 (never executable).
    ReadOnlyData,
}

/// The owner a tree should have, and its modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rule {
    pub uid: u32,
    pub gid: u32,
    /// The mode of the top folder; as `modes` says when `None`.
    pub top: Option<u32>,
    pub modes: Modes,
}

impl Rule {
    pub fn package() -> Rule {
        Rule { uid: 0, gid: 0, top: Some(0o755), modes: Modes::Package }
    }

    pub fn home() -> Rule {
        Rule { uid: HOME_UID, gid: HOME_GID, top: Some(0o750), modes: Modes::Home }
    }

    /// A folder of one app or service: its saves, state or cache.
    pub fn private(uid: u32) -> Rule {
        Rule { uid, gid: uid, top: Some(0o700), modes: Modes::Keep }
    }

    /// Imported user assets (`device/user-assets/<id>/<name>/`) and `.zip` ROM cache
    /// (`device/rom-cache/<id>/`): root-owned 0755 dirs, 0644 files (read-only to app UIDs).
    pub fn read_only_asset() -> Rule {
        Rule { uid: 0, gid: 0, top: Some(0o755), modes: Modes::ReadOnlyData }
    }
}

/// The mode `modes` wants for a folder (`dir`) or a file whose mode is `mode`.
pub fn wanted(modes: Modes, dir: bool, mode: u32) -> u32 {
    let mode = mode & 0o7777;
    match modes {
        Modes::Keep | Modes::Desktop => mode,
        Modes::Package if dir => 0o755,
        Modes::Package if mode & 0o111 != 0 => 0o755,
        Modes::Package => 0o644,
        Modes::Home if dir => 0o750,
        Modes::Home => 0o640,
        Modes::ReadOnlyData if dir => 0o755,
        Modes::ReadOnlyData => 0o644,
    }
}

/// What a fix-up did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Fixed {
    /// Entries whose owner or mode changed.
    pub changed: u64,
    /// Entries left alone: devices, hard-linked files, other filesystems, too deep.
    pub skipped: u64,
}

/// Gives the folder `path` and everything below it the owner and modes of `rule`.
pub fn fix_tree(path: &Path, rule: &Rule) -> io::Result<Fixed> {
    walk::fix_tree(path, rule, true)
}

/// Gives only the folder `path` the owner `uid`:`gid` and `mode`.
pub fn fix_dir(path: &Path, uid: u32, gid: u32, mode: u32) -> io::Result<Fixed> {
    walk::fix_tree(path, &Rule { uid, gid, top: Some(mode), modes: Modes::Keep }, false)
}

/// Creates `dir` if missing, its parent being there, and gives it `uid`:`gid` and `mode`.
pub fn make_dir(dir: &Path, uid: u32, gid: u32, mode: u32) -> io::Result<()> {
    match fs::create_dir(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    fix_dir(dir, uid, gid, mode).map(drop)
}

/// Makes `dir` the private folder of the user `uid`, creating it and its
/// parent if needed, and gives what is in it to that user.
pub fn own_folder(dir: &Path, uid: u32) -> io::Result<()> {
    if !dir.is_dir() {
        if let Some(parent) = dir.parent() {
            fs::create_dir_all(parent)?;
        }
    }
    make_dir(dir, uid, uid, 0o700)?;
    fix_tree(dir, &Rule::private(uid)).map(drop)
}

/// Gives the profile folder `dir` and its folders their owners and modes, as
/// a profile is created.
pub fn profile_folders(dir: &Path) -> io::Result<()> {
    fix_dir(dir, 0, 0, 0o711)?;
    for (sub, uid, mode) in [("launcher", 0, 0o700), ("apps", 0, 0o711), ("services", 0, 0o711), ("home", HOME_UID, 0o750)] {
        let gid = if uid == 0 { 0 } else { HOME_GID };
        make_dir(&dir.join(sub), uid, gid, mode)?;
    }
    Ok(())
}

#[cfg(unix)]
mod walk {
    //! The tree walk: every folder is opened from the one above it with
    //! `O_NOFOLLOW`, so nothing an app swaps in for a folder or a file while
    //! it runs leads outside the tree.
    use super::{wanted, Fixed, Rule, MAX_DEPTH};
    use std::ffi::CString;
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::path::Path;

    struct Stat {
        kind: u32,
        mode: u32,
        uid: u32,
        gid: u32,
        dev: u64,
        ino: u64,
        nlink: u64,
    }

    fn stat_of(st: &libc::stat) -> Stat {
        Stat {
            kind: st.st_mode as u32 & libc::S_IFMT as u32,
            mode: st.st_mode as u32 & 0o7777,
            uid: st.st_uid,
            gid: st.st_gid,
            dev: st.st_dev as u64,
            ino: st.st_ino as u64,
            nlink: st.st_nlink as u64,
        }
    }

    fn check(result: libc::c_int) -> io::Result<()> {
        if result == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    }

    fn fstat(fd: RawFd) -> io::Result<Stat> {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        check(unsafe { libc::fstat(fd, &mut st) })?;
        Ok(stat_of(&st))
    }

    fn lstat_at(dir: RawFd, name: &CString) -> io::Result<Stat> {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        check(unsafe { libc::fstatat(dir, name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) })?;
        Ok(stat_of(&st))
    }

    fn open_at(dir: RawFd, name: &CString, flags: libc::c_int) -> io::Result<OwnedFd> {
        let fd = unsafe { libc::openat(dir, name.as_ptr(), flags | libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NOCTTY) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    /// The names in the folder `dir`, without `.` and `..`.
    fn names(dir: RawFd) -> io::Result<Vec<CString>> {
        let fd = open_at(dir, &CString::new(".").unwrap(), libc::O_DIRECTORY)?;
        let raw = fd.as_raw_fd();
        // SAFETY: fdopendir takes over the descriptor, closedir closes it.
        let stream = unsafe { libc::fdopendir(raw) };
        if stream.is_null() {
            return Err(io::Error::last_os_error());
        }
        std::mem::forget(fd);
        let mut found = Vec::new();
        loop {
            let entry = unsafe { libc::readdir(stream) };
            if entry.is_null() {
                break;
            }
            let name = unsafe { std::ffi::CStr::from_ptr((*entry).d_name.as_ptr()) };
            if name.to_bytes() != b"." && name.to_bytes() != b".." {
                found.push(name.to_owned());
            }
        }
        unsafe { libc::closedir(stream) };
        Ok(found)
    }

    /// Gives what `fd` is the owner `uid`:`gid` and `mode`, when it has others.
    fn fix_fd(fd: RawFd, st: &Stat, uid: u32, gid: u32, mode: u32, fixed: &mut Fixed) -> io::Result<()> {
        let owner = st.uid != uid || st.gid != gid;
        if owner {
            check(unsafe { libc::fchown(fd, uid, gid) })?;
        }
        // Changing the owner may clear set-ID bits, so the mode is set again after it.
        if owner || st.mode != mode {
            check(unsafe { libc::fchmod(fd, mode as libc::mode_t) })?;
        }
        if owner || st.mode != mode {
            fixed.changed += 1;
        }
        Ok(())
    }

    pub fn fix_tree(path: &Path, rule: &Rule, below: bool) -> io::Result<Fixed> {
        use std::os::unix::ffi::OsStrExt;
        let c = CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)?;
        let fd = open_at(libc::AT_FDCWD, &c, libc::O_DIRECTORY)?;
        let st = fstat(fd.as_raw_fd())?;
        let mut fixed = Fixed::default();
        let top = rule.top.unwrap_or_else(|| wanted(rule.modes, true, st.mode));
        fix_fd(fd.as_raw_fd(), &st, rule.uid, rule.gid, top, &mut fixed)?;
        if below {
            walk(fd.as_raw_fd(), st.dev, rule, 1, false, &mut fixed);
        }
        Ok(fixed)
    }

    fn walk(dir: RawFd, dev: u64, rule: &Rule, depth: usize, in_overlay: bool, fixed: &mut Fixed) {
        let Ok(names) = names(dir) else { return };
        for name in names {
            let Ok(st) = lstat_at(dir, &name) else { continue };
            let overlay = in_overlay || (depth == 1 && rule.modes == super::Modes::Desktop
                && name.to_bytes() == b"overlay" && st.kind == libc::S_IFDIR as u32);
            let (uid, gid) = if overlay {
                (crate::desktop_userns::owner(st.uid, rule.uid), crate::desktop_userns::owner(st.gid, rule.gid))
            } else {
                (rule.uid, rule.gid)
            };
            match st.kind {
                k if k == libc::S_IFDIR as u32 => {
                    if st.dev != dev || depth >= MAX_DEPTH {
                        fixed.skipped += 1;
                        continue;
                    }
                    let Ok(child) = open_at(dir, &name, libc::O_DIRECTORY) else { continue };
                    let Ok(now) = fstat(child.as_raw_fd()) else { continue };
                    if now.ino != st.ino || now.dev != st.dev {
                        continue;
                    }
                    let _ = fix_fd(child.as_raw_fd(), &now, uid, gid, wanted(rule.modes, true, now.mode), fixed);
                    walk(child.as_raw_fd(), dev, rule, depth + 1, overlay, fixed);
                }
                k if k == libc::S_IFREG as u32 => {
                    // Another name of the file may be somewhere no one should reach through this one.
                    if st.nlink > 1 {
                        fixed.skipped += 1;
                        continue;
                    }
                    if st.uid == uid && st.gid == gid && wanted(rule.modes, false, st.mode) == st.mode {
                        continue;
                    }
                    let Ok(file) = open_at(dir, &name, libc::O_NONBLOCK) else { continue };
                    let Ok(now) = fstat(file.as_raw_fd()) else { continue };
                    if now.kind != libc::S_IFREG as u32 || now.nlink > 1 {
                        continue;
                    }
                    let _ = fix_fd(file.as_raw_fd(), &now, uid, gid, wanted(rule.modes, false, now.mode), fixed);
                }
                k if k == libc::S_IFLNK as u32 || k == libc::S_IFIFO as u32 || k == libc::S_IFSOCK as u32 => {
                    if st.uid != uid || st.gid != gid {
                        // The entry itself, never what a link points to.
                        if unsafe { libc::fchownat(dir, name.as_ptr(), uid, gid, libc::AT_SYMLINK_NOFOLLOW) } == 0 {
                            fixed.changed += 1;
                        }
                    }
                }
                // Device nodes keep their owners: an app given one would reach the hardware behind it.
                _ => fixed.skipped += 1,
            }
        }
    }
}

#[cfg(not(unix))]
mod walk {
    use super::{Fixed, Rule};
    use std::io;
    use std::path::Path;

    pub fn fix_tree(_: &Path, _: &Rule, _: bool) -> io::Result<Fixed> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::testing::temp;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
    }

    fn me() -> (u32, u32) {
        unsafe { (libc::getuid(), libc::getgid()) }
    }

    #[test]
    fn modes_follow_the_table() {
        assert_eq!(wanted(Modes::Package, true, 0o700), 0o755);
        assert_eq!(wanted(Modes::Package, false, 0o700), 0o755, "executable by its owner");
        assert_eq!(wanted(Modes::Package, false, 0o600), 0o644);
        assert_eq!(wanted(Modes::Home, true, 0o755), 0o750);
        assert_eq!(wanted(Modes::Home, false, 0o644), 0o640);
        assert_eq!(wanted(Modes::Home, false, 0o755), 0o640, "home files are never executable");
        assert_eq!(wanted(Modes::Keep, false, 0o4755), 0o4755);
    }

    #[test]
    fn fixes_only_what_is_wrong_without_following_links() {
        let (uid, gid) = me();
        let root = temp("tree");
        let pkg = root.join("pkg");
        fs::create_dir_all(pkg.join("bin/deep")).unwrap();
        fs::write(pkg.join("bin/run"), "#!/bin/sh\n").unwrap();
        fs::write(pkg.join("data.txt"), "x").unwrap();
        fs::write(root.join("outside"), "keep").unwrap();
        for (path, m) in [(&pkg, 0o700), (&pkg.join("bin"), 0o700), (&pkg.join("bin/deep"), 0o700)] {
            fs::set_permissions(path, fs::Permissions::from_mode(m)).unwrap();
        }
        fs::set_permissions(pkg.join("bin/run"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(pkg.join("data.txt"), fs::Permissions::from_mode(0o600)).unwrap();
        fs::set_permissions(root.join("outside"), fs::Permissions::from_mode(0o600)).unwrap();
        // A link out of the tree, and a second name of a file: neither is changed.
        std::os::unix::fs::symlink(root.join("outside"), pkg.join("link")).unwrap();
        fs::hard_link(root.join("outside"), pkg.join("hard")).unwrap();
        let rule = Rule { uid, gid, ..Rule::package() };
        let fixed = fix_tree(&pkg, &rule).unwrap();
        assert_eq!(fixed.changed, 5, "{fixed:?}");
        assert_eq!(fixed.skipped, 1, "{fixed:?}");
        for dir in [&pkg, &pkg.join("bin"), &pkg.join("bin/deep")] {
            assert_eq!(mode(dir), 0o755, "{}", dir.display());
        }
        assert_eq!(mode(&pkg.join("bin/run")), 0o755);
        assert_eq!(mode(&pkg.join("data.txt")), 0o644);
        assert_eq!(mode(&root.join("outside")), 0o600, "the link's and the hard link's target stay as they were");
        // A second pass changes nothing.
        assert_eq!(fix_tree(&pkg, &rule).unwrap().changed, 0);
        // The top folder itself is opened without following a link.
        std::os::unix::fs::symlink(&pkg, root.join("pkg-link")).unwrap();
        assert!(fix_tree(&root.join("pkg-link"), &rule).is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_home_is_shared_by_its_group() {
        let (uid, gid) = me();
        let home = temp("home");
        fs::create_dir_all(home.join("music")).unwrap();
        fs::write(home.join("music/song.mp3"), "x").unwrap();
        fs::write(home.join("run.sh"), "x").unwrap();
        fs::set_permissions(home.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(home.join("music/song.mp3"), fs::Permissions::from_mode(0o644)).unwrap();
        fix_tree(&home, &Rule { uid, gid, ..Rule::home() }).unwrap();
        assert_eq!(mode(&home), 0o750);
        assert_eq!(mode(&home.join("music")), 0o750);
        assert_eq!(mode(&home.join("music/song.mp3")), 0o640);
        assert_eq!(mode(&home.join("run.sh")), 0o640);
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn a_private_folder_keeps_its_modes_and_the_owner_is_its_user() {
        let (uid, gid) = me();
        let root = temp("private");
        let saves = root.join("apps/dev.example.game");
        fs::create_dir_all(&saves).unwrap();
        fs::write(saves.join("slot1"), "x").unwrap();
        fs::set_permissions(saves.join("slot1"), fs::Permissions::from_mode(0o640)).unwrap();
        fix_tree(&saves, &Rule { gid, ..Rule::private(uid) }).unwrap();
        assert_eq!(mode(&saves), 0o700);
        assert_eq!(mode(&saves.join("slot1")), 0o640);
        assert_eq!(fs::metadata(&saves).unwrap().uid(), uid);
        let _ = fs::remove_dir_all(&root);
    }
}
