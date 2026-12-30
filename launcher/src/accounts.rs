//! Who apps and services run as on Gizlet OS. Root keeps the OS's own
//! services; every installed app and Store service gets a user of its own.
//!
//! | Who | User and group |
//! | --- | --- |
//! | Every profile's `home/` | [`HOME_UID`]:[`HOME_GID`] (1000:1000, `gizlet-home`) |
//! | An app or a service | Its own UID from [`FIRST_UID`] to [`LAST_UID`], GID the same |
//!
//! Root-side `gizlet` allocates one UID per package ID, the first time the
//! ID is installed or found installed, and records it in
//! `<prefix>/device/settings/uids.json` (root, 0600):
//! `{"schema": 1, "ids": {"io.gizlet.retroarch": 20000}}`. A UID is never
//! reused and stays after an uninstall, so an app installed again finds its
//! saves and a service its state.
//!
//! Users are used by number only: the read-only base's `/etc/passwd` cannot
//! gain entries by OTA, so nothing here depends on a name resolving. Bases
//! built since name the home user `gizlet-home`; `ps` and `ls -l` show the
//! other numbers as they are.
//!
//! Privileges are dropped by root-side `gizlet` itself, never by systemd's
//! `User=`, which fails a unit whose UID has no passwd entry:
//! [`Credentials::apply`] for `gizlet run` (apps and services' settings
//! programs) and [`Credentials::drop_now`] for `gizlet service exec`.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// The owner of every profile's `home/`, which all apps read through this group.
pub const HOME_UID: u32 = 1000;
pub const HOME_GID: u32 = 1000;
/// The UIDs given to apps and services: one per package ID, GID the same.
pub const FIRST_UID: u32 = 20000;
pub const LAST_UID: u32 = 59999;
/// Apps run with this umask, so files they make in their own folders or `/tmp` stay private to their user.
pub const APP_UMASK: u32 = 0o077;
/// The base's groups for the hardware apps use, looked up by name: controls,
/// display and GPU, sound. A group the base lacks is left out.
pub const HARDWARE_GROUPS: [&str; 4] = ["input", "video", "render", "audio"];

const SCHEMA: u32 = 1;

/// Whether this process runs as root: the system's, not the root a user namespace maps an app's
/// own user to (`unshare --user --map-root-user`), which has none of root's rights here and must
/// ask the broker as the app does.
pub fn is_root() -> bool {
    #[cfg(unix)]
    {
        static ROOT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ROOT.get_or_init(|| unsafe { libc::geteuid() == 0 } && !in_user_namespace())
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Whether this process is in a user namespace of its own, by its UID map.
fn in_user_namespace() -> bool {
    fs::read_to_string("/proc/self/uid_map").is_ok_and(|map| !is_initial_uid_map(&map))
}

/// Whether a `/proc/<pid>/uid_map` is the initial namespace's: every UID, as itself.
pub fn is_initial_uid_map(map: &str) -> bool {
    map.split_whitespace().collect::<Vec<_>>() == ["0", "0", "4294967295"]
}

/// Root's own home on Gizlet OS, root's alone (0700). Root programs never read configuration
/// from `/home`, which holds user files.
pub const ROOT_HOME: &str = "/run/gizlet/root";

/// Standard system directories that root-side Launcher/CLI helpers (`systemctl`, `iwctl`,
/// `bluetoothctl`, `mount`, ...) expect on `PATH`.
pub const SYSTEM_PATH_DIRS: [&str; 4] = ["/usr/sbin", "/usr/bin", "/sbin", "/bin"];

/// Ensures `PATH` contains [`SYSTEM_PATH_DIRS`], preserving any non-empty existing entries ahead
/// of missing defaults. A custom `boot.ini` wrapper (or `env -i`) may start
/// `/usr/lib/gizlet/launcher-release` without `PATH` in `environ`; `/bin/sh` (`dash`) supplies a
/// non-exported internal default to shell scripts, leaving child binaries with no `PATH`.
pub fn ensure_system_path(existing: Option<&std::ffi::OsStr>) -> std::ffi::OsString {
    let mut dirs: Vec<PathBuf> = existing
        .map(std::env::split_paths)
        .into_iter()
        .flatten()
        .filter(|p| !p.as_os_str().is_empty())
        .collect();
    for required in SYSTEM_PATH_DIRS {
        let required = Path::new(required);
        if !dirs.iter().any(|p| p == required) {
            dirs.push(required.to_path_buf());
        }
    }
    std::env::join_paths(&dirs).unwrap_or_else(|_| std::ffi::OsString::from("/usr/sbin:/usr/bin:/sbin:/bin"))
}

/// The environment root's programs run with: `HOME` and the XDG base directories in `home`, and
/// what to take away, so the defaults apply (`/etc/xdg`, and the Runtime's cache under `/data`).
pub fn root_env(home: &Path) -> (Vec<(&'static str, PathBuf)>, [&'static str; 3]) {
    let set = vec![
        ("HOME", home.to_path_buf()),
        ("XDG_CONFIG_HOME", home.join(".config")),
        ("XDG_DATA_HOME", home.join(".local/share")),
        ("XDG_STATE_HOME", home.join(".local/state")),
    ];
    (set, ["XDG_CACHE_HOME", "XDG_CONFIG_DIRS", "XDG_DATA_DIRS"])
}

/// Takes root's own environment ([`root_env`]) away from `cmd`, a program that runs without root:
/// root's XDG folders, so it gets the defaults in its own HOME, and root's HOME unless `cmd` sets
/// its own.
pub fn clear_root_env(cmd: &mut std::process::Command) {
    let (set, _) = root_env(Path::new(ROOT_HOME));
    let own_home = cmd.get_envs().any(|(key, value)| key == "HOME" && value.is_some());
    for (key, _) in set {
        if key != "HOME" || !own_home {
            cmd.env_remove(key);
        }
    }
}

/// Gives this process, root on Gizlet OS, [`root_env`] in [`ROOT_HOME`], whatever it inherited.
/// Called first thing in `main`, before any thread starts.
pub fn secure_root_env() {
    if !enforced() {
        return;
    }
    let home = Path::new(ROOT_HOME);
    if let Err(error) = root_home(home) {
        eprintln!("gizlet: {}: {error}", home.display());
    }
    let (set, remove) = root_env(home);
    for (key, value) in set {
        std::env::set_var(key, value);
    }
    for key in remove {
        std::env::remove_var(key);
    }
    std::env::set_var("PATH", ensure_system_path(std::env::var_os("PATH").as_deref()));
}

/// Makes `home` a folder only root may enter, its parents reachable, never through a link.
fn root_home(home: &Path) -> io::Result<()> {
    create_traversable_parents(home)?;
    match fs::symlink_metadata(home) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => {
            fs::remove_file(home)?;
            fs::create_dir(home)?;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => fs::create_dir(home)?,
        Err(e) => return Err(e),
    }
    #[cfg(unix)]
    std::os::unix::fs::lchown(home, Some(0), Some(0))?;
    set_mode(home, 0o700)
}

/// Whether this is Gizlet OS itself, where apps and services run as their own users.
pub fn on_device() -> bool {
    cfg!(all(target_os = "linux", feature = "gizlet-os"))
}

/// Whether this process gives apps and services their own users: root on Gizlet OS.
pub fn enforced() -> bool {
    on_device() && is_root()
}

/// `uids.json`: the UID of every package ID ever installed here.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Table {
    #[serde(default)]
    schema: u32,
    #[serde(default)]
    ids: BTreeMap<String, u32>,
}

impl Table {
    pub fn path(prefix: &Path) -> PathBuf {
        prefix.join("device/settings/uids.json")
    }

    /// The table under `prefix`: empty without one. Entries outside the
    /// range, for invalid IDs, or with a UID another ID already has are left
    /// out, so no app ever shares a user or runs as one it should not.
    pub fn read(prefix: &Path) -> io::Result<Table> {
        match fs::read(Self::path(prefix)) {
            Ok(bytes) => Ok(Table::parse(&bytes)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Table::default()),
            Err(e) => Err(e),
        }
    }

    pub fn parse(bytes: &[u8]) -> Table {
        let read: Table = serde_json::from_slice(bytes).unwrap_or_default();
        let mut taken = std::collections::BTreeSet::new();
        let ids = read
            .ids
            .into_iter()
            .filter(|(id, uid)| crate::names::is_valid_id(id) && (FIRST_UID..=LAST_UID).contains(uid) && taken.insert(*uid))
            .collect();
        Table { schema: SCHEMA, ids }
    }

    pub fn get(&self, id: &str) -> Option<u32> {
        self.ids.get(id).copied()
    }

    /// Every ID with its UID.
    pub fn ids(&self) -> &BTreeMap<String, u32> {
        &self.ids
    }

    /// The UID for `id`, giving it the next one when it has none: above
    /// every UID given so far, or the lowest free one once those run out.
    pub fn assign(&mut self, id: &str) -> Result<u32, String> {
        if let Some(uid) = self.get(id) {
            return Ok(uid);
        }
        if !crate::names::is_valid_id(id) {
            return Err(format!("{id:?} is not a package ID"));
        }
        let next = match self.ids.values().max() {
            Some(&max) if max < LAST_UID => max + 1,
            Some(_) => {
                let used: std::collections::BTreeSet<u32> = self.ids.values().copied().collect();
                (FIRST_UID..=LAST_UID).find(|uid| !used.contains(uid)).ok_or("every user ID for apps and services is taken")?
            }
            None => FIRST_UID,
        };
        self.ids.insert(id.into(), next);
        Ok(next)
    }

    fn write(&self, prefix: &Path) -> io::Result<()> {
        let path = Self::path(prefix);
        let dir = path.parent().expect("uids.json has a folder");
        create_private_dir(dir)?;
        let mut bytes = serde_json::to_vec_pretty(&Table { schema: SCHEMA, ids: self.ids.clone() }).map_err(io::Error::other)?;
        bytes.push(b'\n');
        let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
        let written = (|| {
            let mut file = new_private_file(&tmp)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            fs::rename(&tmp, &path)
        })();
        if written.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        written
    }
}

/// The UID of `id`, if one was given.
pub fn uid_of(prefix: &Path, id: &str) -> Option<u32> {
    Table::read(prefix).ok()?.get(id)
}

/// Gives each of `ids` without a UID the next one, recording them before it
/// returns, and returns the table. Two processes at once take turns.
pub fn assign(prefix: &Path, ids: &[&str]) -> Result<Table, String> {
    let path = Table::path(prefix);
    let what = |e: io::Error| format!("{}: {e}", path.display());
    let dir = path.parent().expect("uids.json has a folder");
    create_private_dir(dir).map_err(what)?;
    let lock = File::options().create(true).truncate(false).write(true).open(dir.join(".uids.lock")).map_err(what)?;
    lock.lock().map_err(what)?;
    let mut table = Table::read(prefix).map_err(what)?;
    let before = table.clone();
    for id in ids {
        table.assign(id)?;
    }
    if table != before {
        table.write(prefix).map_err(what)?;
    }
    Ok(table)
}

/// The groups apps and services' settings programs get: the home group and
/// those of [`HARDWARE_GROUPS`] that `/etc/group` names.
pub fn app_groups() -> Vec<u32> {
    groups_from(&fs::read_to_string("/etc/group").unwrap_or_default())
}

/// [`app_groups`] from the text of an `/etc/group`.
pub fn groups_from(group_file: &str) -> Vec<u32> {
    let mut groups = vec![HOME_GID];
    for name in HARDWARE_GROUPS {
        let gid = group_file.lines().find_map(|line| {
            let mut fields = line.split(':');
            (fields.next() == Some(name)).then(|| fields.nth(1)?.parse::<u32>().ok()).flatten()
        });
        if let Some(gid) = gid.filter(|gid| !groups.contains(gid)) {
            groups.push(gid);
        }
    }
    groups
}

/// The number of each capability a service may declare (`CAPABILITIES` in `apps`).
pub fn capability_number(name: &str) -> Option<u32> {
    match name {
        "CAP_NET_BIND_SERVICE" => Some(10),
        "CAP_NET_ADMIN" => Some(12),
        "CAP_NET_RAW" => Some(13),
        _ => None,
    }
}

/// What root keeps in a service unit's bounding set besides the declared
/// capabilities, to become the service's user in `gizlet service exec`:
/// changing groups, user, its own bounding set, and the owner of its folders.
pub const SERVICE_EXEC_CAPABILITIES: [&str; 4] = ["CAP_SETUID", "CAP_SETGID", "CAP_SETPCAP", "CAP_CHOWN"];

/// The CLI's own entry that drops to an app's user and runs a program: see [`Credentials::wrap`].
pub const DROP_PRIVILEGES: &str = "--drop-privileges";

/// The user a program runs as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Credentials {
    pub uid: u32,
    pub gid: u32,
    /// Supplementary groups.
    pub groups: Vec<u32>,
    /// The umask it starts with, when it is set.
    pub umask: Option<u32>,
    /// A service's declared capabilities, by number: kept in its bounding,
    /// permitted, effective and inheritable sets and made ambient, so they
    /// survive the exec of its entry. `None` for apps.
    pub capabilities: Option<Vec<u32>>,
}

impl Credentials {
    /// An app, or a service's settings program: its own user and group, with
    /// the app groups, umask 077, and no new privileges.
    ///
    /// By design these give no write access to `/home` (1000:1000 0750/0640, and remounted
    /// read-only and non-executable in each app's private mount namespace) or to the TF2 card
    /// (`r36-mount-disk` mounts FAT32 and exFAT cards root's, 0755/0644, readable by every app,
    /// and ext4 cards keep their own owners). Apps keep settings, saves and their own `HOME`
    /// (`$GIZLET_SAVE_DIR/.home`) in their private save folders, and share files with the user
    /// through `GIZLET_SHARED_DIR` (`/media/tf1/shared/<id>`). The `input` group stays writable
    /// on purpose too (flutter-pi opens controllers `O_RDWR`); the install confirmation does not
    /// trust presses for that reason (see [`crate::confirm`]).
    pub fn app(uid: u32) -> Credentials {
        Credentials { uid, gid: uid, groups: app_groups(), umask: Some(APP_UMASK), capabilities: None }
    }

    /// A service's daemon: its own user and group, no supplementary groups,
    /// and the capabilities of `declared` that a service may have; without
    /// any, no new privileges.
    pub fn service(uid: u32, declared: &[String]) -> Credentials {
        let mut capabilities: Vec<u32> = declared.iter().filter_map(|c| capability_number(c)).collect();
        capabilities.sort_unstable();
        capabilities.dedup();
        Credentials { uid, gid: uid, groups: Vec::new(), umask: None, capabilities: Some(capabilities) }
    }

    /// Has `cmd` run as this user: in the child, before its program starts,
    /// [`Credentials::drop_now`].
    #[cfg(target_os = "linux")]
    pub fn apply(&self, cmd: &mut std::process::Command) {
        use std::os::unix::process::CommandExt;
        let user = self.clone();
        // SAFETY: drop_now only makes system calls, which are async-signal-safe,
        // on memory allocated before the fork.
        unsafe {
            cmd.pre_exec(move || user.drop_now());
        }
    }

    /// Elsewhere programs run as the user who runs the Launcher.
    #[cfg(not(target_os = "linux"))]
    pub fn apply(&self, _cmd: &mut std::process::Command) {}

    /// `cmd` run through `cli --drop-privileges`, which becomes this user ([`Credentials::drop_now`])
    /// and then runs `cmd`'s program. Unlike [`Credentials::apply`], the drop is in the command line,
    /// so it holds wherever the command goes: an app starts through `systemd-run --scope`, which
    /// copies the command but not its `pre_exec`, and which only root may run. Its environment and
    /// working directory come along.
    pub fn wrap(&self, cmd: &std::process::Command, cli: &Path) -> std::process::Command {
        let mut wrapped = std::process::Command::new(cli);
        let groups = if self.groups.is_empty() { "-".to_string() } else { self.groups.iter().map(u32::to_string).collect::<Vec<_>>().join(",") };
        let umask = self.umask.map_or("-".to_string(), |mask| format!("{mask:o}"));
        wrapped.args([DROP_PRIVILEGES, &self.uid.to_string(), &self.gid.to_string(), &groups, &umask, "--"]);
        wrapped.arg(cmd.get_program()).args(cmd.get_args());
        if let Some(dir) = cmd.get_current_dir() {
            wrapped.current_dir(dir);
        }
        for (key, value) in cmd.get_envs() {
            match value {
                Some(value) => wrapped.env(key, value),
                None => wrapped.env_remove(key),
            };
        }
        wrapped
    }

    /// The user `args` of `--drop-privileges` name, and the program and its arguments after `--`.
    pub fn parse_drop(args: &[String]) -> Option<(Credentials, &[String])> {
        let [uid, gid, groups, umask, dashes, program @ ..] = args else { return None };
        if dashes != "--" || program.is_empty() {
            return None;
        }
        let (uid, gid) = (uid.parse().ok()?, gid.parse().ok()?);
        // Never root again, and only users given to apps.
        if !(FIRST_UID..=LAST_UID).contains(&uid) || gid != uid {
            return None;
        }
        let groups = if groups == "-" { Vec::new() } else { groups.split(',').map(str::parse).collect::<Result<Vec<u32>, _>>().ok()? };
        if groups.contains(&0) {
            return None;
        }
        let umask = if umask == "-" { None } else { Some(u32::from_str_radix(umask, 8).ok().filter(|m| *m <= 0o777)?) };
        Some((Credentials { uid, gid, groups, umask, capabilities: None }, program))
    }

    /// Makes this process, root, this user for good: the supplementary
    /// groups, then the group and user IDs (real, effective and saved), and
    /// the umask. An app gets no new privileges, so no setuid program gives
    /// root back. A service first loses every bounding-set capability it did
    /// not declare and keeps the declared ones through the change of user,
    /// then has them permitted, effective, inheritable and ambient; with none
    /// declared, its permitted set ends empty and it gets no new privileges.
    /// Allocates nothing, so it may run between fork and exec.
    #[cfg(target_os = "linux")]
    pub fn drop_now(&self) -> io::Result<()> {
        let check = |result: libc::c_int| if result == 0 { Ok(()) } else { Err(io::Error::last_os_error()) };
        let prctl = |option: libc::c_int, arg: libc::c_ulong, arg3: libc::c_ulong| unsafe { libc::prctl(option, arg, arg3, 0 as libc::c_ulong, 0 as libc::c_ulong) };
        let declared = self.capabilities.as_deref().unwrap_or(&[]);
        let keep = !declared.is_empty();
        if self.capabilities.is_some() {
            // Every capability the kernel knows, up to the first it does not.
            for cap in 0..64u32 {
                if declared.contains(&cap) {
                    continue;
                }
                if prctl(libc::PR_CAPBSET_DROP, cap as libc::c_ulong, 0) != 0 {
                    if io::Error::last_os_error().raw_os_error() == Some(libc::EINVAL) {
                        break;
                    }
                    return Err(io::Error::last_os_error());
                }
            }
        }
        check(unsafe { libc::setgroups(self.groups.len(), self.groups.as_ptr()) })?;
        if keep {
            check(prctl(libc::PR_SET_KEEPCAPS, 1, 0))?;
        }
        check(unsafe { libc::setresgid(self.gid, self.gid, self.gid) })?;
        check(unsafe { libc::setresuid(self.uid, self.uid, self.uid) })?;
        if let Some(mask) = self.umask {
            unsafe { libc::umask(mask as libc::mode_t) };
        }
        if keep {
            check(prctl(libc::PR_SET_KEEPCAPS, 0, 0))?;
            set_capabilities(declared)?;
            for &cap in declared {
                check(prctl(libc::PR_CAP_AMBIENT, libc::PR_CAP_AMBIENT_RAISE as libc::c_ulong, cap as libc::c_ulong))?;
            }
            Ok(())
        } else {
            check(prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0))
        }
    }
}

/// Sets this process's permitted, effective and inheritable capabilities to `caps` (each below 64).
#[cfg(target_os = "linux")]
fn set_capabilities(caps: &[u32]) -> io::Result<()> {
    #[repr(C)]
    struct Header {
        version: u32,
        pid: libc::c_int,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Data {
        effective: u32,
        permitted: u32,
        inheritable: u32,
    }
    const VERSION_3: u32 = 0x2008_0522;
    let mask = caps.iter().fold(0u64, |mask, &cap| mask | 1 << cap);
    let word = |shift: u32| {
        let bits = (mask >> shift) as u32;
        Data { effective: bits, permitted: bits, inheritable: bits }
    };
    let mut header = Header { version: VERSION_3, pid: 0 };
    let data = [word(0), word(32)];
    // SAFETY: capset(2) with a version 3 header and its two data words.
    if unsafe { libc::syscall(libc::SYS_capset, &mut header as *mut Header, data.as_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// If `shared_dir` matches the canonical TF1 public shared directory
/// `<tf1_public>/shared/<app_id>` for a valid `app_id`, returns `(shared_public, shared_rw)`
/// pointing to `(<tf1_public>/shared/<app_id>, <tf1_rw>/shared/<app_id>)`.
///
/// Rejects invalid app IDs, traversal paths, or non-TF1 paths so `--drop-privileges`
/// only ever bind-mounts an app's own `shared/<id>` directory writable.
pub fn resolve_tf1_shared_bind(
    app_id: &str,
    shared_dir: &Path,
    tf1_public: &Path,
    tf1_rw: &Path,
) -> Option<(PathBuf, PathBuf)> {
    if !crate::names::is_valid_id(app_id) {
        return None;
    }
    let expected_public = tf1_public.join(crate::paths::TF1_SHARED_DIR).join(app_id);
    if shared_dir != expected_public {
        return None;
    }
    let expected_rw = tf1_rw.join(crate::paths::TF1_SHARED_DIR).join(app_id);
    Some((expected_public, expected_rw))
}

/// Isolate app mounts from the host, keeping inbound propagation from shared
/// system mounts. A TF2 card inserted after launch must still appear in /media.
#[cfg(target_os = "linux")]
pub fn enter_private_mount_ns() -> Result<(), String> {
    use std::ffi::CString;

    if unsafe { libc::unshare(libc::CLONE_NEWNS) } != 0 {
        return Err(format!("unshare(CLONE_NEWNS): {}", io::Error::last_os_error()));
    }
    let root = CString::new("/").unwrap();
    if unsafe {
        libc::mount(
            std::ptr::null(),
            root.as_ptr(),
            std::ptr::null(),
            libc::MS_REC | libc::MS_SLAVE,
            std::ptr::null(),
        )
    } != 0
    {
        return Err(format!("mount(/, MS_REC|MS_SLAVE): {}", io::Error::last_os_error()));
    }
    Ok(())
}

/// Bind-mounts an app's private RW shared directory (`shared_rw`, e.g.
/// `/run/gizlet/tf1-rw/mnt/shared/<id>`) onto its public TF1 path (`shared_public`, e.g.
/// `/media/tf1/shared/<id>`) inside the child's private mount namespace.
///
/// Because `shared_rw` lives on the root-only RW exFAT mount and `shared_public` lives on the
/// globally RO bind mount `/media/tf1`, this grants the app write access ONLY to its own
/// `GIZLET_SHARED_DIR` while `apps/`, other apps' `shared/`, and all user files on `/media/tf1`
/// remain read-only (`EROFS`) and `/run/gizlet/tf1-rw` stays inaccessible (`EACCES`).
#[cfg(target_os = "linux")]
pub fn bind_app_tf1_shared(shared_public: &Path, shared_rw: &Path) -> Result<(), String> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let rw_meta = fs::symlink_metadata(shared_rw)
        .map_err(|e| format!("shared rw {}: {e}", shared_rw.display()))?;
    if rw_meta.file_type().is_symlink() || !rw_meta.file_type().is_dir() {
        return Err(format!("shared rw {} is not a real directory", shared_rw.display()));
    }
    let pub_meta = fs::symlink_metadata(shared_public)
        .map_err(|e| format!("shared public {}: {e}", shared_public.display()))?;
    if pub_meta.file_type().is_symlink() || !pub_meta.file_type().is_dir() {
        return Err(format!("shared public {} is not a real directory", shared_public.display()));
    }

    let src = CString::new(shared_rw.as_os_str().as_bytes())
        .map_err(|_| "invalid shared rw path".to_string())?;
    let tgt = CString::new(shared_public.as_os_str().as_bytes())
        .map_err(|_| "invalid shared public path".to_string())?;

    if unsafe {
        libc::mount(
            src.as_ptr(),
            tgt.as_ptr(),
            std::ptr::null(),
            libc::MS_BIND,
            std::ptr::null(),
        )
    } != 0
    {
        return Err(format!(
            "bind mount {} -> {}: {}",
            shared_rw.display(),
            shared_public.display(),
            io::Error::last_os_error()
        ));
    }
    Ok(())
}

/// Bind-remounts `path` read-only and non-executable (`ro,noexec,nosuid,nodev`) inside the
/// calling process's private mount namespace. No-op when `path` does not exist.
#[cfg(target_os = "linux")]
fn remount_dir_ro_noexec(path: &Path) -> Result<(), String> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    if !meta.is_dir() {
        return Err(format!("{} must be a real directory", path.display()));
    }
    let target = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| format!("invalid mount path {}", path.display()))?;
    if unsafe {
        libc::mount(
            target.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            libc::MS_BIND,
            std::ptr::null(),
        )
    } != 0
    {
        return Err(format!("bind mount {}: {}", path.display(), io::Error::last_os_error()));
    }
    let flags = preserved_mount_flags(&target)
        | libc::MS_BIND
        | libc::MS_REMOUNT
        | libc::MS_RDONLY
        | libc::MS_NOEXEC
        | libc::MS_NOSUID
        | libc::MS_NODEV;
    if unsafe { libc::mount(std::ptr::null(), target.as_ptr(), std::ptr::null(), flags, std::ptr::null()) } != 0 {
        return Err(format!("remount ro,noexec {}: {}", path.display(), io::Error::last_os_error()));
    }
    Ok(())
}

/// Locks `/home` and `/run/gizlet/profile/home` read-only and non-executable inside an app's
/// private mount namespace so ordinary apps cannot write or execute anything in the profile home.
#[cfg(target_os = "linux")]
pub fn remount_home_ro_noexec() -> Result<(), String> {
    remount_dir_ro_noexec(Path::new("/home"))?;
    remount_dir_ro_noexec(Path::new("/run/gizlet/profile/home"))?;
    Ok(())
}

/// Creates `dir`'s missing ancestors, each 0755 whatever the umask: root's CLI runs under umask
/// 077, and programs without root pass through `/run/gizlet` to their profile, the site and the
/// confirmation queue. Ancestors already there keep their modes.
pub fn create_traversable_parents(dir: &Path) -> io::Result<()> {
    let mut missing: Vec<&Path> = dir.ancestors().skip(1).take_while(|a| !a.as_os_str().is_empty() && !a.is_dir()).collect();
    missing.reverse();
    for folder in missing {
        match fs::create_dir(folder) {
            Ok(()) => set_mode(folder, 0o755)?,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Creates `dir` and its parents if missing; `dir` itself only its owner can enter.
pub(crate) fn create_private_dir(dir: &Path) -> io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    fs::create_dir_all(dir)?;
    set_mode(dir, 0o700)
}

fn new_private_file(path: &Path) -> io::Result<File> {
    let mut options = File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

pub(crate) fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
        Ok(())
    }
}

/// The user of the process at the other end of `stream` (`SO_PEERCRED`).
#[cfg(unix)]
pub fn peer_uid(stream: &std::os::unix::net::UnixStream) -> io::Result<u32> {
    let fd = std::os::fd::AsRawFd::as_raw_fd(stream);
    #[cfg(target_os = "linux")]
    {
        let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let ok = unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED, (&mut cred as *mut libc::ucred).cast(), &mut len) };
        if ok != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(cred.uid)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let (mut uid, mut gid) = (0, 0);
        if unsafe { libc::getpeereid(fd, &mut uid, &mut gid) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(uid)
    }
}

/// The flags of the mount at `target` that remounting it must keep.
#[cfg(target_os = "linux")]
pub fn preserved_mount_flags(target: &std::ffi::CStr) -> libc::c_ulong {
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(target.as_ptr(), &mut st) } != 0 {
        return 0;
    }
    let mut flags: libc::c_ulong = 0;
    if st.f_flag & (libc::ST_NOEXEC as libc::c_ulong) != 0 {
        flags |= libc::MS_NOEXEC;
    }
    if st.f_flag & (libc::ST_NOATIME as libc::c_ulong) != 0 {
        flags |= libc::MS_NOATIME;
    }
    if st.f_flag & (libc::ST_NODIRATIME as libc::c_ulong) != 0 {
        flags |= libc::MS_NODIRATIME;
    }
    if st.f_flag & (libc::ST_RELATIME as libc::c_ulong) != 0 {
        flags |= libc::MS_RELATIME;
    }
    if st.f_flag & (libc::ST_SYNCHRONOUS as libc::c_ulong) != 0 {
        flags |= libc::MS_SYNCHRONOUS;
    }
    flags
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("gizlet-accounts-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn each_id_gets_its_own_uid_once_and_keeps_it() {
        let prefix = temp("assign");
        let table = assign(&prefix, &["io.gizlet.retroarch", "io.gizlet.ppsspp"]).unwrap();
        assert_eq!(table.get("io.gizlet.retroarch"), Some(FIRST_UID));
        assert_eq!(table.get("io.gizlet.ppsspp"), Some(FIRST_UID + 1));
        // Asked again, nothing changes; a new ID comes after every UID given.
        let table = assign(&prefix, &["io.gizlet.ppsspp", "dev.example.tailsplit"]).unwrap();
        assert_eq!(table.get("io.gizlet.ppsspp"), Some(FIRST_UID + 1));
        assert_eq!(table.get("dev.example.tailsplit"), Some(FIRST_UID + 2));
        assert_eq!(uid_of(&prefix, "io.gizlet.retroarch"), Some(FIRST_UID));
        assert_eq!(uid_of(&prefix, "dev.example.unknown"), None);
        let text = fs::read_to_string(Table::path(&prefix)).unwrap();
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(json["schema"], 1);
        assert_eq!(json["ids"]["io.gizlet.retroarch"], 20000);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(Table::path(&prefix)).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert!(assign(&prefix, &["Not An ID"]).is_err());
        let _ = fs::remove_dir_all(&prefix);
    }

    #[test]
    fn uids_are_never_reused() {
        // An ID removed from the table by hand does not give its UID to the next one.
        let mut table = Table::parse(br#"{"schema":1,"ids":{"dev.example.a":20000,"dev.example.c":20007}}"#);
        assert_eq!(table.assign("dev.example.b").unwrap(), 20008);
        // Past the last UID, a free one below.
        let mut full = Table::parse(br#"{"schema":1,"ids":{"dev.example.a":20000,"dev.example.z":59999}}"#);
        assert_eq!(full.assign("dev.example.b").unwrap(), 20001);
    }

    #[test]
    fn a_damaged_table_never_names_root_or_a_shared_uid() {
        let table = Table::parse(br#"{"schema":1,"ids":{"dev.example.root":0,"dev.example.home":1000,"dev.example.high":60000,
            "dev.example.a":20001,"dev.example.b":20001,"Bad ID":20002}}"#);
        assert_eq!(table.ids().len(), 1, "{table:?}");
        assert_eq!(table.get("dev.example.a"), Some(20001));
        assert_eq!(Table::parse(b"not json").ids().len(), 0);
    }

    #[test]
    fn apps_get_the_home_group_and_the_hardware_groups_the_base_has() {
        let group = "root:x:0:\naudio:x:29:\nvideo:x:44:\ninput:x:101:\nother:x:5:\n";
        assert_eq!(groups_from(group), [1000, 101, 44, 29], "render is missing and left out");
        assert_eq!(groups_from(""), [1000]);
    }

    /// As root only, as on Gizlet OS (`sudo cargo test` on Linux): a program
    /// started with an app's credentials has its user, group and groups, umask
    /// 077, no capabilities and no new privileges.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_program_runs_as_the_app_with_no_way_back_to_root() {
        if !is_root() {
            return;
        }
        let user = Credentials { groups: vec![HOME_GID, 44], ..Credentials::app(20123) };
        let mut cmd = std::process::Command::new("/bin/sh");
        cmd.args(["-c", "id -u; id -g; id -G; umask; grep -E '^(NoNewPrivs|CapEff|CapPrm):' /proc/self/status"]);
        user.apply(&mut cmd);
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let text = String::from_utf8_lossy(&out.stdout);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!([lines[0], lines[1], lines[3]], ["20123", "20123", "0077"], "{text}");
        let mut groups: Vec<&str> = lines[2].split(' ').collect();
        groups.sort();
        assert_eq!(groups, ["1000", "20123", "44"], "{text}");
        for line in ["NoNewPrivs:\t1", "CapEff:\t0000000000000000", "CapPrm:\t0000000000000000"] {
            assert!(lines.contains(&line), "{line} in {text}");
        }
    }

    #[test]
    fn root_programs_keep_their_configuration_out_of_the_apps_home() {
        let (set, remove) = root_env(Path::new(ROOT_HOME));
        for (key, value) in &set {
            assert!(value.starts_with(ROOT_HOME) && !value.starts_with("/home"), "{key}={}", value.display());
        }
        assert_eq!(set.iter().map(|(k, _)| *k).collect::<Vec<_>>(), ["HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME"]);
        assert!(remove.contains(&"XDG_CACHE_HOME") && remove.contains(&"XDG_CONFIG_DIRS"));
        // Root only in a user namespace of an app's is no root here.
        assert!(is_initial_uid_map("         0          0 4294967295\n"));
        assert!(!is_initial_uid_map("         0      20007          1\n"));
        assert!(!is_initial_uid_map(""));
    }

    #[test]
    fn ensure_system_path_fills_missing_defaults_without_dropping_existing_entries() {
        let split = |v: std::ffi::OsString| -> Vec<PathBuf> { std::env::split_paths(&v).collect() };
        let defaults: Vec<PathBuf> = SYSTEM_PATH_DIRS.iter().map(PathBuf::from).collect();
        assert_eq!(split(ensure_system_path(None)), defaults);
        assert_eq!(split(ensure_system_path(Some(std::ffi::OsStr::new("")))), defaults);
        assert_eq!(split(ensure_system_path(Some(std::ffi::OsStr::new("::")))), defaults);

        let custom = std::env::join_paths(["/opt/tools/bin", "/usr/bin"]).unwrap();
        let merged = split(ensure_system_path(Some(custom.as_os_str())));
        assert_eq!(
            merged,
            vec![
                PathBuf::from("/opt/tools/bin"),
                PathBuf::from("/usr/bin"),
                PathBuf::from("/usr/sbin"),
                PathBuf::from("/sbin"),
                PathBuf::from("/bin"),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn roots_home_is_its_own_folder_and_never_a_link() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp("root-home");
        let home = dir.join("run/gizlet/root");
        root_home(&home).unwrap_or_else(|e| assert_eq!(e.kind(), io::ErrorKind::PermissionDenied, "{e}"));
        if is_root() {
            assert_eq!(fs::metadata(&home).unwrap().permissions().mode() & 0o777, 0o700);
            // A link an app might have put there is replaced, not followed.
            fs::remove_dir(&home).unwrap();
            std::os::unix::fs::symlink(&dir, &home).unwrap();
            root_home(&home).unwrap();
            assert!(fs::symlink_metadata(&home).unwrap().is_dir());
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_service_keeps_only_the_networking_capabilities_it_declares() {
        let declared = |list: &[&str]| list.iter().map(|c| c.to_string()).collect::<Vec<_>>();
        let service = Credentials::service(20004, &declared(&["CAP_NET_RAW", "CAP_SYS_ADMIN", "CAP_NET_ADMIN", "CAP_NET_RAW"]));
        assert_eq!(service.capabilities.as_deref(), Some(&[12, 13][..]), "only networking, each once");
        assert_eq!((service.uid, service.gid, service.groups.len(), service.umask), (20004, 20004, 0, None));
        assert_eq!(Credentials::service(20005, &[]).capabilities.as_deref(), Some(&[][..]));
        let app = Credentials::app(20006);
        assert_eq!((app.capabilities, app.umask, app.groups[0]), (None, Some(0o077), HOME_GID));
    }

    /// As root only, as on Gizlet OS (`sudo cargo test` on Linux): a service
    /// dropped to its user keeps exactly its declared capabilities, ambient
    /// so its entry has them, and its bounding set holds nothing else; one
    /// declaring none has no capabilities and no new privileges.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_service_runs_as_its_user_with_its_capabilities_only() {
        if !is_root() {
            return;
        }
        let status = |user: Credentials| {
            let mut cmd = std::process::Command::new("/bin/sh");
            cmd.args(["-c", "id -u; id -G; grep -E '^(Cap(Prm|Eff|Inh|Bnd|Amb)|NoNewPrivs):' /proc/self/status"]);
            user.apply(&mut cmd);
            let out = cmd.output().unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        let text = status(Credentials::service(20124, &["CAP_NET_ADMIN".to_string()]));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!([lines[0], lines[1]], ["20124", "20124"], "{text}");
        for line in ["CapPrm:\t0000000000001000", "CapEff:\t0000000000001000", "CapInh:\t0000000000001000",
                     "CapBnd:\t0000000000001000", "CapAmb:\t0000000000001000", "NoNewPrivs:\t0"] {
            assert!(lines.contains(&line), "{line} in {text}");
        }
        let text = status(Credentials::service(20125, &[]));
        for line in ["CapPrm:\t0000000000000000", "CapEff:\t0000000000000000", "CapAmb:\t0000000000000000",
                     "CapBnd:\t0000000000000000", "NoNewPrivs:\t1"] {
            assert!(text.lines().any(|l| l == line), "{line} in {text}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn folders_above_run_files_stay_traversable_under_roots_umask() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp("traversable");
        let old = unsafe { libc::umask(0o077) };
        let made = create_traversable_parents(&root.join("run/gizlet/confirm/1.json"));
        unsafe { libc::umask(old) };
        made.unwrap();
        for dir in ["run", "run/gizlet", "run/gizlet/confirm"] {
            assert_eq!(fs::metadata(root.join(dir)).unwrap().permissions().mode() & 0o777, 0o755, "{dir}");
        }
        assert!(!root.join("run/gizlet/confirm/1.json").exists(), "only the folders above it");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn an_app_is_dropped_to_its_user_by_its_command_line() {
        let mut cmd = std::process::Command::new("/data/device/packages/apps/dev.example.game/bin/game");
        cmd.args(["--level", "2"]).current_dir("/data/device/packages/apps/dev.example.game").env("GIZLET_APP_ID", "dev.example.game").env_remove("GIZLET_BROKERED_FOR");
        let user = Credentials { groups: vec![HOME_GID, 44, 29], ..Credentials::app(20007) };
        let wrapped = user.wrap(&cmd, Path::new("/run/gizlet/bin/gizlet"));
        let args: Vec<String> = wrapped.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(wrapped.get_program(), "/run/gizlet/bin/gizlet");
        assert_eq!(args, [DROP_PRIVILEGES, "20007", "20007", "1000,44,29", "77", "--", "/data/device/packages/apps/dev.example.game/bin/game", "--level", "2"]);
        assert_eq!(wrapped.get_current_dir(), cmd.get_current_dir());
        let envs: Vec<_> = wrapped.get_envs().collect();
        assert!(envs.contains(&(std::ffi::OsStr::new("GIZLET_APP_ID"), Some(std::ffi::OsStr::new("dev.example.game")))));
        assert!(envs.contains(&(std::ffi::OsStr::new("GIZLET_BROKERED_FOR"), None)), "what was taken away stays away");
        // And read back as it was.
        let (parsed, program) = Credentials::parse_drop(&args[1..]).unwrap();
        assert_eq!(parsed, user);
        assert_eq!(program, ["/data/device/packages/apps/dev.example.game/bin/game", "--level", "2"]);
        // Never root, a user not given to an app, a group other than its own, root's group, or no program.
        for refused in [
            &["0", "0", "-", "7", "--", "/bin/sh"][..],
            &["1000", "1000", "-", "7", "--", "/bin/sh"],
            &["20007", "20008", "-", "7", "--", "/bin/sh"],
            &["20007", "20007", "1000,0", "7", "--", "/bin/sh"],
            &["20007", "20007", "-", "7", "--"],
            &["20007", "20007", "-", "9999", "--", "/bin/sh"],
            &["20007", "20007", "-", "7", "/bin/sh"],
        ] {
            let refused: Vec<String> = refused.iter().map(|s| s.to_string()).collect();
            assert!(Credentials::parse_drop(&refused).is_none(), "{refused:?}");
        }
    }

    #[test]
    fn resolve_tf1_shared_bind_allows_only_own_canonical_dir() {
        let tf1_pub = Path::new("/media/tf1");
        let tf1_rw = Path::new("/run/gizlet/tf1-rw/mnt");

        let ok = resolve_tf1_shared_bind(
            "io.gizlet.demo",
            Path::new("/media/tf1/shared/io.gizlet.demo"),
            tf1_pub,
            tf1_rw,
        );
        assert_eq!(
            ok,
            Some((
                PathBuf::from("/media/tf1/shared/io.gizlet.demo"),
                PathBuf::from("/run/gizlet/tf1-rw/mnt/shared/io.gizlet.demo"),
            ))
        );

        // Reject other app's shared dir, apps/, root, traversal, or legacy ext4 shared dir.
        for bad in [
            ("io.gizlet.demo", "/media/tf1/shared/io.gizlet.other"),
            ("io.gizlet.demo", "/media/tf1/apps/io.gizlet.demo"),
            ("io.gizlet.demo", "/media/tf1"),
            ("io.gizlet.demo", "/var/lib/gizlet/device/shared/io.gizlet.demo"),
            ("../escape", "/media/tf1/shared/../escape"),
            ("io.gizlet.demo", "/media/tf1/shared/io.gizlet.demo/.."),
        ] {
            assert_eq!(
                resolve_tf1_shared_bind(bad.0, Path::new(bad.1), tf1_pub, tf1_rw),
                None,
                "must reject {bad:?}"
            );
        }
    }
}
