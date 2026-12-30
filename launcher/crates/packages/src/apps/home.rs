//! Upgrade from the profile-wide HOME to an app's private HOME. The previous
//! layout reset owners to 1000 at boot. Only import names specific to this
//! package and leave the originals available in /home for older releases.

use crate::files as rfs;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

const DIR: i32 = libc::O_DIRECTORY | libc::O_NOFOLLOW;

/// Only a package that already had saves on this profile can have legacy state.
pub fn prepare(
    saves: &Path,
    user: &gizlet_base::users::Credentials,
    existing: bool,
    title: &str,
) -> io::Result<PathBuf> {
    let home = saves.join(".home");
    if existing && matches!(home.symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound) {
        let profile = saves
            .parent()
            .and_then(Path::parent)
            .ok_or_else(|| io::Error::other("missing profile"))?;
        migrate(&profile.join("home"), saves, user.uid, title, rfs::DATA_RESERVE)?;
    }
    if gizlet_base::users::is_root() {
        gizlet_base::ownership::make_dir(&home, user.uid, user.gid, 0o700)?;
    } else {
        match fs::DirBuilder::new().mode(0o700).create(&home) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        let dir = File::from(rfs::open_at(libc::AT_FDCWD, &home, DIR)?);
        dir.set_permissions(fs::Permissions::from_mode(0o700))?;
    }
    Ok(home)
}

/// Match `dev.example.player` or `player`, including `.playerrc` and `player.ini`.
/// Do not seed every package with shell, sound or other shared configuration.
fn belongs_to(keys: &[&str], name: &OsStr, dotfile: bool) -> bool {
    let Some(name) = name.to_str() else { return false };
    let name = if dotfile {
        let Some(stem) = name.strip_prefix('.') else {
            return false;
        };
        stem
    } else {
        name
    }
    .to_lowercase();
    if dotfile
        && matches!(
            name.as_str(),
            "config" | "local" | "cache" | "ssh" | "profile" | "asoundrc" | "bashrc" | "gnupg"
        )
    {
        return false;
    }
    keys.iter().filter(|key| !key.is_empty()).any(|key| {
        matches!(
            name.strip_prefix(*key),
            Some("" | "rc" | ".ini" | ".cfg" | ".conf" | ".json" | ".toml" | ".sav")
        )
    })
}

fn cleared_marker(id: &str) -> String {
    format!(".home-cleared-{id}")
}

/// An explicit clear wins over legacy state, including before an app's first
/// launch after OTA. Keep this outside the saved files and their ZIP backups.
pub fn record_clear(apps: RawFd, id: &str) -> io::Result<()> {
    if !gizlet_base::names::is_valid_id(id) {
        return Err(io::Error::other("invalid app ID"));
    }
    let marker = cleared_marker(id);
    match rfs::create_private_new_at(apps, &marker) {
        Ok(file) => file.sync_all()?,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && rfs::stat_at(apps, &marker)?.file => {}
        Err(e) => return Err(e),
    }
    rfs::sync(apps)
}

/// Stage in the profile's root-owned `apps` directory, outside the writable
/// saves. Serialize first launches so a retry can clean up an interrupted copy.
pub(super) fn migrate(legacy: &Path, saves: &Path, uid: u32, title: &str, reserve: u64) -> io::Result<bool> {
    let Some(id) = saves
        .file_name()
        .and_then(OsStr::to_str)
        .filter(|id| gizlet_base::names::is_valid_id(id))
    else {
        return Err(io::Error::other("invalid app save folder"));
    };
    let parent = saves.parent().ok_or_else(|| io::Error::other("missing apps folder"))?;
    let apps = File::from(rfs::open_at(libc::AT_FDCWD, parent, DIR)?);
    apps.lock()?;
    match rfs::stat_at(apps.as_raw_fd(), cleared_marker(id)) {
        Ok(_) => return Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let dir = rfs::open_at(apps.as_raw_fd(), id, DIR)?;
    match rfs::stat_at(dir.as_raw_fd(), ".home") {
        Ok(_) => return Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let tmp = format!(".home.migrating-{id}");
    match rfs::remove(apps.as_raw_fd(), &tmp) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let root = match rfs::open_at(libc::AT_FDCWD, legacy, DIR) {
        Ok(root) => root,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    let dev = rfs::fstat(root.as_raw_fd())?.dev;
    let stage = parent.join(&tmp);
    let budget = Budget {
        reserve,
        dev,
        disk: apps.as_raw_fd(),
    };
    let result = (|| {
        let title = title.trim().to_lowercase();
        let keys = [id, id.rsplit('.').next().unwrap_or(id), title.as_str()];
        let mut made = false;
        // SDL_GetPrefPath uses <organization>/<game>. Unity puts the same
        // pair beneath unity3d and Godot uses godot/app_userdata/<game>.
        // Walk names from the old home, never paths supplied by the manifest.
        let mut pending = vec![(PathBuf::new(), false)];
        while let Some((base, nested)) = pending.pop() {
            let mut src = root.try_clone()?;
            for part in base.iter() {
                src = rfs::open_at(src.as_raw_fd(), part, DIR)?;
                if rfs::fstat(src.as_raw_fd())?.dev != dev {
                    return Err(io::Error::other("legacy settings changed filesystem"));
                }
            }
            let here = src.as_raw_fd();
            let top = base.as_os_str().is_empty();
            for name in rfs::names_raw(here)? {
                let st = rfs::stat_at(here, &name)?;
                if st.dev != dev || !(st.dir || st.file) {
                    continue;
                }
                let child = base.join(&name);
                if st.dir {
                    match child.to_str() {
                        Some(".config" | ".local/share" | ".local/state" | ".config/unity3d") => {
                            pending.push((child, true));
                            continue;
                        }
                        Some(".local" | ".local/share/godot" | ".local/share/godot/app_userdata") => {
                            pending.push((child, false));
                            continue;
                        }
                        _ => {}
                    }
                }
                if base == Path::new(".local") || base == Path::new(".local/share/godot") {
                    continue;
                }
                if !belongs_to(&keys, &name, top) {
                    if nested && st.dir {
                        pending.push((child, false));
                    }
                    continue;
                }
                if !made {
                    budget.check(1)?;
                    fs::DirBuilder::new().mode(0o700).create(&stage)?;
                    made = true;
                }
                let mut path = stage.clone();
                for part in base.iter() {
                    path.push(part);
                    if !path.is_dir() {
                        budget.check(1)?;
                        fs::DirBuilder::new().mode(0o700).create(&path)?;
                    }
                }
                budget.copy(here, &name, &path, 0)?;
            }
        }
        if !made {
            return Ok(false);
        }
        // Keep the staging root private until all nested files and directories
        // have their final owner and their contents are on disk. Only then can
        // the presence of .home mean the migration finished.
        let staged = rfs::open_at(apps.as_raw_fd(), &tmp, DIR)?;
        finish_stage(staged.as_raw_fd(), uid, 0)?;
        budget.check(0)?;
        rfs::rename_noreplace_at(apps.as_raw_fd(), &tmp, &format!("{id}/.home"))?;
        let published = rfs::sync(dir.as_raw_fd());
        rfs::sync(apps.as_raw_fd())?;
        published?;
        Ok(true)
    })();
    if result.is_err() {
        let _ = rfs::remove(apps.as_raw_fd(), &tmp);
    }
    result
}

/// Sync children before their parents, including the XDG and organization
/// directories above the copied tree. A failure leaves the old home intact.
fn finish_stage(fd: RawFd, uid: u32, depth: usize) -> io::Result<()> {
    let stat = rfs::fstat(fd)?;
    if stat.dir {
        // The deepest allowed copy has 64 components below its base.
        if depth > 64 + 4 {
            return Err(io::Error::other("legacy settings nested too deep"));
        }
        for name in rfs::names_raw(fd)? {
            let child = rfs::open_at(fd, name, libc::O_NOFOLLOW | libc::O_NONBLOCK)?;
            finish_stage(child.as_raw_fd(), uid, depth + 1)?;
        }
    } else if !stat.file {
        return Err(io::Error::other("unexpected entry in staged app home"));
    }
    if gizlet_base::users::is_root() && unsafe { libc::fchown(fd, uid, uid) } != 0 {
        return Err(io::Error::last_os_error());
    }
    rfs::sync(fd)
}

struct Budget {
    reserve: u64,
    dev: u64,
    disk: RawFd,
}

impl Budget {
    fn check(&self, bytes: u64) -> io::Result<()> {
        rfs::require_space(self.disk, bytes, self.reserve)
    }

    /// Open each source component without following links. Only regular data
    /// and folders are copied. A failed or short copy leaves the upgrade pending.
    fn copy(&self, from: RawFd, name: &OsStr, to: &Path, depth: usize) -> io::Result<()> {
        let stat = rfs::stat_at(from, name)?;
        if stat.dev != self.dev || !(stat.file || stat.dir) {
            return Ok(());
        }
        let flags = if stat.dir {
            DIR
        } else {
            libc::O_NOFOLLOW | libc::O_NONBLOCK
        };
        let src = rfs::open_at(from, name, flags)?;
        let now = rfs::fstat(src.as_raw_fd())?;
        if (stat.dev, stat.ino) != (now.dev, now.ino) {
            return Err(io::Error::other("legacy settings changed during migration"));
        }
        let dest = to.join(name);
        if now.dir {
            if depth >= 64 {
                return Err(io::Error::other("legacy settings nested too deep"));
            }
            self.check(1)?;
            fs::DirBuilder::new().mode(0o700).create(&dest)?;
            for child in rfs::names_raw(src.as_raw_fd())? {
                self.copy(src.as_raw_fd(), &child, &dest, depth + 1)?;
            }
        } else if now.file {
            self.check(now.size.max(1))?;
            let file = File::create_new(dest)?;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
            let mut source = File::from(src).take(now.size);
            let mut out = rfs::ReservedWriter::new(&file, self.reserve);
            if io::copy(&mut source, &mut out)? != now.size || source.get_ref().metadata()?.len() != now.size {
                return Err(io::Error::other("legacy settings changed during migration"));
            }
            std::io::Write::flush(&mut out)?;
        }
        Ok(())
    }
}
