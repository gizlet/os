//! Permissions: what an app may ask of the root side beyond what every app may.
//!
//! An app lists the permissions it uses in `gizlet.toml`, and its build writes them into
//! `manifest.json` (`permissions`); only apps declare them. Each profile keeps which of them its
//! person granted, app by app, in `launcher/permissions.json` (root's, 0600), so what one profile
//! allows never reaches another, a child's included:
//!
//! ```json
//! { "schema": 1,
//!   "apps": { "io.gizlet.arcade-hall": { "granted": ["apps.read", "apps.launch"], "reviewed_version": "0.2.0" } } }
//! ```
//!
//! When `gizlet run` starts an app, the root side works out what it gets ([`effective`]): what it
//! declares and the profile granted, cut down in kids mode, or only the read-only pair while a
//! launcher is tried out; the host proxy (`gizlet_session::host_broker`) refuses everything else.
//!
//! An update keeps what was granted for permissions it still declares and drops the rest
//! ([`reconcile_everywhere`]), so a permission an update adds, or one it brings back, starts
//! ungranted. Uninstalling an app forgets it in every profile, and any profile that started it as
//! its launcher goes back to the built-in one ([`forget_everywhere`]).

use crate::apps::Kind;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

/// A permission an app may declare.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Permission {
    /// The installed apps and services, their icons, and how the last app ended.
    AppsRead,
    /// Handing the screen to another installed app, or bringing back one playing in the background.
    AppsLaunch,
    /// Battery, network, Bluetooth, sound, brightness, downloads and what plays in the background.
    StatusRead,
    /// Handing the screen to a page of the built-in Launcher.
    SystemOpen,
    /// The system volume, the backlight, background playback, downloads and sleep.
    DeviceControl,
    /// Files on the TF2 card and other removable storage.
    FsExternal,
    /// Every app's saves in the current profile.
    SavesManage,
    /// Storage use, installing packages from files, and uninstalling.
    PackagesManage,
    /// Inspecting mounted volumes, refreshing the file index, and stateless rule matching.
    AssetsScan,
    /// Batch-installing apps from the Gizlet Store after user confirmation.
    StoreInstall,
}

impl Permission {
    pub const ALL: [Permission; 10] = [
        Permission::AppsRead,
        Permission::AppsLaunch,
        Permission::StatusRead,
        Permission::SystemOpen,
        Permission::DeviceControl,
        Permission::FsExternal,
        Permission::SavesManage,
        Permission::PackagesManage,
        Permission::AssetsScan,
        Permission::StoreInstall,
    ];

    /// Its ID in `gizlet.toml`, `manifest.json`, the grants and the protocol.
    pub fn id(self) -> &'static str {
        match self {
            Permission::AppsRead => "apps.read",
            Permission::AppsLaunch => "apps.launch",
            Permission::StatusRead => "status.read",
            Permission::SystemOpen => "system.open",
            Permission::DeviceControl => "device.control",
            Permission::FsExternal => "fs.external",
            Permission::SavesManage => "saves.manage",
            Permission::PackagesManage => "packages.manage",
            Permission::AssetsScan => "assets.scan",
            Permission::StoreInstall => "store.install",
        }
    }

    pub fn parse(id: &str) -> Option<Permission> {
        Permission::ALL.into_iter().find(|p| p.id() == id)
    }

    /// Never given in kids mode: files, saves, packages, asset scanning and Store installs.
    pub fn kids_blocked(self) -> bool {
        matches!(
            self,
            Permission::FsExternal
                | Permission::SavesManage
                | Permission::PackagesManage
                | Permission::AssetsScan
                | Permission::StoreInstall
        )
    }

    /// Only reads: what a launcher being tried out gets.
    pub fn read_only(self) -> bool {
        matches!(self, Permission::AppsRead | Permission::StatusRead)
    }

    /// What a launcher usually needs, offered switched on when a profile picks one as its launcher;
    /// files, saves, packages, asset scanning and Store installs always start off.
    pub fn launcher_default(self) -> bool {
        !self.kids_blocked()
    }
}

/// The permissions in `ids` this system knows, in [`Permission::ALL`]'s order, each once.
pub fn parse_all<S: AsRef<str>>(ids: &[S]) -> Vec<Permission> {
    let set: BTreeSet<Permission> = ids.iter().filter_map(|id| Permission::parse(id.as_ref())).collect();
    set.into_iter().collect()
}

/// Why a manifest of `kind` cannot declare `declared` as its `permissions`: only apps declare
/// them, each a known permission, once.
pub fn declared_problem(kind: Kind, declared: &[String]) -> Option<String> {
    if declared.is_empty() {
        return None;
    }
    if kind != Kind::App {
        return Some(format!("only apps may declare permissions, not {}", crate::apps::kind_word(kind)));
    }
    let mut seen = BTreeSet::new();
    for id in declared {
        if Permission::parse(id).is_none() {
            let known: Vec<&str> = Permission::ALL.iter().map(|p| p.id()).collect();
            return Some(format!("unknown permission {id:?}; permissions are {}", known.join(", ")));
        }
        if !seen.insert(id.as_str()) {
            return Some(format!("the permission {id} is declared twice"));
        }
    }
    None
}

/// How `gizlet run` starts an app.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// The profile's launcher, started in place of the built-in one's home.
    Launcher,
    /// A launcher tried out from the built-in Launcher before choosing it: it reads, nothing more.
    Preview,
    /// Any app, started from a launcher or a shell.
    #[default]
    App,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Launcher => "launcher",
            Mode::Preview => "preview",
            Mode::App => "app",
        }
    }

    pub fn parse(word: &str) -> Option<Mode> {
        [Mode::Launcher, Mode::Preview, Mode::App].into_iter().find(|m| m.as_str() == word)
    }

    /// Runs in place of the built-in Launcher's home: a launcher, or one being tried out.
    pub fn is_launcher(self) -> bool {
        matches!(self, Mode::Launcher | Mode::Preview)
    }
}

/// What an app gets: what it `declared` and its profile `granted`, or only the read-only ones it
/// declared while it is tried out; in kids mode never files, saves or packages.
pub fn effective(declared: &[Permission], granted: &BTreeSet<Permission>, mode: Mode, kids: bool) -> BTreeSet<Permission> {
    let mut set: BTreeSet<Permission> = match mode {
        Mode::Preview => declared.iter().copied().filter(|p| p.read_only()).collect(),
        Mode::Launcher | Mode::App => declared.iter().copied().filter(|p| granted.contains(p)).collect(),
    };
    if kids {
        set.retain(|p| !p.kids_blocked());
    }
    set
}

/// The grants file, relative to a profile's folder.
pub const FILE: &str = "launcher/permissions.json";
const SCHEMA: u32 = 1;

/// What one profile granted one app.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grant {
    /// Permission IDs, sorted; unknown ones (from a newer system) are kept but give nothing.
    #[serde(default)]
    pub granted: Vec<String>,
    /// The version whose permissions the person last looked at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewed_version: Option<String>,
    /// What the versions looked at declared, sorted: the permissions the person decided on,
    /// granted or left off, so an update asks only about what it adds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reviewed: Vec<String>,
}

impl Grant {
    /// The person looked at `version`'s permissions, `declared`.
    fn looked_at(&mut self, version: &str, declared: &[Permission]) {
        self.reviewed_version = Some(version.to_string());
        for permission in declared {
            if !self.reviewed.iter().any(|p| p == permission.id()) {
                self.reviewed.push(permission.id().to_string());
            }
        }
        self.reviewed.sort();
    }
}

/// What a profile granted, app by app.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grants {
    schema: u32,
    #[serde(default)]
    apps: BTreeMap<String, Grant>,
}

impl Default for Grants {
    fn default() -> Self {
        Grants { schema: SCHEMA, apps: BTreeMap::new() }
    }
}

impl Grants {
    /// The grants of the profile whose folder is `profile`.
    pub fn path(profile: &Path) -> PathBuf {
        profile.join(FILE)
    }

    /// The grants in `path`; none when the file is missing or cannot be read, so a damaged file
    /// takes permissions away rather than giving any.
    pub fn load(path: &Path) -> Grants {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Grants>(&bytes).ok())
            .filter(|g| g.schema == SCHEMA)
            .map(|mut g| {
                g.apps.retain(|id, _| gizlet_base::names::is_valid_id(id));
                g
            })
            .unwrap_or_default()
    }

    /// Writes the grants whole, readable by root alone, so a power cut keeps the old copy.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let mut bytes = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        bytes.push(b'\n');
        write_private(path, &bytes)
    }

    /// Changes the grants in `path` as `change` says, and saves them when it says it changed
    /// anything (which it returns). Every writer of the file does so under one lock beside it
    /// ([`LOCK`]), so the Launcher, installs and uninstalls, each in a process of its own, never
    /// write back what another just changed.
    pub fn update(path: &Path, change: impl FnOnce(&mut Grants) -> bool) -> io::Result<bool> {
        let _lock = lock(path)?;
        let mut grants = Grants::load(path);
        let changed = change(&mut grants);
        if changed {
            grants.save(path)?;
        }
        Ok(changed)
    }

    pub fn get(&self, id: &str) -> Option<&Grant> {
        self.apps.get(id)
    }

    /// The permissions this system knows that the profile granted `id`.
    pub fn granted(&self, id: &str) -> BTreeSet<Permission> {
        self.apps.get(id).map_or_else(BTreeSet::new, |g| parse_all(&g.granted).into_iter().collect())
    }

    /// Grants or takes back `permission` for `id`; the person looked at `version`'s permissions,
    /// `declared`.
    pub fn set(&mut self, id: &str, permission: Permission, on: bool, version: &str, declared: &[Permission]) {
        let grant = self.apps.entry(id.to_string()).or_default();
        grant.granted.retain(|p| p != permission.id());
        if on {
            grant.granted.push(permission.id().to_string());
            grant.granted.sort();
        }
        grant.looked_at(version, declared);
    }

    /// Grants `id` exactly `permissions` and marks `version`'s, `declared`, as looked at.
    pub fn set_all(&mut self, id: &str, permissions: &BTreeSet<Permission>, version: &str, declared: &[Permission]) {
        let grant = self.apps.entry(id.to_string()).or_default();
        grant.granted = permissions.iter().map(|p| p.id().to_string()).collect();
        grant.granted.sort();
        grant.looked_at(version, declared);
    }

    /// The person looked at `version`'s permissions of `id`, `declared`, without changing them.
    pub fn review(&mut self, id: &str, version: &str, declared: &[Permission]) {
        self.apps.entry(id.to_string()).or_default().looked_at(version, declared);
    }

    /// What `id`'s `version` declares that is still to be decided on: declared, not granted,
    /// and in no version the person looked at, as one an update adds. A permission the person
    /// left off stays decided.
    pub fn unreviewed(&self, id: &str, declared: &[Permission], version: &str) -> Vec<Permission> {
        let grant = self.apps.get(id);
        if grant.and_then(|g| g.reviewed_version.as_deref()) == Some(version) {
            return Vec::new();
        }
        let granted = self.granted(id);
        let reviewed = |p: &Permission| grant.is_some_and(|g| g.reviewed.iter().any(|r| r == p.id()));
        declared.iter().copied().filter(|p| !granted.contains(p) && !reviewed(p)).collect()
    }

    /// Takes back what `id` no longer declares, and forgets it was decided on, so a later
    /// version that brings it back asks again; true when anything changed.
    pub fn reconcile(&mut self, id: &str, declared: &[String]) -> bool {
        let Some(grant) = self.apps.get_mut(id) else { return false };
        let before = (grant.granted.len(), grant.reviewed.len());
        grant.granted.retain(|p| declared.iter().any(|d| d == p));
        grant.reviewed.retain(|p| declared.iter().any(|d| d == p));
        (grant.granted.len(), grant.reviewed.len()) != before
    }

    /// Forgets `id`; true when it had an entry.
    pub fn forget(&mut self, id: &str) -> bool {
        self.apps.remove(id).is_some()
    }

    /// How many of `declared` the profile granted.
    pub fn count(&self, id: &str, declared: &[Permission]) -> usize {
        let granted = self.granted(id);
        declared.iter().filter(|p| granted.contains(p)).count()
    }
}

/// The lock every change of a profile's grants holds, beside them: the grants file itself is
/// replaced whole by each save, so it cannot be the lock.
pub const LOCK: &str = "permissions.lock";

/// Holds the lock beside the grants in `path` until dropped, waiting while another writer has it.
fn lock(path: &Path) -> io::Result<std::fs::File> {
    let lock = path.with_file_name(LOCK);
    if let Some(dir) = lock.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let file = std::fs::File::options().create(true).truncate(false).write(true).open(&lock)?;
    file.lock()?;
    Ok(file)
}

/// Every profile's folder under the data root `prefix`.
fn profile_dirs(prefix: &Path) -> Vec<PathBuf> {
    gizlet_base::profiles::Profiles::new(prefix.to_path_buf()).list().into_iter().map(|p| prefix.join("profiles").join(p.id)).collect()
}

/// After `manifest` was installed: every profile keeps only grants it still declares.
pub fn reconcile_everywhere(prefix: &Path, manifest: &crate::apps::Manifest) {
    for dir in profile_dirs(prefix) {
        let path = Grants::path(&dir);
        if !path.is_file() {
            continue;
        }
        if let Err(error) = Grants::update(&path, |grants| grants.reconcile(&manifest.id, &manifest.permissions)) {
            eprintln!("gizlet: cannot update {}: {error}", path.display());
        }
    }
}

/// After `id` was uninstalled: no profile keeps grants for it or starts it as its launcher.
pub fn forget_everywhere(prefix: &Path, id: &str) {
    for dir in profile_dirs(prefix) {
        let path = Grants::path(&dir);
        if path.is_file() {
            if let Err(error) = Grants::update(&path, |grants| grants.forget(id)) {
                eprintln!("gizlet: cannot update {}: {error}", path.display());
            }
        }
        let settings_path = gizlet_base::settings::settings_path(&dir);
        if settings_path.is_file() {
            let mut settings = gizlet_base::settings::Settings::load(&settings_path);
            if settings.launcher.as_deref() == Some(id) {
                settings.launcher = None;
                if let Err(error) = settings.save(&settings_path) {
                    eprintln!("gizlet: cannot update {}: {error}", settings_path.display());
                }
            }
        }
    }
}

/// What an app runs with, worked out by the root side from the files it alone can write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Context {
    pub app_id: String,
    pub mode: Mode,
    /// The current profile runs in kids mode.
    pub kids: bool,
    pub profile_id: String,
    pub profile_dir: PathBuf,
    /// What the app gets.
    pub effective: BTreeSet<Permission>,
}

impl Context {
    /// The context of `manifest`'s app started as `mode` in the current profile of `prefix`.
    pub fn resolve(prefix: &Path, manifest: &crate::apps::Manifest, mode: Mode) -> Result<Context, String> {
        let profiles = gizlet_base::profiles::Profiles::new(prefix.to_path_buf());
        let profile_id = profiles.current_id()?;
        let profile_dir = profiles.current_dir()?;
        let parental = gizlet_base::parental::Parental::read(&gizlet_base::parental::Parental::path_in(prefix))
            .map_err(|e| format!("cannot read parental controls: {e}"))?;
        let kids = parental.kids(&profile_id);
        let declared = if manifest.kind() == Kind::App { parse_all(&manifest.permissions) } else { Vec::new() };
        let grants = Grants::load(&Grants::path(&profile_dir));
        let effective = effective(&declared, &grants.granted(&manifest.id), mode, kids);
        Ok(Context { app_id: manifest.id.clone(), mode, kids, profile_id, profile_dir, effective })
    }

    pub fn has(&self, permission: Permission) -> bool {
        self.effective.contains(&permission)
    }

    /// The permission IDs it gets, in [`Permission::ALL`]'s order.
    pub fn capabilities(&self) -> Vec<&'static str> {
        self.effective.iter().map(|p| p.id()).collect()
    }
}

/// [`gizlet_base::write_atomic`] for a file only its owner reads: written as 0600 from the start.
pub fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_private_with_mtime(path, bytes, None)
}

/// Set an optional modification time before the new file becomes visible to watchers.
pub fn write_private_with_mtime(path: &Path, bytes: &[u8], mtime: Option<std::time::SystemTime>) -> io::Result<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = path.with_file_name(format!(".{name}.{}.{}.tmp", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
    let written = (|| {
        let mut options = std::fs::File::options();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&tmp)?;
        file.write_all(bytes)?;
        if let Some(time) = mtime {
            file.set_modified(time)?;
        }
        file.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written?;
    gizlet_base::sync_parent_dir(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use Permission::*;

    fn set(list: &[Permission]) -> BTreeSet<Permission> {
        list.iter().copied().collect()
    }

    #[test]
    fn ids_round_trip_and_unknown_ones_are_dropped() {
        for p in Permission::ALL {
            assert_eq!(Permission::parse(p.id()), Some(p));
        }
        assert_eq!(Permission::parse("apps.write"), None);
        assert_eq!(parse_all(&["status.read", "nope", "apps.read", "status.read"]), vec![AppsRead, StatusRead]);
    }

    #[test]
    fn only_apps_declare_known_permissions_once() {
        let ok = vec!["apps.read".to_string(), "fs.external".to_string()];
        assert_eq!(declared_problem(Kind::App, &ok), None);
        assert_eq!(declared_problem(Kind::Service, &[]), None, "nothing declared is fine for any kind");
        assert!(declared_problem(Kind::Service, &ok).unwrap().contains("only apps"));
        assert!(declared_problem(Kind::Runtime, &ok).unwrap().contains("only apps"));
        assert!(declared_problem(Kind::App, &["apps.write".into()]).unwrap().contains("unknown permission"));
        assert!(declared_problem(Kind::App, &["apps.read".into(), "apps.read".into()]).unwrap().contains("twice"));
    }

    #[test]
    fn a_manifest_declares_permissions_for_an_app_only() {
        let manifest = |kind: &str, permissions: &str| {
            format!(
                r#"{{"schema":3,"kind":"{kind}","id":"io.gizlet.hall","name":"Hall","version":"1","tier":"lite","target":"aarch64-unknown-linux-gnu","entry":"hall"{permissions}}}"#
            )
        };
        let app = crate::apps::Manifest::parse(&manifest("app", r#","permissions":["apps.read","apps.launch"]"#)).unwrap();
        assert_eq!(app.permissions, ["apps.read", "apps.launch"]);
        assert!(serde_json::to_string(&app).unwrap().contains(r#""permissions":["apps.read","apps.launch"]"#));
        let older = crate::apps::Manifest::parse(&manifest("app", "")).unwrap();
        assert!(older.permissions.is_empty());
        assert!(!serde_json::to_string(&older).unwrap().contains("permissions"), "nothing written for none");
        let service = crate::apps::Manifest::parse(&manifest("service", r#","permissions":["apps.read"]"#)).unwrap_err();
        assert!(service.contains("only apps"), "{service}");
        let unknown = crate::apps::Manifest::parse(&manifest("app", r#","permissions":["root.shell"]"#)).unwrap_err();
        assert!(unknown.contains("unknown permission"), "{unknown}");
    }

    #[test]
    fn an_app_gets_what_it_declares_and_its_profile_granted() {
        let declared = [AppsRead, AppsLaunch, FsExternal];
        let granted = set(&[AppsRead, FsExternal, SavesManage]);
        assert_eq!(effective(&declared, &granted, Mode::App, false), set(&[AppsRead, FsExternal]), "granted but undeclared gives nothing");
        assert_eq!(effective(&declared, &granted, Mode::Launcher, false), set(&[AppsRead, FsExternal]));
        assert!(effective(&declared, &BTreeSet::new(), Mode::Launcher, false).is_empty());
    }

    #[test]
    fn kids_mode_never_gives_files_saves_or_packages() {
        let declared = Permission::ALL;
        let granted = set(&Permission::ALL);
        let kids = effective(&declared, &granted, Mode::Launcher, true);
        assert_eq!(kids, set(&[AppsRead, AppsLaunch, StatusRead, SystemOpen, DeviceControl]));
        assert_eq!(Permission::ALL.len(), 10);
        for p in [AssetsScan, StoreInstall] {
            assert!(p.kids_blocked(), "{p:?} must be blocked in kids mode");
            assert!(!p.launcher_default(), "{p:?} must not default on for launchers");
            assert!(!p.read_only(), "{p:?} must not be read-only preview");
        }
        assert_eq!(Permission::parse("assets.scan"), Some(AssetsScan));
        assert_eq!(Permission::parse("store.install"), Some(StoreInstall));
    }

    #[test]
    fn a_launcher_tried_out_only_reads_what_it_declares() {
        let declared = [AppsRead, AppsLaunch, SystemOpen, DeviceControl];
        let granted = set(&Permission::ALL);
        assert_eq!(effective(&declared, &granted, Mode::Preview, false), set(&[AppsRead]), "status.read is not declared");
        assert_eq!(effective(&Permission::ALL, &BTreeSet::new(), Mode::Preview, false), set(&[AppsRead, StatusRead]), "no grant needed to try");
    }

    #[test]
    fn grants_round_trip_privately_and_a_broken_file_grants_nothing() {
        let dir = std::env::temp_dir().join(format!("gizlet-perms-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = Grants::path(&dir);
        assert_eq!(Grants::load(&path), Grants::default());
        let mut grants = Grants::default();
        grants.set("io.gizlet.arcade-hall", AppsRead, true, "0.2.0", &[AppsRead, StatusRead, AppsLaunch]);
        grants.set("io.gizlet.arcade-hall", StatusRead, true, "0.2.0", &[AppsRead, StatusRead, AppsLaunch]);
        grants.set("io.gizlet.arcade-hall", StatusRead, false, "0.2.0", &[AppsRead, StatusRead, AppsLaunch]);
        grants.set("io.gizlet.arcade-hall", AppsLaunch, true, "0.2.0", &[AppsRead, StatusRead, AppsLaunch]);
        grants.save(&path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"schema\": 1") && text.contains("\"reviewed_version\": \"0.2.0\""), "{text}");
        let loaded = Grants::load(&path);
        assert_eq!(loaded.granted("io.gizlet.arcade-hall"), set(&[AppsRead, AppsLaunch]));
        assert_eq!(loaded.get("io.gizlet.arcade-hall").unwrap().granted, vec!["apps.launch", "apps.read"]);
        std::fs::write(&path, "{ not json").unwrap();
        assert_eq!(Grants::load(&path), Grants::default());
        std::fs::write(&path, r#"{"schema":2,"apps":{"io.gizlet.x":{"granted":["apps.read"]}}}"#).unwrap();
        assert!(Grants::load(&path).granted("io.gizlet.x").is_empty(), "a newer schema is not guessed at");
        std::fs::write(&path, r#"{"schema":1,"apps":{"../x":{"granted":["apps.read"]},"io.gizlet.y":{"granted":["apps.read","future.thing"]}}}"#).unwrap();
        let odd = Grants::load(&path);
        assert!(odd.get("../x").is_none());
        assert_eq!(odd.granted("io.gizlet.y"), set(&[AppsRead]), "unknown permissions give nothing");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_update_keeps_what_it_still_declares_and_new_permissions_start_off() {
        let mut grants = Grants::default();
        let id = "io.gizlet.pocket-files";
        grants.set_all(id, &set(&[FsExternal, SavesManage]), "1.0.4", &[FsExternal, SavesManage]);
        assert!(grants.unreviewed(id, &[FsExternal, SavesManage], "1.0.4").is_empty());
        // 1.1.0 drops saves.manage and adds packages.manage.
        let declared = vec!["fs.external".to_string(), "packages.manage".to_string()];
        assert!(grants.reconcile(id, &declared));
        assert_eq!(grants.granted(id), set(&[FsExternal]), "what it no longer declares is taken back");
        assert_eq!(effective(&parse_all(&declared), &grants.granted(id), Mode::App, false), set(&[FsExternal]));
        assert_eq!(grants.unreviewed(id, &parse_all(&declared), "1.1.0"), vec![PackagesManage], "the new one waits for the person");
        grants.review(id, "1.1.0", &parse_all(&declared));
        assert!(grants.unreviewed(id, &parse_all(&declared), "1.1.0").is_empty());
        // 1.2.0 brings saves.manage back: it starts off again, and is asked about again.
        let declared = vec!["fs.external".to_string(), "saves.manage".to_string()];
        assert!(grants.reconcile(id, &declared), "packages.manage is no longer one it decided on");
        assert_eq!(grants.unreviewed(id, &parse_all(&declared), "1.2.0"), vec![SavesManage]);
        assert_eq!(effective(&parse_all(&declared), &grants.granted(id), Mode::App, false), set(&[FsExternal]));
        assert_eq!(grants.count(id, &parse_all(&declared)), 1);
        assert!(grants.forget(id) && !grants.forget(id));
    }

    #[test]
    fn an_update_asks_only_about_what_it_adds_not_what_was_left_off() {
        let mut grants = Grants::default();
        let id = "io.gizlet.pocket-files";
        let declared = [FsExternal, SavesManage];
        // At 1.0.4 the person grants fs.external and leaves saves.manage off.
        grants.set(id, FsExternal, true, "1.0.4", &declared);
        assert!(grants.unreviewed(id, &declared, "1.0.4").is_empty());
        // 1.0.5 declares the same: nothing is new, saves.manage stays decided.
        assert!(!grants.reconcile(id, &["fs.external".into(), "saves.manage".into()]));
        assert!(grants.unreviewed(id, &declared, "1.0.5").is_empty(), "left off is not missed");
        // 1.1.0 adds packages.manage: only that waits for the person.
        assert_eq!(grants.unreviewed(id, &[FsExternal, SavesManage, PackagesManage], "1.1.0"), vec![PackagesManage]);
        // A file from before the field: every permission not granted counts as new, as it did.
        let mut old = Grants::default();
        old.apps.insert(id.into(), Grant { granted: vec!["fs.external".into()], reviewed_version: Some("1.0.4".into()), reviewed: Vec::new() });
        assert_eq!(old.unreviewed(id, &declared, "1.0.5"), vec![SavesManage]);
        let text = serde_json::to_string(&grants).unwrap();
        assert!(text.contains(r#""reviewed":["fs.external","saves.manage"]"#), "{text}");
    }

    #[test]
    fn uninstalling_forgets_the_app_in_every_profile_and_unsets_it_as_launcher() {
        let root = std::env::temp_dir().join(format!("gizlet-perms-forget-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let profiles = gizlet_base::profiles::Profiles::new(root.clone());
        let a = profiles.create("A").unwrap();
        let b = profiles.create("B").unwrap();
        for (profile, launcher) in [(&a, "io.gizlet.hall"), (&b, "io.gizlet.other")] {
            let dir = root.join("profiles").join(&profile.id);
            let mut grants = Grants::default();
            grants.set("io.gizlet.hall", AppsRead, true, "1", &[AppsRead]);
            grants.set("io.gizlet.other", AppsRead, true, "1", &[AppsRead]);
            grants.save(&Grants::path(&dir)).unwrap();
            let settings = gizlet_base::settings::Settings { launcher: Some(launcher.into()), ..Default::default() };
            settings.save(&gizlet_base::settings::settings_path(&dir)).unwrap();
        }
        forget_everywhere(&root, "io.gizlet.hall");
        for (profile, launcher) in [(&a, None), (&b, Some("io.gizlet.other"))] {
            let dir = root.join("profiles").join(&profile.id);
            let grants = Grants::load(&Grants::path(&dir));
            assert!(grants.get("io.gizlet.hall").is_none());
            assert!(grants.get("io.gizlet.other").is_some());
            let settings = gizlet_base::settings::Settings::load(&gizlet_base::settings::settings_path(&dir));
            assert_eq!(settings.launcher.as_deref(), launcher);
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn every_change_is_made_under_the_lock_and_saved_only_when_it_changed_something() {
        let dir = std::env::temp_dir().join(format!("gizlet-grants-update-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = Grants::path(&dir);
        assert!(!Grants::update(&path, |_| false).unwrap());
        assert!(!path.exists(), "nothing changed, nothing written");
        let granted = Grants::update(&path, |grants| {
            grants.set("io.gizlet.hall", AppsRead, true, "1.0.0", &[AppsRead]);
            true
        });
        assert!(granted.unwrap());
        assert!(Grants::load(&path).granted("io.gizlet.hall").contains(&AppsRead));
        // An uninstall in another process waits while the Launcher holds the lock, then works on what
        // the Launcher wrote, so neither writes back what the other just changed.
        let held = lock(&path).unwrap();
        let uninstall = {
            let path = path.clone();
            std::thread::spawn(move || Grants::update(&path, |grants| grants.forget("io.gizlet.hall")).unwrap())
        };
        std::thread::sleep(std::time::Duration::from_millis(150));
        assert!(!uninstall.is_finished(), "it waits for the lock");
        let mut grants = Grants::load(&path);
        grants.set("io.gizlet.player", StatusRead, true, "2.0.0", &[StatusRead]);
        grants.save(&path).unwrap();
        drop(held);
        assert!(uninstall.join().unwrap());
        let after = Grants::load(&path);
        assert!(after.get("io.gizlet.hall").is_none());
        assert!(after.granted("io.gizlet.player").contains(&StatusRead), "the Launcher's change stays");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
