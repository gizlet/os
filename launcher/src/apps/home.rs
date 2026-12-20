//! Upgrade from the profile-wide HOME to an app's private HOME. The previous
//! layout reset owners to 1000 at boot. Only import names specific to this
//! package and leave the originals available in /home for older releases.

use crate::remote::fs as rfs;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

const BLOCK: u64 = 4096;
const MAX_COPY: u64 = 64 << 20;
const DIR: i32 = libc::O_DIRECTORY | libc::O_NOFOLLOW;

/// Only a package that already had saves on this profile can have legacy state.
pub(super) fn prepare(saves: &Path, user: &crate::accounts::Credentials, existing: bool) -> io::Result<PathBuf> {
    let home = saves.join(".home");
    if existing && matches!(home.symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound) {
        let profile = saves
            .parent()
            .and_then(Path::parent)
            .ok_or_else(|| io::Error::other("missing profile"))?;
        migrate(&profile.join("home"), saves, user.uid, MAX_COPY, rfs::DATA_RESERVE)?;
    }
    if crate::accounts::is_root() {
        crate::layout::make_dir(&home, user.uid, user.gid, 0o700)?;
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
fn belongs_to(id: &str, name: &OsStr, dotfile: bool) -> bool {
    let Some(name) = name.to_str() else { return false };
    let name = if dotfile {
        let Some(stem) = name.strip_prefix('.') else {
            return false;
        };
        stem
    } else {
        name
    }
    .to_ascii_lowercase();
    if dotfile
        && matches!(
            name.as_str(),
            "config" | "local" | "cache" | "ssh" | "profile" | "asoundrc" | "bashrc" | "gnupg"
        )
    {
        return false;
    }
    [id, id.rsplit('.').next().unwrap_or(id)].iter().any(|key| {
        matches!(
            name.strip_prefix(*key),
            Some("" | "rc" | ".ini" | ".cfg" | ".conf" | ".json" | ".toml" | ".sav")
        )
    })
}

/// Stage in the profile's root-owned `apps` directory, outside the writable
/// saves. Serialize first launches so a retry can clean up an interrupted copy.
pub(super) fn migrate(legacy: &Path, saves: &Path, uid: u32, max: u64, reserve: u64) -> io::Result<bool> {
    let Some(id) = saves
        .file_name()
        .and_then(OsStr::to_str)
        .filter(|id| super::is_valid_id(id))
    else {
        return Err(io::Error::other("invalid app save folder"));
    };
    let parent = saves.parent().ok_or_else(|| io::Error::other("missing apps folder"))?;
    let apps = File::from(rfs::open_at(libc::AT_FDCWD, parent, DIR)?);
    apps.lock()?;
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
    let mut budget = Budget {
        remaining: max,
        reserve,
        dev,
        disk: apps.as_raw_fd(),
    };
    let result = (|| {
        let mut made = false;
        'paths: for base in ["", ".config", ".local/share", ".local/state"] {
            let mut src = root.try_clone()?;
            for part in Path::new(base).iter() {
                match rfs::open_at(src.as_raw_fd(), part, DIR) {
                    Ok(next) if rfs::fstat(next.as_raw_fd())?.dev == dev => src = next,
                    Ok(_) => continue 'paths,
                    Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR | libc::ELOOP)) => {
                        continue 'paths
                    }
                    Err(e) => return Err(e),
                }
            }
            for name in rfs::names_raw(src.as_raw_fd())? {
                if !belongs_to(id, &name, base.is_empty()) {
                    continue;
                }
                if !made {
                    budget.charge(0)?;
                    fs::DirBuilder::new().mode(0o700).create(&stage)?;
                    made = true;
                }
                let mut path = stage.clone();
                for part in Path::new(base).iter() {
                    path.push(part);
                    if !path.is_dir() {
                        budget.charge(0)?;
                        fs::DirBuilder::new().mode(0o700).create(&path)?;
                    }
                }
                budget.copy(src.as_raw_fd(), &name, &path, 0)?;
            }
        }
        if !made {
            return Ok(false);
        }
        if crate::accounts::is_root() {
            crate::layout::fix_tree(&stage, &crate::layout::Rule::private(uid))?;
        }
        budget.check(0)?;
        rfs::rename_noreplace_at(apps.as_raw_fd(), &tmp, &format!("{id}/.home"))?;
        Ok(true)
    })();
    if result.is_err() {
        let _ = rfs::remove(apps.as_raw_fd(), &tmp);
    }
    match result {
        Err(e) if e.kind() == io::ErrorKind::FileTooLarge => {
            eprintln!(
                "gizlet: {id} legacy settings exceed {} MiB and remain in /home",
                max >> 20
            );
            Ok(false)
        }
        other => other,
    }
}

struct Budget {
    remaining: u64,
    reserve: u64,
    dev: u64,
    disk: RawFd,
}

impl Budget {
    fn check(&self, bytes: u64) -> io::Result<()> {
        if rfs::space_of(self.disk)?.free < self.reserve.saturating_add(bytes) {
            return Err(io::Error::from_raw_os_error(libc::ENOSPC));
        }
        Ok(())
    }

    fn charge(&mut self, bytes: u64) -> io::Result<()> {
        let allocation = bytes.div_ceil(BLOCK).max(1).saturating_mul(BLOCK);
        self.remaining = self
            .remaining
            .checked_sub(allocation)
            .ok_or(io::ErrorKind::FileTooLarge)?;
        self.check(allocation)
    }

    /// Open each source component without following links. Only regular data
    /// and folders are copied. A failed or short copy leaves the upgrade pending.
    fn copy(&mut self, from: RawFd, name: &OsStr, to: &Path, depth: usize) -> io::Result<()> {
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
            self.charge(0)?;
            fs::DirBuilder::new().mode(0o700).create(&dest)?;
            for child in rfs::names_raw(src.as_raw_fd())? {
                self.copy(src.as_raw_fd(), &child, &dest, depth + 1)?;
            }
        } else if now.file {
            self.charge(now.size)?;
            let mut file = File::create_new(dest)?;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
            if io::copy(&mut File::from(src).take(now.size + 1), &mut file)? != now.size {
                return Err(io::Error::other("legacy settings changed during migration"));
            }
        }
        Ok(())
    }
}
