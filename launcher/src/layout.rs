//! Owners and modes on the data partition, so apps and services run without
//! root: each reaches only its own folders, the current profile's shared
//! `home/` and what every program may read.
//!
//! | Path | Owner and mode |
//! | --- | --- |
//! | `device/`, `packages/`, `packages/apps/`, `packages/services/`, `runtime/`, `launcher-releases/`, `ota/`, `cache/`, `cache/apps/`, `user-assets/`, `rom-cache/` | root 0711 |
//! | `packages/apps/<id>/`, `packages/services/<id>/`, the Launcher releases | root, folders 0755, files 0755 when executable, else 0644 |
//! | `user-assets/<id>/<slot>/`, `rom-cache/<id>/` | root, folders 0755, files 0644 (never executable) |
//! | `store/`, `settings/`, `inbox/`, `print/`, `downloads/` | root 0700 |
//! | `/data/profiles/`, `profiles/<p>/launcher/` | root 0700 |
//! | `profiles/<p>/`, `profiles/<p>/apps/`, `profiles/<p>/services/` | root 0711 |
//! | `profiles/<p>/apps/<id>/`, `profiles/<p>/services/<id>/`, `cache/apps/<id>/`, `shared/<id>/` | the package's user, 0700 |
//! | `profiles/<p>/home/` | 1000:1000, folders 0750, files 0640 (read-only and non-executable for apps) |
//!
//! Every boot, `gizlet service boot` makes the partition so ([`prepare`]),
//! before services and apps start: a rollback to an older Launcher, files
//! root copies in over ssh, or a desktop app from before this leave things
//! root's. It only changes what is wrong, walks with `lstat`, never follows a
//! symbolic link or enters another filesystem, and leaves device nodes and
//! hard-linked files alone.

use crate::accounts::{self, Table, HOME_GID, HOME_UID};
use crate::apps::{self, Library};
use std::collections::{BTreeSet, VecDeque};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Written once this boot's [`prepare`] has run.
pub const READY: &str = "/run/gizlet/unprivileged.ready";
/// Apps find `gizlet` here first: the CLI of the Launcher release this boot runs.
pub const CLI_DIR: &str = "/run/gizlet/bin";
/// Each app's own root filesystem is mounted at `<ROOTFS_DIR>/<id>` while it runs.
pub const ROOTFS_DIR: &str = "/run/gizlet-rootfs";
/// Deeper folders are left as they are.
const MAX_DEPTH: usize = 128;

/// How a tree's folders and files below its top should be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Modes {
    /// As they are; only the owner changes.
    Keep,
    /// Preserve only the assigned subordinate owners inside this app's overlay.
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

/// Makes the data partition and `/run` ready for apps and services without
/// root, whatever left them otherwise: UIDs for the installed packages,
/// their accounts, and the owners and modes of the table above. A problem
/// with one path does not stop the others; each is reported on standard error.
pub fn prepare(library: &Library) {
    // First what an install or uninstall cut short, so a package an older
    // installer left aside (0700) is back in place before its modes are fixed.
    match library.lock_waiting() {
        Ok(_lock) => library.recover(),
        Err(e) => eprintln!("gizlet: cannot finish what an install cut short: {e}"),
    }
    let mut problems = Vec::new();
    let mut note = |what: &Path, result: io::Result<Fixed>| match result {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => problems.push(format!("{}: {e}", what.display())),
    };
    let prefix = library.prefix();
    let device = library.device_dir();
    let installed = known_ids(library);
    let ids: Vec<&str> = installed.iter().map(String::as_str).collect();
    let table = match accounts::assign(prefix, &ids) {
        Ok(table) => table,
        Err(e) => {
            eprintln!("gizlet: cannot give the installed apps and services their users: {e}");
            Table::read(prefix).unwrap_or_default()
        }
    };
    note(&device, fix_dir(&device, 0, 0, 0o711));
    for name in ["packages", "packages/apps", "packages/services", "packages/runtimes", "runtime", "launcher-releases", "ota", "cache", "cache/apps", "shared", "user-assets", "rom-cache"] {
        let dir = device.join(name);
        note(&dir, fix_dir(&dir, 0, 0, 0o711));
    }
    for app_dir in subfolders(&device.join("user-assets")) {
        note(&app_dir, fix_dir(&app_dir, 0, 0, 0o711));
        for slot_dir in subfolders(&app_dir) {
            note(&slot_dir, fix_tree(&slot_dir, &Rule::read_only_asset()));
        }
    }
    // `.zip` ROM caches under `device/rom-cache/<id>/` stay strictly under root-owned ancestors (0755/0644).
    for app_dir in subfolders(&device.join("rom-cache")) {
        note(&app_dir, fix_tree(&app_dir, &Rule::read_only_asset()));
    }
    for name in ["store", "settings", "inbox", "print", "downloads"] {
        let dir = device.join(name);
        note(&dir, fix_dir(&dir, 0, 0, 0o700));
    }
    for root in [library.legacy_apps_dir(), library.services_dir(), library.runtimes_dir(), device.join("launcher-releases")] {
        for dir in subfolders(&root) {
            note(&dir, fix_tree(&dir, &Rule::package()));
        }
    }
    for generation in subfolders(&device.join("ota")) {
        note(&generation, fix_dir(&generation, 0, 0, 0o711));
        let launcher = generation.join("launcher");
        note(&launcher, fix_tree(&launcher, &Rule::package()));
    }
    for dir in subfolders(&device.join("cache/apps")).into_iter().chain(subfolders(&device.join("shared"))) {
        if let Some(uid) = dir.file_name().and_then(|n| table.get(&n.to_string_lossy())) {
            note(&dir, fix_tree(&dir, &Rule::private(uid)));
        }
    }
    let profiles = prefix.join("profiles");
    note(&profiles, fix_dir(&profiles, 0, 0, 0o700));
    for profile in subfolders(&profiles) {
        note(&profile, profile_folders(&profile).map(|()| Fixed::default()));
        let home = profile.join("home");
        note(&home, fix_tree(&home, &Rule::home()));
        for kind in ["apps", "services"] {
            for dir in subfolders(&profile.join(kind)) {
                if let Some(uid) = dir.file_name().and_then(|n| table.get(&n.to_string_lossy())) {
                    let mut rule = Rule::private(uid);
                    if kind == "apps" && dir.file_name().and_then(|n| n.to_str()) == Some(crate::desktop_userns::APP) {
                        rule.modes = Modes::Desktop;
                    }
                    note(&dir, fix_tree(&dir, &rule));
                }
            }
        }
    }
    // The Runtime apps and services run with, which SuperTux also binds into its own tree.
    for path in [Path::new("/run/gizlet-ota-runtime").to_path_buf(), device.join("runtime/1-current"), device.join("runtime/1")] {
        if let Err(e) = readable(&path, &device) {
            problems.push(format!("{}: {e}", path.display()));
        }
    }
    if let Err(e) = run_files() {
        problems.push(e);
    }
    if let Err(e) = private_devices(&PRIVATE_DEVICES.map(Path::new)) {
        problems.push(e);
    }
    if let Err(e) = ping_groups(Path::new(PING_GROUP_RANGE)) {
        problems.push(format!("{PING_GROUP_RANGE}: {e}"));
    }
    for problem in problems {
        eprintln!("gizlet: cannot fix the owner or mode of {problem}");
    }
}

/// The groups that may open unprivileged ICMP sockets, as `ping` does.
const PING_GROUP_RANGE: &str = "/proc/sys/net/ipv4/ping_group_range";

/// Lets every app and service group ping, as TailSplit does for its direct
/// pings, unless the file `range` already lets every group of theirs.
fn ping_groups(range: &Path) -> io::Result<()> {
    let text = match fs::read_to_string(range) {
        Ok(text) => text,
        // A kernel without IPv4 ping sockets.
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let mut numbers = text.split_whitespace().map(|n| n.parse::<u64>().ok());
    if let (Some(Some(low)), Some(Some(high))) = (numbers.next(), numbers.next()) {
        if low <= u64::from(accounts::FIRST_UID) && high >= u64::from(accounts::LAST_UID) {
            return Ok(());
        }
    }
    fs::write(range, "0 2147483647\n")
}

/// Makes `path`, a folder of the Runtime, and the folders that lead to it
/// from `within`, reachable to every user: each folder on the way gets
/// search permission, and the folder itself read permission too, when it
/// lacks them. Links on the way are followed; these are root's own. A
/// read-only filesystem, as a mounted image is, is left as it is; a path
/// not there, or that leads outside `within`, is no problem.
fn readable(path: &Path, within: &Path) -> io::Result<()> {
    let target = match fs::canonicalize(path) {
        Ok(target) => target,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let within = fs::canonicalize(within).unwrap_or_else(|_| within.to_path_buf());
    let mut on_the_way: Vec<&Path> = target.ancestors().take_while(|dir| dir.starts_with(&within)).collect();
    on_the_way.reverse();
    for dir in on_the_way {
        let meta = fs::symlink_metadata(dir)?;
        if !meta.is_dir() {
            continue;
        }
        let wanted = if dir == target { 0o055 } else { 0o011 };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = meta.permissions().mode() & 0o7777;
            if mode & wanted != wanted {
                match accounts::set_mode(dir, mode | wanted) {
                    Ok(()) => {}
                    Err(e) if e.raw_os_error() == Some(libc::EROFS) => {}
                    Err(e) => return Err(e),
                }
            }
        }
    }
    Ok(())
}

/// The devices only root may open, which apps must never reach: `/dev/uinput` makes input
/// devices, and `/dev/gizlet-osd` shows the install confirmation above an app, which an app
/// that can write presses into a controller must not be able to see (see [`crate::confirm`]).
pub const PRIVATE_DEVICES: [&str; 2] = ["/dev/uinput", "/dev/gizlet-osd"];

/// Makes each of `devices` that is a character device root's, 0600, when it is not: the base's
/// udev rules may open them to a group. Run at boot and before every app starts. A device not
/// there, or anything that is not a character device, is left alone.
pub fn private_devices(devices: &[&Path]) -> Result<(), String> {
    #[cfg(unix)]
    for &device in devices {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        let Ok(meta) = fs::symlink_metadata(device) else { continue };
        if !meta.file_type().is_char_device() || (meta.uid() == 0 && meta.gid() == 0 && meta.mode() & 0o7777 == 0o600) {
            continue;
        }
        std::os::unix::fs::lchown(device, Some(0), Some(0))
            .and_then(|()| accounts::set_mode(device, 0o600))
            .map_err(|e| format!("{}: {e}", device.display()))?;
    }
    #[cfg(not(unix))]
    let _ = devices;
    Ok(())
}

/// [`prepare`] once a boot, before the first app runs: at boot
/// `gizlet service boot` has run it, unless an app starts first.
pub fn ensure_prepared(library: &Library) {
    if Path::new(READY).exists() {
        return;
    }
    let _ = fs::create_dir_all("/run/gizlet");
    let Ok(lock) = fs::File::options().create(true).truncate(false).write(true).open("/run/gizlet/unprivileged.lock") else { return };
    let _ = lock.lock();
    if !Path::new(READY).exists() {
        prepare(library);
        let _ = fs::write(READY, "");
    }
}

/// [`prepare`] now, as every boot does, and marks this boot prepared.
pub fn prepare_now(library: &Library) {
    let _ = fs::create_dir_all("/run/gizlet");
    let lock = fs::File::options().create(true).truncate(false).write(true).open("/run/gizlet/unprivileged.lock");
    if let Ok(lock) = &lock {
        let _ = lock.lock();
    }
    prepare(library);
    let _ = fs::write(READY, "");
}

/// The IDs of the installed apps and services, by their folders, and of
/// those whose saves or state a profile keeps after an uninstall: an app
/// uninstalled before this OS and installed again later finds them its own.
fn known_ids(library: &Library) -> Vec<String> {
    let profiles = library.prefix().join("profiles");
    let kept = subfolders(&profiles).into_iter().flat_map(|profile| [profile.join("apps"), profile.join("services")]);
    let mut roots = vec![
        library.legacy_apps_dir(),
        library.services_dir(),
        library.device_dir().join("shared"),
    ];
    if let Some(tf1) = library.tf1() {
        roots.push(tf1.apps_public_dir());
        roots.push(tf1.shared_public_dir());
    }
    let mut ids: Vec<String> = roots
        .into_iter()
        .chain(kept)
        .flat_map(|root| subfolders(&root))
        .filter_map(|dir| dir.file_name().map(|n| n.to_string_lossy().into_owned()))
        .filter(|id| apps::is_valid_id(id))
        .collect();
    // Also discover any user-renamed directories or pending `.gzl` packages on TF1.
    for app in library.scan() {
        if apps::is_valid_id(&app.manifest.id) {
            ids.push(app.manifest.id);
        }
    }
    ids.sort();
    ids.dedup();
    ids
}

/// The folders in `dir` whose names do not start with a dot, links left out.
fn subfolders(dir: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.') && e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect();
    found.sort();
    found
}

/// What apps need in `/run`: the `gizlet` that reaches this boot's CLI, the
/// Launcher release this boot selected readable to older base systems'
/// `/usr/bin/gizlet`, and the folders of brokers and confirmations.
fn run_files() -> Result<(), String> {
    let run = Path::new("/run/gizlet");
    fs::create_dir_all(run).map_err(at(run))?;
    fix_dir(run, 0, 0, 0o755).map_err(at(run))?;
    let active = Path::new("/run/gizlet-launcher-release");
    if active.is_file() {
        accounts::set_mode(active, 0o644).map_err(at(active))?;
    }
    link_cli().map_err(at(Path::new(CLI_DIR)))
}

/// Says which path an error is about.
fn at(path: &Path) -> impl FnOnce(io::Error) -> String + '_ {
    move |e| format!("{}: {e}", path.display())
}

/// Points `<CLI_DIR>/gizlet` at the program running now, this boot's CLI.
fn link_cli() -> io::Result<()> {
    let exe = std::env::current_exe()?.canonicalize()?;
    let dir = Path::new(CLI_DIR);
    fs::create_dir_all(dir)?;
    fix_dir(dir, 0, 0, 0o755)?;
    let link = dir.join("gizlet");
    if fs::read_link(&link).is_ok_and(|to| to == exe) {
        return Ok(());
    }
    let tmp = dir.join(".gizlet.new");
    let _ = fs::remove_file(&tmp);
    #[cfg(unix)]
    std::os::unix::fs::symlink(&exe, &tmp)?;
    fs::rename(&tmp, &link)
}

/// `PATH` for an app: [`CLI_DIR`] first, so `gizlet` reaches this boot's CLI
/// even where the base's `/usr/bin/gizlet` predates apps without root.
pub fn app_path() -> std::ffi::OsString {
    let rest = std::env::var_os("PATH").unwrap_or_else(|| "/usr/sbin:/usr/bin:/sbin:/bin".into());
    let mut path = std::ffi::OsString::from(CLI_DIR);
    for part in std::env::split_paths(&rest) {
        if part != Path::new(CLI_DIR) {
            path.push(":");
            path.push(part);
        }
    }
    path
}

/// An app's own root filesystem, mounted read-only at `<ROOTFS_DIR>/<id>`
/// while it runs and unmounted (lazily) once it ends.
pub struct Rootfs {
    path: PathBuf,
    users: Users,
}

impl Rootfs {
    /// Loop-mounts the SquashFS image `image` (`ro,nodev,nosuid`) for the app `id`. Runs of the
    /// same app at once share the mount: the first mounts it, the last unmounts it.
    pub fn mount(id: &str, image: &Path) -> Result<Rootfs, String> {
        if !apps::is_valid_id(id) {
            return Err(format!("{id:?} is not an app ID"));
        }
        let regular = fs::symlink_metadata(image).is_ok_and(|m| m.file_type().is_file());
        if !regular {
            return Err(format!("{} is not a file in the package", image.display()));
        }
        let base = Path::new(ROOTFS_DIR);
        accounts::create_traversable_parents(base).map_err(at(base))?;
        fs::create_dir_all(base).map_err(at(base))?;
        fix_dir(base, 0, 0, 0o755).map_err(at(base))?;
        let path = base.join(id);
        let locks = base.join(".locks");
        accounts::create_private_dir(&locks).map_err(at(&locks))?;
        // The mutex is held until it is mounted: two runs at once never both mount it.
        let (users, first, mutex) = Users::join(&locks, id).map_err(at(&locks))?;
        if first || !mounted(&path) {
            // Left by a run that ended without unmounting it: the package may have changed since.
            if mounted(&path) {
                unmount_blocking(&path);
            }
            make_dir(&path, 0, 0, 0o755).map_err(at(&path))?;
            let mut mount_cmd = std::process::Command::new("mount");
            mount_cmd
                .args(["-t", "squashfs", "-o", "loop,ro,nodev,nosuid"])
                .arg(image)
                .arg(&path)
                .stdin(std::process::Stdio::null());
            let status = crate::process::isolate_child(&mut mount_cmd)
                .status()
                .map_err(|e| format!("cannot run mount: {e}"))?;
            if !status.success() || !mounted(&path) {
                return Err(format!("cannot mount {} at {} ({status})", image.display(), path.display()));
            }
        }
        // Release the join mutex before validation: if validation fails, dropping `rootfs` calls
        // `Users::leave()`, which locks the same mutex to unmount cleanly.
        drop(mutex);
        let rootfs = Rootfs { path, users };
        verify_readable_mount(&rootfs.path)?;
        Ok(rootfs)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Hands the mount of an app gone to the background to a process of its own, which keeps it
    /// until the app's process `pid` ends and then unmounts it if no other run uses it: the run
    /// that started the app ends now. Waits until that process has joined the app's runs.
    pub fn keep_for(self, id: &str, pid: u32) -> io::Result<()> {
        use std::io::Read;
        use std::os::unix::process::CommandExt;
        let mut keeper_cmd = std::process::Command::new(std::env::current_exe()?);
        keeper_cmd
            .args([KEEP_ROOTFS, id, &pid.to_string()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .process_group(0);
        let mut keeper = crate::process::isolate_fds(&mut keeper_cmd).spawn()?;
        let mut ready = [0u8; 1];
        let joined = keeper.stdout.take().map(|mut out| out.read(&mut ready).unwrap_or(0) == 1).unwrap_or(false);
        // This run leaves without unmounting: the keeper holds the app's share now.
        std::mem::forget(self);
        if joined { Ok(()) } else { Err(io::Error::other("the process keeping the root filesystem did not start")) }
    }
}

/// The CLI's own entry that keeps an app's root filesystem while it is in the background.
pub const KEEP_ROOTFS: &str = "--keep-rootfs";

/// `--keep-rootfs ID PID`: joins the runs of app ID's root filesystem, says so on standard output,
/// waits until process PID has ended, then leaves, unmounting it if no other run uses it.
pub fn keep_rootfs(id: &str, pid: u32) -> io::Result<()> {
    use std::io::Write;
    if !apps::is_valid_id(id) {
        return Err(io::Error::other(format!("{id:?} is not an app ID")));
    }
    let base = Path::new(ROOTFS_DIR);
    let (users, _, mutex) = Users::join(&base.join(".locks"), id)?;
    drop(mutex);
    let rootfs = Rootfs { path: base.join(id), users };
    let mut out = std::io::stdout();
    out.write_all(b"1")?;
    out.flush()?;
    // Standard output is the run's pipe, which ends with it.
    unsafe { libc::close(1) };
    wait_gone(pid);
    drop(rootfs);
    Ok(())
}

/// Waits until process `pid` has ended.
fn wait_gone(pid: u32) {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: pidfd_open takes a PID and flags.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::c_int, 0) } as libc::c_int;
        if fd >= 0 {
            let mut poll = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            while unsafe { libc::poll(&mut poll, 1, -1) } < 0 {}
            unsafe { libc::close(fd) };
            return;
        }
    }
    while unsafe { libc::kill(pid as libc::pid_t, 0) } == 0 {
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}

impl Drop for Rootfs {
    fn drop(&mut self) {
        // Only the last run of the app unmounts: the others still use it. It holds the mutex
        // meanwhile, so a run starting now mounts afresh rather than use what goes.
        if let Some(_mutex) = self.users.leave() {
            unmount(&self.path);
        }
    }
}

/// The runs of one app that use its mounted root filesystem, counted with two locks in `dir`:
/// `<id>.users`, which each run holds shared while it runs, and `<id>.mutex`, held while one run
/// joins or leaves. Both are close-on-exec, so the app itself holds neither.
struct Users {
    mutex: PathBuf,
    users: fs::File,
}

impl Users {
    /// Joins the runs of `id`; true when no other run is there, so the mount is this run's to
    /// make; and the mutex, held until the file returned is dropped.
    fn join(dir: &Path, id: &str) -> io::Result<(Users, bool, fs::File)> {
        let mutex_path = dir.join(format!("{id}.mutex"));
        let mutex = Self::open(&mutex_path)?;
        mutex.lock()?;
        let users = Self::open(&dir.join(format!("{id}.users")))?;
        let first = users.try_lock().is_ok();
        users.lock_shared()?;
        Ok((Users { mutex: mutex_path, users }, first, mutex))
    }

    /// Leaves; when it was the last run, the mutex, held until dropped.
    fn leave(&self) -> Option<fs::File> {
        let mutex = Self::open(&self.mutex).ok()?;
        mutex.lock().ok()?;
        // A child this process forks holds its descriptors until it execs, which closes them:
        // another run's lock is held for good, so a short wait only rides out that moment.
        for _ in 0..20 {
            if self.users.try_lock().is_ok() {
                return Some(mutex);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        None
    }

    fn open(path: &Path) -> io::Result<fs::File> {
        fs::File::options().create(true).truncate(false).write(true).open(path)
    }
}

fn dev_of(path: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        fs::symlink_metadata(path).ok().map(|m| m.dev())
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// Whether a filesystem is mounted at `path`: it is on another device than its parent.
fn mounted(path: &Path) -> bool {
    match (dev_of(path), path.parent().and_then(dev_of)) {
        (Some(dev), Some(parent)) => dev != parent,
        _ => false,
    }
}

/// Default mount root for runner, runtime and payload SquashFS images.
pub const MNT_DIR: &str = "/run/gizlet/mnt";

pub fn mnt_dir() -> PathBuf {
    std::env::var_os("GIZLET_MNT_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(MNT_DIR))
}

/// Whether runtime `id` is currently loop-mounted under the runtime mount directory.
pub fn is_runtime_mounted(id: &str) -> bool {
    mounted(&mnt_dir().join(id))
}

/// Verifies that a mounted read-only SquashFS root directory is readable and
/// traversable by unprivileged apps (`mode & 0o055 == 0o055`, e.g. `0555` or `0755`).
pub(crate) fn verify_readable_mount(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = fs::symlink_metadata(path).map_err(at(path))?;
        if !meta.is_dir() {
            return Err(format!("{} is not a directory", path.display()));
        }
        let mode = meta.permissions().mode() & 0o7777;
        if mode & 0o055 != 0o055 {
            return Err(format!("{} has mode {:o}, which unprivileged apps cannot read", path.display(), mode));
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn mount_squashfs(image: &Path, path: &Path) -> Result<(), String> {
    let mut cmd = std::process::Command::new("mount");
    cmd.args(["-t", "squashfs", "-o", "loop,ro,nodev,nosuid"])
        .arg(image)
        .arg(path)
        .stdin(std::process::Stdio::null());
    let status = crate::process::isolate_child(&mut cmd)
        .status()
        .map_err(|e| format!("cannot run mount: {e}"))?;
    if !status.success() || !mounted(path) {
        return Err(format!("cannot mount {} at {} ({status})", image.display(), path.display()));
    }
    Ok(())
}

struct MountedRuntimeDir {
    id: String,
    path: PathBuf,
    users: Option<Users>,
}

struct MountedPayloadDir {
    path: PathBuf,
    real_mount: bool,
}

/// SquashFS mounts kept active while a Schema 3 runner app executes.
/// Cleaned up automatically on drop (or handed to `--keep-mounts` when backgrounded).
pub struct RunnerMounts {
    runtimes: Vec<MountedRuntimeDir>,
    payload: Option<MountedPayloadDir>,
    _locks: Vec<fs::File>,
}

impl RunnerMounts {
    fn prepare_base(library: &Library) -> Result<(bool, PathBuf, PathBuf), String> {
        let real_mount = cfg!(target_os = "linux") && accounts::is_root();
        let base = if real_mount {
            mnt_dir()
        } else {
            std::env::var_os("GIZLET_MNT_DIR").map(PathBuf::from).unwrap_or_else(|| library.prefix().join("run/mnt"))
        };
        if real_mount {
            accounts::create_traversable_parents(&base).map_err(at(&base))?;
            fs::create_dir_all(&base).map_err(at(&base))?;
            fix_dir(&base, 0, 0, 0o755).map_err(at(&base))?;
        } else {
            accounts::create_traversable_parents(&base).map_err(at(&base))?;
            fs::create_dir_all(&base).map_err(at(&base))?;
            accounts::set_mode(&base, 0o755).map_err(at(&base))?;
        }
        let locks_dir = base.join(".locks");
        if real_mount {
            accounts::create_private_dir(&locks_dir).map_err(at(&locks_dir))?;
        }
        Ok((real_mount, base, locks_dir))
    }

    fn mount_runtime_entry(
        &mut self,
        rt: &apps::App,
        real_mount: bool,
        base: &Path,
        locks_dir: &Path,
    ) -> Result<(), String> {
        if let Some(problem) = rt.manifest.rootfs_problem(Some(&rt.dir)) {
            return Err(problem);
        }
        let rootfs = rt.manifest.rootfs.as_deref().ok_or_else(|| format!("runtime {} has no rootfs", rt.id()))?;
        let image = rt.dir.join(rootfs);
        if !fs::symlink_metadata(&image).is_ok_and(|m| m.file_type().is_file()) {
            return Err(format!("{} is not a file in runtime {}", image.display(), rt.id()));
        }
        let path = base.join(rt.id());
        if real_mount {
            let (users, first, mutex) = Users::join(locks_dir, &format!("runtime-{}", rt.id())).map_err(at(locks_dir))?;
            if first || !mounted(&path) {
                if mounted(&path) {
                    unmount_blocking(&path);
                }
                make_dir(&path, 0, 0, 0o755).map_err(at(&path))?;
                mount_squashfs(&image, &path)?;
            }
            // Release the join mutex before validation so `RunnerMounts::drop` -> `Users::leave()`
            // cannot deadlock if `verify_readable_mount` rejects an unreadable SquashFS root.
            drop(mutex);
            self.runtimes.push(MountedRuntimeDir { id: rt.id().to_owned(), path: path.clone(), users: Some(users) });
            verify_readable_mount(&path)?;
        } else {
            fs::create_dir_all(&path).map_err(at(&path))?;
            accounts::set_mode(&path, 0o755).map_err(at(&path))?;
            self.runtimes.push(MountedRuntimeDir { id: rt.id().to_owned(), path, users: None });
        }
        Ok(())
    }

    fn mount_payload(
        &mut self,
        payload_image: Option<&Path>,
        real_mount: bool,
        base: &Path,
        pid: u32,
    ) -> Result<(), String> {
        let Some(image) = payload_image else {
            return Ok(());
        };
        if !fs::symlink_metadata(image).is_ok_and(|m| m.file_type().is_file()) {
            return Err(format!("{} is not a file in the package", image.display()));
        }
        let path = base.join(format!("payload-{pid}"));
        if real_mount {
            if mounted(&path) {
                unmount_blocking(&path);
            }
            make_dir(&path, 0, 0, 0o755).map_err(at(&path))?;
            mount_squashfs(image, &path)?;
            self.payload = Some(MountedPayloadDir { path: path.clone(), real_mount });
            verify_readable_mount(&path)?;
        } else {
            fs::create_dir_all(&path).map_err(at(&path))?;
            accounts::set_mode(&path, 0o755).map_err(at(&path))?;
            self.payload = Some(MountedPayloadDir { path, real_mount });
        }
        Ok(())
    }

    fn mount_transitive_runtimes(
        &mut self,
        library: &Library,
        initial: impl IntoIterator<Item = String>,
        runner: Option<&apps::App>,
        real_mount: bool,
        base: &Path,
        locks_dir: &Path,
    ) -> Result<Vec<apps::App>, String> {
        let mut deps: Vec<apps::App> = Vec::new();
        let mut seen_specs = BTreeSet::new();
        let mut expanded = BTreeSet::new();
        if let Some(runner) = runner {
            expanded.insert(runner.id().to_owned());
        }
        let mut queue: VecDeque<String> = initial.into_iter().collect();
        while let Some(spec) = queue.pop_front() {
            if !seen_specs.insert(spec.clone()) {
                continue;
            }
            let rt = if let Some(runner) = runner.filter(|r| library.runtime_matches_spec(r, &spec)) {
                runner.clone()
            } else if let Some(existing) = deps.iter().find(|d| library.runtime_matches_spec(d, &spec)) {
                existing.clone()
            } else {
                let (lock, loaded) = library.lock_and_load_runtime(&spec)?;
                self._locks.push(lock);
                let is_runner = runner.is_some_and(|r| r.id() == loaded.id());
                if !is_runner && !deps.iter().any(|d| d.id() == loaded.id()) {
                    self.mount_runtime_entry(&loaded, real_mount, base, locks_dir)?;
                    deps.push(loaded.clone());
                }
                loaded
            };
            if expanded.insert(rt.id().to_owned()) {
                for transitive in rt.manifest.runner.iter().chain(&rt.manifest.runtimes) {
                    queue.push_back(transitive.clone());
                }
            }
        }
        Ok(deps)
    }

    /// Acquires each runtime's shared lock BEFORE loading its manifest and mounts
    /// a native app's transitive `runtimes` SquashFS images atomically (without a `runner`).
    pub fn mount_native_runtimes(
        library: &Library,
        app: &apps::App,
    ) -> Result<(Vec<apps::App>, RunnerMounts), String> {
        let (real_mount, base, locks_dir) = Self::prepare_base(library)?;
        // Construct the guard up front so any error mid-way tears down earlier mounts and locks.
        let mut mounts = RunnerMounts { runtimes: Vec::new(), payload: None, _locks: Vec::new() };
        let deps = mounts.mount_transitive_runtimes(
            library,
            app.manifest.runtimes.iter().cloned(),
            None,
            real_mount,
            &base,
            &locks_dir,
        )?;
        Ok((deps, mounts))
    }

    /// Acquires each runtime's shared lock BEFORE loading its manifest and mounts the
    /// runner, transitive `runtimes`, and optional `payload` SquashFS images atomically.
    pub fn mount_app(
        library: &Library,
        app: &apps::App,
        payload_image: Option<&Path>,
        pid: u32,
    ) -> Result<(apps::App, Vec<apps::App>, RunnerMounts), String> {
        let Some(runner_spec) = app.manifest.runner.as_deref() else {
            return Err(format!("{} does not declare a runner", app.id()));
        };
        let (real_mount, base, locks_dir) = Self::prepare_base(library)?;
        // Construct the guard up front so any error mid-way tears down earlier mounts and locks.
        let mut mounts = RunnerMounts { runtimes: Vec::new(), payload: None, _locks: Vec::new() };

        let (runner_lock, runner) = library.lock_and_load_runtime(runner_spec)?;
        mounts._locks.push(runner_lock);
        if runner.manifest.entry.trim().is_empty() {
            return Err(format!("runner {} declares no entry", runner.id()));
        }
        mounts.mount_runtime_entry(&runner, real_mount, &base, &locks_dir)?;

        let deps = mounts.mount_transitive_runtimes(
            library,
            app.manifest.runtimes.iter().chain(&runner.manifest.runtimes).cloned(),
            Some(&runner),
            real_mount,
            &base,
            &locks_dir,
        )?;

        mounts.mount_payload(payload_image, real_mount, &base, pid)?;
        Ok((runner, deps, mounts))
    }

    pub fn mount(
        library: &Library,
        runner: &apps::App,
        deps: &[apps::App],
        payload_image: Option<&Path>,
        pid: u32,
    ) -> Result<RunnerMounts, String> {
        let mut unique: Vec<&apps::App> = Vec::with_capacity(1 + deps.len());
        unique.push(runner);
        for dep in deps {
            if !unique.iter().any(|existing| existing.id() == dep.id()) {
                unique.push(dep);
            }
        }
        let (real_mount, base, locks_dir) = Self::prepare_base(library)?;
        // Construct the guard up front so any error mid-way tears down earlier mounts and locks.
        let mut mounts = RunnerMounts {
            runtimes: Vec::with_capacity(unique.len()),
            payload: None,
            _locks: Vec::with_capacity(unique.len()),
        };
        for rt in unique {
            let lock = library
                .hold_running(&library.runtimes_dir(), rt.id())
                .map_err(|e| format!("cannot lock runtime {}: {e}", rt.id()))?;
            mounts._locks.push(lock);
            let locked_rt = library.find_runtime(rt.id())?;
            mounts.mount_runtime_entry(&locked_rt, real_mount, &base, &locks_dir)?;
        }
        mounts.mount_payload(payload_image, real_mount, &base, pid)?;
        Ok(mounts)
    }

    pub fn path_for(&self, id: &str) -> &Path {
        self.runtimes
            .iter()
            .find(|r| r.id == id)
            .map(|r| r.path.as_path())
            .expect("mounted runtime id must exist")
    }

    pub fn runtime_entries<'a>(&'a self, deps: &'a [apps::App]) -> Vec<apps::MountedRuntime<'a>> {
        deps.iter()
            .map(|dep| apps::MountedRuntime { package: dep, mount_path: self.path_for(dep.id()) })
            .collect()
    }

    pub fn payload_path(&self) -> Option<&Path> {
        self.payload.as_ref().map(|p| p.path.as_path())
    }

    /// Hands active mounts to `--keep-mounts` while a runner app stays in the background.
    pub fn keep_for(self, pid: u32) -> io::Result<()> {
        use std::io::Read;
        use std::os::unix::process::CommandExt;
        if !cfg!(target_os = "linux") || !accounts::is_root() {
            return Ok(());
        }
        let mut cmd = std::process::Command::new(std::env::current_exe()?);
        cmd.arg(KEEP_MOUNTS).arg(pid.to_string());
        if let Some(payload) = &self.payload {
            cmd.arg("--payload").arg(&payload.path);
        }
        for rt in &self.runtimes {
            cmd.arg(&rt.id);
        }
        let mut keeper = crate::process::isolate_fds(&mut cmd)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .process_group(0)
            .spawn()?;
        let mut ready = [0u8; 1];
        let joined = keeper.stdout.take().map(|mut out| out.read(&mut ready).unwrap_or(0) == 1).unwrap_or(false);
        std::mem::forget(self);
        if joined { Ok(()) } else { Err(io::Error::other("the process keeping runner mounts did not start")) }
    }
}

impl Drop for RunnerMounts {
    fn drop(&mut self) {
        if let Some(payload) = self.payload.take() {
            if payload.real_mount {
                unmount_blocking(&payload.path);
            }
            let _ = fs::remove_dir(&payload.path);
        }
        for rt in &mut self.runtimes {
            if let Some(users) = rt.users.take() {
                if let Some(_mutex) = users.leave() {
                    unmount_blocking(&rt.path);
                    let _ = fs::remove_dir(&rt.path);
                }
            }
        }
        // Closing a lock file releases its lock only once no process shares it, and a process
        // another thread starts shares every file until it execs: unlock them first, so the
        // runtimes are free as soon as this returns.
        for lock in &self._locks {
            let _ = lock.unlock();
        }
    }
}

/// Loop-mounted read-only SquashFS (`payload.sqfs`) for a native app stored on exFAT TF1.
/// Unmounts automatically on `Drop`, or hands off to `--keep-mounts` when backgrounded.
pub struct NativePayloadMount {
    path: PathBuf,
    real_mount: bool,
}

impl NativePayloadMount {
    pub fn mount(library: &Library, id: &str, image: &Path, pid: u32) -> Result<Self, String> {
        if !apps::is_valid_id(id) {
            return Err(format!("{id:?} is not a valid package ID"));
        }
        if !fs::symlink_metadata(image).is_ok_and(|m| m.file_type().is_file()) {
            return Err(format!("{} is not a regular file", image.display()));
        }
        let (real_mount, base, _locks) = RunnerMounts::prepare_base(library)?;
        let path = base.join(format!("native-{id}-{pid}"));
        if real_mount {
            if mounted(&path) {
                unmount_blocking(&path);
            }
            make_dir(&path, 0, 0, 0o755).map_err(at(&path))?;
            mount_squashfs(image, &path)?;
            let guard = Self { path: path.clone(), real_mount };
            verify_readable_mount(&path)?;
            Ok(guard)
        } else {
            fs::create_dir_all(&path).map_err(at(&path))?;
            accounts::set_mode(&path, 0o755).map_err(at(&path))?;
            Ok(Self { path, real_mount })
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Hands off the active loop mount to `--keep-mounts` while the app stays in the background.
    pub fn keep_for(self, pid: u32) -> io::Result<()> {
        use std::io::Read;
        use std::os::unix::process::CommandExt;
        if !self.real_mount || !cfg!(target_os = "linux") || !accounts::is_root() {
            return Ok(());
        }
        let mut cmd = std::process::Command::new(std::env::current_exe()?);
        cmd.arg(KEEP_MOUNTS).arg(pid.to_string()).arg("--payload").arg(&self.path);
        let mut keeper = crate::process::isolate_fds(&mut cmd)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .process_group(0)
            .spawn()?;
        let mut ready = [0u8; 1];
        let joined = keeper
            .stdout
            .take()
            .map(|mut out| out.read(&mut ready).unwrap_or(0) == 1)
            .unwrap_or(false);
        std::mem::forget(self);
        if joined {
            Ok(())
        } else {
            Err(io::Error::other("the process keeping native payload mount did not start"))
        }
    }
}

impl Drop for NativePayloadMount {
    fn drop(&mut self) {
        if self.real_mount {
            unmount_blocking(&self.path);
        }
        let _ = fs::remove_dir(&self.path);
    }
}

pub const KEEP_MOUNTS: &str = "--keep-mounts";

/// `--keep-mounts PID [--payload PATH] [RUNTIME_ID...]`: holds runtime mount locks and
/// removes mounts once `PID` exits.
pub fn keep_mounts(args: &[String]) -> io::Result<()> {
    use std::io::Write;
    let Some((pid_str, rest)) = args.split_first() else {
        return Err(io::Error::other("missing pid"));
    };
    let pid: u32 = pid_str.parse().map_err(|e| io::Error::other(format!("bad pid {pid_str}: {e}")))?;
    let mut payload_path: Option<PathBuf> = None;
    let mut runtime_ids: Vec<String> = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        if rest[i] == "--payload" {
            i += 1;
            let Some(p) = rest.get(i) else { return Err(io::Error::other("missing payload path")) };
            payload_path = Some(PathBuf::from(p));
        } else {
            if !apps::is_valid_id(&rest[i]) {
                return Err(io::Error::other(format!("{:?} is not a runtime ID", rest[i])));
            }
            runtime_ids.push(rest[i].clone());
        }
        i += 1;
    }

    let base = mnt_dir();
    let locks = base.join(".locks");
    let lib = Library::open();
    let mut held_locks = Vec::new();
    let mut runtimes = Vec::with_capacity(runtime_ids.len());
    for id in runtime_ids {
        if lib.runtimes_dir().is_dir() {
            if let Ok(lock) = lib.hold_running(&lib.runtimes_dir(), &id) {
                held_locks.push(lock);
            }
        }
        let (users, _, _mutex) = Users::join(&locks, &format!("runtime-{id}"))?;
        runtimes.push(MountedRuntimeDir { path: base.join(&id), id, users: Some(users) });
    }
    let mounts = RunnerMounts {
        runtimes,
        payload: payload_path.map(|path| MountedPayloadDir { path, real_mount: true }),
        _locks: held_locks,
    };
    let mut out = std::io::stdout();
    out.write_all(b"1")?;
    out.flush()?;
    unsafe { libc::close(1) };
    wait_gone(pid);
    drop(mounts);
    Ok(())
}

fn unmount_blocking(path: &Path) {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        if let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) {
            // Try clean synchronous unmount first so empty mountpoint dir can be removed immediately.
            if unsafe { libc::umount2(c.as_ptr(), 0) } != 0 {
                unsafe { libc::umount2(c.as_ptr(), libc::MNT_DETACH) };
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = path;
}

fn unmount(path: &Path) {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        if let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) {
            // SAFETY: a valid path; MNT_DETACH unmounts once nothing uses it.
            unsafe { libc::umount2(c.as_ptr(), libc::MNT_DETACH) };
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = path;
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
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("gizlet-layout-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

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

    #[test]
    fn app_path_finds_gizlet_first() {
        let path = app_path();
        let parts: Vec<PathBuf> = std::env::split_paths(&path).collect();
        assert_eq!(parts[0], Path::new(CLI_DIR));
        assert_eq!(parts.iter().filter(|p| *p == Path::new(CLI_DIR)).count(), 1);
    }

    #[test]
    fn only_root_reaches_uinput_and_the_overlay() {
        assert_eq!(PRIVATE_DEVICES, ["/dev/uinput", "/dev/gizlet-osd"]);
        // Anything not a character device, or missing, is left as it is.
        let dir = temp("devices");
        fs::write(dir.join("not-a-device"), "").unwrap();
        fs::set_permissions(dir.join("not-a-device"), fs::Permissions::from_mode(0o666)).unwrap();
        private_devices(&[&dir.join("not-a-device"), &dir.join("missing")]).unwrap();
        assert_eq!(mode(&dir.join("not-a-device")), 0o666);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_app_and_service_group_may_ping() {
        let dir = temp("ping");
        let range = dir.join("ping_group_range");
        // The kernel's default lets no group.
        fs::write(&range, "1\t0\n").unwrap();
        ping_groups(&range).unwrap();
        assert_eq!(fs::read_to_string(&range).unwrap(), "0 2147483647\n");
        // One that already lets them all is left as it is.
        fs::write(&range, "100\t60000\n").unwrap();
        ping_groups(&range).unwrap();
        assert_eq!(fs::read_to_string(&range).unwrap(), "100\t60000\n");
        assert!(ping_groups(&dir.join("missing")).is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_runtime_is_reachable_through_its_link() {
        let root = temp("runtime");
        let generation = root.join(".runtime-1.abcdef/root");
        fs::create_dir_all(generation.join("lib")).unwrap();
        for (dir, m) in [(&root, 0o700), (&root.join(".runtime-1.abcdef"), 0o700), (&generation, 0o750)] {
            fs::set_permissions(dir, fs::Permissions::from_mode(m)).unwrap();
        }
        std::os::unix::fs::symlink(".runtime-1.abcdef/root", root.join("1-current")).unwrap();
        readable(&root.join("1-current"), &root).unwrap();
        assert_eq!(mode(&root), 0o711);
        assert_eq!(mode(&root.join(".runtime-1.abcdef")), 0o711);
        assert_eq!(mode(&generation), 0o755);
        assert_eq!(mode(&generation.join("lib")), 0o755, "below it, as it was");
        assert!(readable(&root.join("missing"), &root).is_ok());
        let _ = fs::remove_dir_all(&root);
    }

    /// As root only, as on Gizlet OS (`sudo cargo test` on Linux): saves an
    /// older OS left root's and nobody's (65534), down to the deepest file,
    /// become the app's; a link in them is changed itself, never its target.
    #[test]
    fn saves_of_root_and_nobody_become_the_apps() {
        if !accounts::is_root() {
            return;
        }
        let root = temp("saves");
        let saves = root.join("apps/dev.example.retro");
        fs::create_dir_all(saves.join("states/deep")).unwrap();
        fs::write(saves.join("config.ini"), "x").unwrap();
        fs::write(saves.join("states/deep/slot1"), "x").unwrap();
        fs::write(root.join("elsewhere"), "x").unwrap();
        std::os::unix::fs::symlink(root.join("elsewhere"), saves.join("states/link")).unwrap();
        let chown = |p: &Path, id: u32| std::os::unix::fs::lchown(p, Some(id), Some(id)).unwrap();
        for p in [saves.join("states"), saves.join("states/deep"), saves.join("states/deep/slot1"), saves.join("states/link")] {
            chown(&p, 65534);
        }
        fs::set_permissions(saves.join("states/deep"), fs::Permissions::from_mode(0o700)).unwrap();
        let fixed = fix_tree(&saves, &Rule::private(20321)).unwrap();
        for p in [&saves, &saves.join("config.ini"), &saves.join("states"), &saves.join("states/deep"), &saves.join("states/deep/slot1"), &saves.join("states/link")] {
            let meta = fs::symlink_metadata(p).unwrap();
            assert_eq!((meta.uid(), meta.gid()), (20321, 20321), "{}", p.display());
        }
        assert_eq!(fixed.changed, 6, "{fixed:?}");
        assert_eq!(mode(&saves), 0o700);
        assert_eq!(mode(&saves.join("states/deep")), 0o700, "the modes inside stay");
        assert_eq!(fs::metadata(root.join("elsewhere")).unwrap().uid(), 0, "the link's target stays root's");
        assert_eq!(fix_tree(&saves, &Rule::private(20321)).unwrap().changed, 0, "a second pass changes nothing");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn saves_kept_after_an_uninstall_get_their_user_too() {
        let prefix = temp("known");
        let library = Library::new(prefix.clone());
        for dir in [library.apps_dir().join("dev.example.here"), library.services_dir().join("dev.example.daemon"),
                    prefix.join("profiles/0123456789abcdef/apps/dev.example.gone"), prefix.join("profiles/0123456789abcdef/apps/dev.example.here"),
                    prefix.join("profiles/fedcba9876543210/services/dev.example.old"), prefix.join("profiles/fedcba9876543210/apps/Not An ID")] {
            fs::create_dir_all(dir).unwrap();
        }
        assert_eq!(known_ids(&library), ["dev.example.daemon", "dev.example.gone", "dev.example.here", "dev.example.old"]);
        let _ = fs::remove_dir_all(&prefix);
    }

    #[test]
    fn files_every_program_reads_stay_readable_when_rewritten() {
        let dir = temp("readable");
        let conf = dir.join("asound.conf");
        fs::write(&conf, "same").unwrap();
        fs::set_permissions(&conf, fs::Permissions::from_mode(0o600)).unwrap();
        crate::write_readable(&conf, b"same").unwrap();
        assert_eq!(mode(&conf), 0o644, "unchanged, yet readable");
        fs::set_permissions(&conf, fs::Permissions::from_mode(0o600)).unwrap();
        crate::write_readable(&conf, b"changed").unwrap();
        assert_eq!((mode(&conf), fs::read_to_string(&conf).unwrap().as_str()), (0o644, "changed"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_last_run_of_an_app_unmounts_its_root_filesystem() {
        let dir = temp("rootfs-users");
        let (a, first, mutex) = Users::join(&dir, "dev.example.retro").unwrap();
        assert!(first, "the first run mounts");
        // Until it is mounted, another run of it waits.
        let waiting = {
            let dir = dir.clone();
            std::thread::spawn(move || Users::join(&dir, "dev.example.retro").map(|(users, first, _)| (users, first)))
        };
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(!waiting.is_finished(), "a second run waits for the mount");
        drop(mutex);
        let (b, first) = waiting.join().unwrap().unwrap();
        assert!(!first, "a second run at once shares the mount");
        let (other, first, _) = Users::join(&dir, "dev.example.other").unwrap();
        assert!(first, "another app's runs are its own");
        assert!(a.leave().is_none(), "the second run still uses it");
        drop(a);
        let mutex = b.leave().expect("the last run unmounts");
        drop((mutex, b));
        let (again, first, _) = Users::join(&dir, "dev.example.retro").unwrap();
        assert!(first, "a run after them all mounts afresh");
        drop((again, other));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn partial_mount_failure_releases_earlier_runtime_locks() {
        let dir = temp("partial-mount-fail");
        let lib = Library::new(dir.clone());
        fs::create_dir_all(lib.runtimes_dir().join("io.gizlet.runner-ok")).unwrap();
        let runner_dir = lib.runtimes_dir().join("io.gizlet.runner-ok");
        fs::write(
            runner_dir.join("manifest.json"),
            serde_json::json!({
                "schema": 3,
                "kind": "runtime",
                "id": "io.gizlet.runner-ok",
                "name": "R",
                "version": "1.0.0",
                "runtime": 1,
                "target": apps::device_target(),
                "tier": "lite",
                "entry": "bin/run",
                "rootfs": "runner.sqfs"
            })
            .to_string(),
        )
        .unwrap();
        fs::write(runner_dir.join("runner.sqfs"), b"sqsh").unwrap();
        let runner = lib.get("io.gizlet.runner-ok").unwrap();

        // Missing payload file triggers failure after runner mount/lock acquisition.
        let missing_payload = dir.join("missing-payload.sqfs");
        let err = RunnerMounts::mount(&lib, &runner, &[], Some(&missing_payload), 999)
            .err()
            .expect("missing payload should fail");
        assert!(err.contains("is not a file"), "unexpected err: {err}");
        // Because the mount guard dropped cleanly, no shared running lock remains on runner.
        assert!(lib.not_running(&lib.runtimes_dir(), "io.gizlet.runner-ok").is_ok(), "runner lock must be released after failure");

        // `mount_app` resolves runner + transitive dep under held locks and holds all locks until drop.
        let dep_dir = lib.runtimes_dir().join("io.gizlet.dep-ok");
        fs::create_dir_all(&dep_dir).unwrap();
        fs::write(
            dep_dir.join("manifest.json"),
            serde_json::json!({
                "schema": 3, "kind": "runtime", "id": "io.gizlet.dep-ok", "name": "D",
                "version": "1.0.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
                "rootfs": "dep.sqfs"
            })
            .to_string(),
        )
        .unwrap();
        fs::write(dep_dir.join("dep.sqfs"), b"sqsh").unwrap();
        let app_dir = lib.apps_dir().join("dev.example.app-ok");
        fs::create_dir_all(&app_dir).unwrap();
        fs::write(
            app_dir.join("manifest.json"),
            serde_json::json!({
                "schema": 3, "kind": "app", "id": "dev.example.app-ok", "name": "App",
                "category": "game", "version": "1.0.0", "runtime": 1,
                "target": apps::device_target(), "tier": "lite",
                "runner": "io.gizlet.runner-ok", "runtimes": ["io.gizlet.dep-ok"],
                "entry": "main.pck"
            })
            .to_string(),
        )
        .unwrap();
        let app = lib.get("dev.example.app-ok").unwrap();
        let (locked_runner, locked_deps, mounts) = RunnerMounts::mount_app(&lib, &app, None, 1001).unwrap();
        assert_eq!(locked_runner.id(), "io.gizlet.runner-ok");
        assert_eq!(locked_deps.iter().map(apps::App::id).collect::<Vec<_>>(), ["io.gizlet.dep-ok"]);
        assert!(lib.not_running(&lib.runtimes_dir(), "io.gizlet.runner-ok").is_err(), "mount_app holds runner lock");
        assert!(lib.not_running(&lib.runtimes_dir(), "io.gizlet.dep-ok").is_err(), "mount_app holds dep lock");
        drop(mounts);
        assert!(lib.not_running(&lib.runtimes_dir(), "io.gizlet.runner-ok").is_ok());
        assert!(lib.not_running(&lib.runtimes_dir(), "io.gizlet.dep-ok").is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mount_native_runtimes_mounts_transitive_deps_without_runner() {
        let dir = temp("mounts-native");
        let lib = Library::new(dir.clone());
        for (id, rt_deps) in [("io.gizlet.rt-b", vec!["io.gizlet.rt-a"]), ("io.gizlet.rt-a", vec!["io.gizlet.rt-b"])] {
            let rt_dir = lib.runtimes_dir().join(id);
            fs::create_dir_all(&rt_dir).unwrap();
            fs::write(
                rt_dir.join("manifest.json"),
                serde_json::json!({
                    "schema": 3, "kind": "runtime", "id": id, "name": id,
                    "version": "1.0.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
                    "rootfs": "rt.sqfs", "runtimes": rt_deps
                })
                .to_string(),
            )
            .unwrap();
            fs::write(rt_dir.join("rt.sqfs"), b"sqsh").unwrap();
        }
        let app_dir = lib.apps_dir().join("dev.example.native-rt");
        fs::create_dir_all(app_dir.join("bin")).unwrap();
        fs::write(app_dir.join("bin/launch"), b"#!/bin/sh\n").unwrap();
        fs::write(
            app_dir.join("manifest.json"),
            serde_json::json!({
                "schema": 3, "kind": "app", "id": "dev.example.native-rt", "name": "Native",
                "category": "game", "platform": "port", "version": "1.0.0", "runtime": 1,
                "target": apps::device_target(), "tier": "lite",
                "runtimes": ["io.gizlet.rt-a", "io.gizlet.rt-a"],
                "entry": "bin/launch"
            })
            .to_string(),
        )
        .unwrap();
        let app = lib.get("dev.example.native-rt").unwrap();
        let (deps, mounts) = RunnerMounts::mount_native_runtimes(&lib, &app).unwrap();
        assert_eq!(deps.iter().map(apps::App::id).collect::<Vec<_>>(), ["io.gizlet.rt-a", "io.gizlet.rt-b"]);
        assert!(mounts.path_for("io.gizlet.rt-a").is_dir());
        assert!(mounts.path_for("io.gizlet.rt-b").is_dir());
        assert!(mounts.payload_path().is_none());
        assert!(lib.not_running(&lib.runtimes_dir(), "io.gizlet.rt-a").is_err());
        assert!(lib.not_running(&lib.runtimes_dir(), "io.gizlet.rt-b").is_err());
        drop(mounts);
        assert!(lib.not_running(&lib.runtimes_dir(), "io.gizlet.rt-a").is_ok());
        assert!(lib.not_running(&lib.runtimes_dir(), "io.gizlet.rt-b").is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dropped_mounts_free_the_runtimes_while_another_thread_starts_a_process() {
        use std::io::{Read, Write};
        use std::os::fd::AsRawFd;
        use std::os::unix::net::UnixStream;
        use std::os::unix::process::CommandExt;

        let dir = temp("mounts-fork");
        let lib = Library::new(dir.clone());
        let runner_dir = lib.runtimes_dir().join("io.gizlet.runner-ok");
        fs::create_dir_all(&runner_dir).unwrap();
        fs::write(
            runner_dir.join("manifest.json"),
            serde_json::json!({
                "schema": 3, "kind": "runtime", "id": "io.gizlet.runner-ok", "name": "R",
                "version": "1.0.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
                "entry": "bin/run", "rootfs": "runner.sqfs"
            })
            .to_string(),
        )
        .unwrap();
        fs::write(runner_dir.join("runner.sqfs"), b"sqsh").unwrap();
        let runner = lib.get("io.gizlet.runner-ok").unwrap();
        let mounts = RunnerMounts::mount(&lib, &runner, &[], None, 998).unwrap();
        assert!(lib.not_running(&lib.runtimes_dir(), "io.gizlet.runner-ok").is_err(), "the mounts hold the runtime");

        // Another thread starts a process, which shares every open file until it execs, the lock
        // files among them. It says when it is there and execs only when the test tells it to.
        let (mut test_end, process_end) = UnixStream::pair().unwrap();
        let (test_fd, fd) = (test_end.as_raw_fd(), process_end.as_raw_fd());
        let other = std::thread::spawn(move || {
            let mut cmd = std::process::Command::new("true");
            // SAFETY: before it execs, the process only calls close(2), write(2) and read(2). It
            // closes its copy of the test's end, so it stops waiting if the test goes away.
            unsafe {
                cmd.pre_exec(move || {
                    let mut byte = 0u8;
                    libc::close(test_fd);
                    if libc::write(fd, (&byte as *const u8).cast(), 1) != 1 || libc::read(fd, (&mut byte as *mut u8).cast(), 1) != 1 {
                        return Err(std::io::Error::from_raw_os_error(libc::EPIPE));
                    }
                    Ok(())
                });
            }
            let status = cmd.status();
            drop(process_end);
            status
        });
        test_end.read_exact(&mut [0u8; 1]).unwrap();
        drop(mounts);
        let free = lib.not_running(&lib.runtimes_dir(), "io.gizlet.runner-ok").is_ok();
        let _ = test_end.write_all(&[1]);
        assert!(other.join().unwrap().unwrap().success());
        assert!(free, "the runtime is free once the mounts are dropped");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn verify_readable_mount_accepts_0555_and_0755_and_rejects_private_modes() {
        let dir = temp("mount-perms");
        let ro_dir = dir.join("ro-555");
        let rx_dir = dir.join("rx-755");
        let priv_dir = dir.join("priv-700");
        let grp_dir = dir.join("grp-750");
        for d in [&ro_dir, &rx_dir, &priv_dir, &grp_dir] {
            fs::create_dir_all(d).unwrap();
        }
        fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o555)).unwrap();
        fs::set_permissions(&rx_dir, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&priv_dir, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&grp_dir, fs::Permissions::from_mode(0o750)).unwrap();

        assert!(verify_readable_mount(&ro_dir).is_ok(), "0555 SquashFS root must be accepted");
        assert!(verify_readable_mount(&rx_dir).is_ok(), "0755 SquashFS root must be accepted");
        assert!(verify_readable_mount(&priv_dir).is_err(), "0700 mount must be rejected for non-root apps");
        assert!(verify_readable_mount(&grp_dir).is_err(), "0750 mount must be rejected for non-root apps");

        // Simulates mount validation failing right after `Users::join` + `drop(mutex)`: dropping
        // the `Rootfs` guard must acquire the leave mutex without deadlocking.
        let locks = dir.join(".locks");
        fs::create_dir_all(&locks).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let locks_clone = locks.clone();
        let priv_clone = priv_dir.clone();
        std::thread::spawn(move || {
            let res: Result<Rootfs, String> = (|| {
                let (users, _first, mutex) = Users::join(&locks_clone, "dev.example.priv").map_err(at(&locks_clone))?;
                drop(mutex);
                let rootfs = Rootfs { path: priv_clone, users };
                verify_readable_mount(&rootfs.path)?;
                Ok(rootfs)
            })();
            let _ = tx.send(res.is_err());
        });
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(2)).expect("validation rejection must not deadlock"),
            true
        );

        // Restore write bit before remove_dir_all on macOS/Linux.
        fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o755)).unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn multi_runtime_closure_and_runnable_bunjs_mount_dirs_stay_readable_under_strict_umask() {
        let dir = temp("multi-rt-perms");
        let lib = Library::new(dir.clone());
        let write_rt = |id: &str, entry: &str, runtimes: &[&str], mount_names: &[&str]| {
            let rt_dir = lib.runtimes_dir().join(id);
            fs::create_dir_all(&rt_dir).unwrap();
            let mut m = serde_json::json!({
                "schema": 3, "kind": "runtime", "id": id, "name": id,
                "version": "1.0.0", "runtime": 1, "target": apps::device_target(),
                "tier": "lite", "rootfs": "rt.sqfs", "runtimes": runtimes, "mount_names": mount_names
            });
            if !entry.is_empty() {
                m["entry"] = serde_json::Value::String(entry.into());
            }
            fs::write(rt_dir.join("manifest.json"), m.to_string()).unwrap();
            fs::write(rt_dir.join("rt.sqfs"), b"sqsh").unwrap();
        };

        // Multi-runtime closure: app -> godot4 -> westonpack (transitive dependency)
        write_rt("io.gizlet.runtime-westonpack", "", &[], &["westonpack"]);
        write_rt("io.gizlet.runtime-godot4", "bin/run", &["io.gizlet.runtime-westonpack"], &["godot4"]);
        // Runnable standalone runtime-bunjs
        write_rt("io.gizlet.runtime-bunjs", "bin/run", &[], &["bunjs"]);

        let godot_app_dir = lib.apps_dir().join("dev.example.godot-game");
        fs::create_dir_all(&godot_app_dir).unwrap();
        fs::write(
            godot_app_dir.join("manifest.json"),
            serde_json::json!({
                "schema": 3, "kind": "app", "id": "dev.example.godot-game", "name": "Godot Game",
                "category": "game", "version": "1.0.0", "runtime": 1,
                "target": apps::device_target(), "tier": "lite",
                "runner": "io.gizlet.runtime-godot4", "entry": "game.pck"
            })
            .to_string(),
        )
        .unwrap();
        let bun_app_dir = lib.apps_dir().join("dev.example.bun-app");
        fs::create_dir_all(&bun_app_dir).unwrap();
        fs::write(
            bun_app_dir.join("manifest.json"),
            serde_json::json!({
                "schema": 3, "kind": "app", "id": "dev.example.bun-app", "name": "Bun App",
                "category": "app", "version": "1.0.0", "runtime": 1,
                "target": apps::device_target(), "tier": "lite",
                "runner": "io.gizlet.runtime-bunjs", "entry": "index.ts"
            })
            .to_string(),
        )
        .unwrap();

        let old_umask = unsafe { libc::umask(0o077) };
        let godot_app = lib.get("dev.example.godot-game").unwrap();
        let godot_res = RunnerMounts::mount_app(&lib, &godot_app, None, 2001);
        let bun_app = lib.get("dev.example.bun-app").unwrap();
        let bun_res = RunnerMounts::mount_app(&lib, &bun_app, None, 2002);
        unsafe { libc::umask(old_umask) };

        let (runner, deps, mounts) = godot_res.unwrap();
        assert_eq!(runner.id(), "io.gizlet.runtime-godot4");
        assert_eq!(deps.iter().map(apps::App::id).collect::<Vec<_>>(), ["io.gizlet.runtime-westonpack"]);
        let godot_mnt = mounts.path_for("io.gizlet.runtime-godot4");
        let weston_mnt = mounts.path_for("io.gizlet.runtime-westonpack");
        assert!(verify_readable_mount(godot_mnt).is_ok());
        assert!(verify_readable_mount(weston_mnt).is_ok());
        assert!(verify_readable_mount(godot_mnt.parent().unwrap()).is_ok());
        // Ancestor `run/` created under umask 077 must also be traversable (0755).
        assert_eq!(mode(godot_mnt.parent().unwrap().parent().unwrap()), 0o755);

        let (bun_runner, bun_deps, bun_mounts) = bun_res.unwrap();
        assert_eq!(bun_runner.id(), "io.gizlet.runtime-bunjs");
        assert!(bun_deps.is_empty());
        assert!(verify_readable_mount(bun_mounts.path_for("io.gizlet.runtime-bunjs")).is_ok());

        drop((mounts, bun_mounts));
        let _ = fs::remove_dir_all(&dir);
    }
}
