//! `gizlet host mock`: the host proxy's protocol on a computer, with made-up apps and status, so a
//! launcher can be built and tried there:
//!
//! ```sh
//! gizlet host mock --socket /tmp/gizlet-host.sock --apps ./fixtures/apps.json
//! GIZLET_HOST_SOCK=/tmp/gizlet-host.sock ./my-launcher
//! ```
//!
//! What the launcher asks for is printed instead of done: a handoff, the volume, sleep. Files and
//! saves are real, in folders it is given (`--volume`, `--home`, `--saves`), and confirmations are
//! answered yes unless `--decline` (B on every one) or `--lock-out` (an app that answered one
//! wrongly and may not ask again).

use super::{code, Backend, Ctx, Error, ResolvedStoreInstall, StoreInstallResolution, Volume};
use crate::handoff::{ReturnContext, Target};
use crate::system_ui::proto::Command;
use gizlet_packages::local_assets::{self, MountedVolumes, VolumeInfo};
use gizlet_packages::permissions::{Mode, Permission};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// The apps a mock has without `--apps`.
fn sample_apps() -> Vec<Value> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let app = |id: &str, name: &str, zh: &str, category: &str, color: &str, played: u64| {
        json!({
            "id": id, "kind": "app", "name": name, "localized_name": zh, "category": category, "platform": "native",
            "runner": null, "entry_extension": null,
            "tags": [], "color": color, "icon_path": null, "version": "1.0.0", "installed_at": now - 86_400,
            "last_played_at": now - played, "has_update": false, "background": [], "running": null,
        })
    };
    let mut rom = app("dev.mock.star-patrol", "Star Patrol", "星际巡逻", "game", "#446baa", 10_800);
    rom["platform"] = "gb".into();
    rom["runner"] = "github.com/gizlet/runtime-rag".into();
    rom["entry_extension"] = "gbc".into();
    rom["playability"] = "ready".into();
    vec![
        app("io.gizlet.overeaten", "Overeaten", "吃吃吃", "game", "#c8553d", 3_600),
        app("io.gizlet.bouncing-courier", "Bouncing Courier", "弹跳信使", "game", "#2b4c7e", 7_200),
        rom,
        json!({
            "id": "io.gizlet.live", "kind": "app", "name": "Live", "localized_name": "Live 电台", "category": "media", "platform": "native",
            "runner": null, "entry_extension": null,
            "tags": [], "color": "#3d6b52", "icon_path": null, "version": "0.9.0", "installed_at": now - 172_800,
            "last_played_at": now - 600, "has_update": true, "background": ["audio"], "running": null,
        }),
        json!({
            "id": "io.gizlet.tailscale", "kind": "service", "name": "Tailscale", "localized_name": "Tailscale", "category": "network",
            "runner": null, "entry_extension": null,
            "platform": "native", "tags": [], "color": null, "icon_path": null, "version": "1.80.0", "installed_at": now - 400_000,
            "last_played_at": null, "has_update": false, "background": [], "running": true,
        }),
    ]
}

pub struct Mock {
    apps: Vec<Value>,
    kids_allowed: Option<BTreeSet<String>>,
    volumes: Vec<Volume>,
    home: PathBuf,
    saves: PathBuf,
    /// How every confirmation is answered.
    answer: crate::confirm::HostAnswer,
    /// Apps that run now.
    running: BTreeSet<String>,
    /// Where handoffs are written as well, so the proxy's watch sees them as on the device.
    paths: Option<crate::handoff::Paths>,
    /// Where packages are staged, when not the temporary folder's place for this process.
    staging: Option<PathBuf>,
    /// Calling app's read-only package root directory (for `assets.scan`).
    app_dir: Option<PathBuf>,
    /// Prefix used for L1 `asset-file-index/*.json.gz` storage in mock mode.
    asset_prefix: Option<PathBuf>,
    /// Explicit Store offer resolutions keyed by repo (empty -> synthesize mock offers).
    store_offers: Option<BTreeMap<String, StoreInstallResolution>>,
    started: Instant,
    state: Mutex<MockState>,
}

#[derive(Default)]
struct MockState {
    volume: u8,
    muted: bool,
    brightness: u8,
    playing: bool,
    reported_playing: Option<bool>,
    handoffs: Vec<(Target, Option<Target>)>,
    /// Each package installed, with the asset packs beside it.
    installed: Vec<(String, Vec<String>)>,
    /// Confirmations asked of the mock, in order.
    confirmations: Vec<crate::confirm::InstallRequest>,
    /// Confirmed Store installs enqueued via `store.install`, in order.
    queued_store_installs: Vec<ResolvedStoreInstall>,
}

impl Mock {
    pub fn new(apps: Vec<Value>, volumes: Vec<Volume>, home: PathBuf, saves: PathBuf) -> Mock {
        Mock {
            apps,
            kids_allowed: None,
            volumes,
            home,
            saves,
            answer: crate::confirm::HostAnswer::Accepted,
            running: BTreeSet::new(),
            paths: None,
            staging: None,
            app_dir: None,
            asset_prefix: None,
            store_offers: None,
            started: Instant::now(),
            state: Mutex::new(MockState { volume: 60, brightness: 70, playing: true, ..MockState::default() }),
        }
    }

    /// Sets the calling app's package directory (used by `assets.scan`).
    pub fn with_app_dir(mut self, dir: PathBuf) -> Mock {
        self.app_dir = Some(dir);
        self
    }

    /// Sets the prefix where L1 `asset-file-index/*.json.gz` files are cached.
    pub fn with_asset_prefix(mut self, prefix: PathBuf) -> Mock {
        self.asset_prefix = Some(prefix);
        self
    }

    /// Configures explicit Store offer resolutions for `store.install` tests.
    pub fn with_store_offers(mut self, offers: BTreeMap<String, StoreInstallResolution>) -> Mock {
        self.store_offers = Some(offers);
        self
    }

    /// Confirmations presented to the mock backend, in order.
    pub fn confirmations(&self) -> Vec<crate::confirm::InstallRequest> {
        self.state.lock().unwrap().confirmations.clone()
    }

    /// Store install requests enqueued via `store.install`, in order.
    pub fn queued_store_installs(&self) -> Vec<ResolvedStoreInstall> {
        self.state.lock().unwrap().queued_store_installs.clone()
    }

    fn mock_asset_prefix(&self) -> PathBuf {
        self.asset_prefix
            .clone()
            .unwrap_or_else(|| self.staging().join("assets-prefix"))
    }

    fn mock_asset_volumes(&self) -> (MountedVolumes, Vec<VolumeInfo>) {
        let vols: Vec<VolumeInfo> = self
            .volumes
            .iter()
            .filter(|v| v.id != "home" && v.mount.is_dir() && !local_assets::is_forbidden_path(&v.mount, true))
            .map(|v| {
                let mount_root = std::fs::canonicalize(&v.mount).unwrap_or_else(|_| v.mount.clone());
                VolumeInfo {
                    key: format!("uuid:mock-{}", v.id),
                    label: v.id.to_ascii_uppercase(),
                    mount_root,
                }
            })
            .collect();
        (MountedVolumes::from_volumes(vols.clone()), vols)
    }

    /// The packages installed so far, each with the asset packs (`.gzla`) that were beside it.
    pub fn installed(&self) -> Vec<(String, Vec<String>)> {
        self.state.lock().unwrap().installed.clone()
    }

    /// Packages are staged in `dir`.
    pub fn staging_in(mut self, dir: PathBuf) -> Mock {
        self.staging = Some(dir);
        self
    }

    /// Confirmations are answered no.
    pub fn declining(mut self) -> Mock {
        self.answer = crate::confirm::HostAnswer::Declined;
        self
    }

    /// The app answered a confirmation wrongly: it may not ask for another.
    pub fn locked_out(mut self) -> Mock {
        self.answer = crate::confirm::HostAnswer::LockedOut;
        self
    }

    /// Simulates a device without `/dev/gizlet-osd`: `store.install` defers to `--open confirm`.
    pub fn deferring(mut self) -> Mock {
        self.answer = crate::confirm::HostAnswer::Deferred;
        self
    }

    /// These apps run, as in the background.
    pub fn running(mut self, ids: &[&str]) -> Mock {
        self.running = ids.iter().map(|id| id.to_string()).collect();
        self
    }

    /// In kids mode only these apps may open.
    pub fn kids_allowing(mut self, ids: &[&str]) -> Mock {
        self.kids_allowed = Some(ids.iter().map(|id| id.to_string()).collect());
        self
    }

    /// Handoffs are written to `paths` too, as the device's session reads them.
    pub fn handing_off_in(mut self, paths: crate::handoff::Paths) -> Mock {
        self.paths = Some(paths);
        self
    }

    /// What it was asked to hand the screen to, oldest first.
    pub fn handoffs(&self) -> Vec<(Target, Option<Target>)> {
        self.state.lock().unwrap().handoffs.clone()
    }

    fn session(&self, playing: bool) -> Value {
        json!({
            "id": "io.gizlet.live", "source": "app", "title": "Lo-Fi FM", "subtitle": "Chill Beats", "album": "",
            "art_path": null, "playing": playing, "background": true, "duration": 0.0, "position": null,
            "music_volume": 80, "commands": ["play", "pause", "next", "previous", "stop"],
        })
    }
}

impl Backend for Mock {
    fn apps(&self, ctx: &Ctx) -> Vec<Value> {
        self.apps.iter().cloned().map(|mut app| {
            app["is_self"] = (app["id"] == ctx.app_id.as_str()).into();
            app
        }).collect()
    }

    fn allowed(&self, ctx: &Ctx, id: &str) -> bool {
        !ctx.kids || self.kids_allowed.as_ref().is_none_or(|ids| ids.contains(id))
    }

    fn profile(&self, ctx: &Ctx) -> Value {
        json!({ "id": ctx.profile_id, "name": "Default", "language": ctx.lang, "theme": "dark", "swap_ab": false,
                "clock_24h": true, "battery_percent": true, "ui_sounds": true })
    }

    fn return_context(&self) -> Option<ReturnContext> {
        None
    }

    fn return_to(&self) -> Option<Target> {
        None
    }

    fn handoff(&self, next: Target, return_to: Option<Target>) -> Result<(), Error> {
        eprintln!("mock: hand the screen to {} (then {})", serde_json::to_string(&next).unwrap_or_default(), serde_json::to_string(&return_to).unwrap_or_default());
        if let Some(paths) = &self.paths {
            paths.request(next.clone(), return_to.clone()).map_err(|e| Error::io(e.to_string()))?;
        }
        self.state.lock().unwrap().handoffs.push((next, return_to));
        Ok(())
    }

    fn backgrounded(&self) -> Option<String> {
        Some("io.gizlet.live".into())
    }

    fn status(&self) -> Value {
        let state = self.state.lock().unwrap();
        // The battery runs down a percent a minute, so status.changed shows up.
        let percent = 84u64.saturating_sub(self.started.elapsed().as_secs() / 60).max(5);
        json!({
            "battery": { "percent": percent, "charging": false },
            "network": { "online": true, "kind": "wifi", "signal": 84, "usb_sharing": false },
            "bluetooth": { "connected": 1 },
            "audio": { "volume": state.volume, "muted": state.muted, "output": "speaker" },
            "brightness": state.brightness,
        })
    }

    fn now_playing(&self) -> Option<Value> {
        Some(self.session(self.state.lock().unwrap().playing))
    }

    fn now_playing_changed(&self) -> Option<Option<Value>> {
        let mut state = self.state.lock().unwrap();
        if state.reported_playing == Some(state.playing) {
            return None;
        }
        state.reported_playing = Some(state.playing);
        Some(Some(self.session(state.playing)))
    }

    fn downloads(&self) -> Vec<Value> {
        Vec::new()
    }

    fn set_volume(&self, percent: u8) -> Result<u8, Error> {
        eprintln!("mock: volume {percent}%");
        self.state.lock().unwrap().volume = percent;
        Ok(percent)
    }

    fn set_muted(&self, muted: bool) -> Result<bool, Error> {
        eprintln!("mock: muted {muted}");
        self.state.lock().unwrap().muted = muted;
        Ok(muted)
    }

    fn set_brightness(&self, percent: u8) -> Result<u8, Error> {
        eprintln!("mock: brightness {percent}%");
        self.state.lock().unwrap().brightness = percent;
        Ok(percent)
    }

    fn media_command(&self, id: &str, command: Command) -> Result<(), Error> {
        if id != "io.gizlet.live" {
            return Err(Error::not_found(format!("{id} has no media session")));
        }
        eprintln!("mock: {id} {}", command.line());
        let mut state = self.state.lock().unwrap();
        match command {
            Command::Play => state.playing = true,
            Command::Pause | Command::Stop => state.playing = false,
            _ => {}
        }
        Ok(())
    }

    fn media_volume(&self, id: &str, percent: u8) -> Result<u8, Error> {
        eprintln!("mock: {id} music volume {percent}%");
        Ok(percent)
    }

    fn cancel_download(&self, id: &str) -> Result<(), Error> {
        Err(Error::not_found(format!("no download of {id} to cancel")))
    }

    fn sleep(&self) -> Result<(), Error> {
        eprintln!("mock: sleep");
        Ok(())
    }

    fn volumes(&self) -> Vec<Volume> {
        self.volumes.clone()
    }

    fn home(&self) -> PathBuf {
        self.home.clone()
    }

    fn saves(&self, _ctx: &Ctx, id: &str) -> Result<(PathBuf, u32), Error> {
        Ok((self.saves.join(id), unsafe { libc::getuid() }))
    }

    fn confirm(&self, _ctx: &Ctx, request: crate::confirm::InstallRequest) -> crate::confirm::HostAnswer {
        let answer = match self.answer {
            crate::confirm::HostAnswer::Deferred => crate::confirm::HostAnswer::Unavailable,
            other => other,
        };
        eprintln!("mock: confirm {:?} of {} by {}: {answer:?}", request.action, request.target_name, request.requester_name);
        self.state.lock().unwrap().confirmations.push(request);
        answer
    }

    fn confirm_store_install(
        &self,
        _ctx: &Ctx,
        request: crate::confirm::InstallRequest,
        _items: &[crate::confirm::InstallItem],
    ) -> crate::confirm::HostAnswer {
        let answer = self.answer;
        eprintln!("mock: confirm_store_install {:?} of {} by {}: {answer:?}", request.action, request.target_name, request.requester_name);
        self.state.lock().unwrap().confirmations.push(request);
        answer
    }

    fn handoff_confirm(&self, ctx: &Ctx) -> Result<(), Error> {
        let next = Target::System { target: crate::handoff::SystemTarget::Confirm.as_string() };
        let return_to = match ctx.mode {
            Mode::Launcher => Target::Launcher {
                id: ctx.app_id.clone(),
                mode: crate::handoff::LauncherMode::Launcher,
            },
            Mode::Preview => Target::Launcher {
                id: ctx.app_id.clone(),
                mode: crate::handoff::LauncherMode::Preview,
            },
            Mode::App => Target::App { id: ctx.app_id.clone(), args: Vec::new() },
        };
        eprintln!(
            "mock: hand the screen to {} (then {})",
            serde_json::to_string(&next).unwrap_or_default(),
            serde_json::to_string(&return_to).unwrap_or_default()
        );
        if let Some(paths) = &self.paths {
            paths.push_handoff(next.clone(), return_to.clone()).map_err(|e| Error::io(e.to_string()))?;
        }
        self.state.lock().unwrap().handoffs.push((next, Some(return_to)));
        Ok(())
    }

    fn storage(&self) -> Value {
        json!({ "data_total": 30_000_000_000u64, "data_free": 18_000_000_000u64,
                "apps": self.apps.iter().filter(|a| a["kind"] == "app").map(|a| json!({ "id": a["id"], "bytes": 52_428_800 })).collect::<Vec<_>>(),
                "runtimes": [] })
    }

    fn staging(&self) -> PathBuf {
        self.staging.clone().unwrap_or_else(|| std::env::temp_dir().join(format!("gizlet-host-mock-{}", std::process::id())))
    }

    fn install_local(&self, file: &Path) -> Result<(String, String), Error> {
        let manifest = gizlet_packages::apps::package_manifest(file).map_err(Error::invalid)?;
        // What `gizlet install` would take along: the asset packs beside the package.
        let mut packs: Vec<String> = file.parent().and_then(|dir| std::fs::read_dir(dir).ok()).into_iter().flatten().flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".gzla"))
            .collect();
        packs.sort();
        eprintln!("mock: install {} {} with {packs:?}", manifest.id, manifest.version);
        self.state.lock().unwrap().installed.push((manifest.id.clone(), packs));
        Ok((manifest.id, manifest.version))
    }

    fn uninstall(&self, id: &str) -> Result<Vec<String>, Error> {
        eprintln!("mock: uninstall {id}");
        Ok(Vec::new())
    }

    fn in_use(&self, id: &str) -> bool {
        self.running.contains(id)
    }

    fn package_size(&self, _id: &str) -> u64 {
        52_428_800
    }

    fn app_dir(&self, _ctx: &Ctx) -> Result<PathBuf, Error> {
        self.app_dir
            .clone()
            .ok_or_else(|| Error::not_found("mock has no --app-dir configured"))
    }

    fn assets_volumes(&self) -> Result<Vec<local_assets::StatelessVolumeStatus>, Error> {
        let prefix = self.mock_asset_prefix();
        let (_, vols) = self.mock_asset_volumes();
        Ok(local_assets::volume_statuses(&prefix, &vols))
    }

    fn assets_refresh_index(
        &self,
        volume: Option<&str>,
        mode: local_assets::ScanMode,
    ) -> Result<local_assets::RefreshIndexSummary, Error> {
        let prefix = self.mock_asset_prefix();
        let (mounted, vols) = self.mock_asset_volumes();
        let cancel = std::sync::atomic::AtomicBool::new(false);
        local_assets::refresh_volume_file_index(
            &prefix,
            &vols,
            &mounted,
            volume,
            mode,
            &cancel,
            &mut |_| {},
        )
        .map_err(|e| match e {
            local_assets::ScanRunError::Cancelled => Error::new(code::USER_CANCELLED, "scan cancelled"),
            local_assets::ScanRunError::Message(msg) if msg.contains("is not mounted") => Error::not_found(msg),
            local_assets::ScanRunError::Message(msg) => Error::io(msg),
        })
    }

    fn assets_scan(
        &self,
        entries: &[local_assets::AssetRuleEntry],
        volume: Option<&str>,
        mode: local_assets::ScanMode,
    ) -> Result<local_assets::StatelessScanResult, Error> {
        let prefix = self.mock_asset_prefix();
        let (_, vols) = self.mock_asset_volumes();
        let cancel = std::sync::atomic::AtomicBool::new(false);
        local_assets::match_rules_against_file_index(&prefix, entries, &vols, volume, mode, &cancel).map_err(|e| {
            match e {
                local_assets::ScanRunError::Cancelled => Error::new(code::USER_CANCELLED, "scan cancelled"),
                local_assets::ScanRunError::Message(msg) if msg.contains("is not mounted") => Error::not_found(msg),
                local_assets::ScanRunError::Message(msg) => Error::io(msg),
            }
        })
    }

    fn resolve_store_install(
        &self,
        _ctx: &Ctx,
        repo: &str,
        channel: Option<gizlet_packages::store::Channel>,
    ) -> Result<StoreInstallResolution, Error> {
        if let Some(ref table) = self.store_offers {
            return Ok(table
                .get(repo)
                .cloned()
                .unwrap_or_else(|| StoreInstallResolution::Unavailable(format!("{repo} not found"))));
        }
        let slug = repo.rsplit('/').next().unwrap_or("app");
        if slug.starts_with("runtime-") {
            return Ok(StoreInstallResolution::DisallowedKind("runtime".into()));
        }
        let id = format!("io.gizlet.{slug}");
        if self.apps.iter().any(|a| a["id"] == id) {
            return Ok(StoreInstallResolution::AlreadyInstalled);
        }
        Ok(StoreInstallResolution::Ready(ResolvedStoreInstall {
            repo: repo.to_string(),
            id,
            name: slug.to_string(),
            kind: gizlet_packages::apps::Kind::App,
            version: "1.0.0".into(),
            channel: channel.unwrap_or_default(),
            size_bytes: 1_048_576,
            runtimes: Vec::new(),
        }))
    }

    fn enqueue_store_installs(&self, items: &[ResolvedStoreInstall]) -> Result<Vec<String>, Error> {
        let mut state = self.state.lock().unwrap();
        let mut queued = Vec::with_capacity(items.len());
        for item in items {
            eprintln!("mock: enqueue store.install {} ({})", item.repo, item.id);
            state.queued_store_installs.push(item.clone());
            queued.push(item.repo.clone());
        }
        Ok(queued)
    }
}

/// `gizlet host mock ...`: serves until interrupted.
pub fn command(args: &[String]) -> i32 {
    let mut socket = None;
    let mut apps_file = None;
    let mut kids = false;
    let mut answer = crate::confirm::HostAnswer::Accepted;
    let mut mode = Mode::Launcher;
    let mut grant: Option<String> = None;
    let mut id = "dev.mock.launcher".to_string();
    let (mut volume, mut home, mut saves, mut app_dir) = (None, None, None, None);
    let mut words = args.iter();
    while let Some(word) = words.next() {
        let mut value = |what: &str| words.next().cloned().ok_or_else(|| format!("{word} needs {what}"));
        let parsed = match word.as_str() {
            "--socket" => value("a path").map(|v| socket = Some(PathBuf::from(v))),
            "--apps" => value("a JSON file").map(|v| apps_file = Some(PathBuf::from(v))),
            "--kids" => {
                kids = true;
                Ok(())
            }
            "--decline" => {
                answer = crate::confirm::HostAnswer::Declined;
                Ok(())
            }
            "--lock-out" => {
                answer = crate::confirm::HostAnswer::LockedOut;
                Ok(())
            }
            "--defer" => {
                answer = crate::confirm::HostAnswer::Deferred;
                Ok(())
            }
            "--mode" => value("launcher, preview or app").and_then(|v| Mode::parse(&v).map(|m| mode = m).ok_or_else(|| format!("unknown mode {v}"))),
            "--grant" => value("all or a list").map(|v| grant = Some(v)),
            "--id" => value("an app ID").map(|v| id = v),
            "--volume" => value("a folder").map(|v| volume = Some(PathBuf::from(v))),
            "--home" => value("a folder").map(|v| home = Some(PathBuf::from(v))),
            "--saves" => value("a folder").map(|v| saves = Some(PathBuf::from(v))),
            "--app-dir" => value("a folder").map(|v| app_dir = Some(PathBuf::from(v))),
            "--json" => Ok(()),
            other => Err(format!("unknown option {other}\n{}", super::USAGE)),
        };
        if let Err(error) = parsed {
            eprintln!("gizlet host mock: {error}");
            return 2;
        }
    }
    let Some(socket) = socket else {
        eprintln!("gizlet host mock: --socket PATH is needed\n{}", super::USAGE);
        return 2;
    };
    let apps = match apps_file {
        Some(path) => match std::fs::read(&path).map_err(|e| e.to_string()).and_then(|b| serde_json::from_slice::<Vec<Value>>(&b).map_err(|e| e.to_string())) {
            Ok(apps) => apps,
            Err(error) => {
                eprintln!("gizlet host mock: {}: {error}", path.display());
                return 1;
            }
        },
        None => sample_apps(),
    };
    let scratch = std::env::temp_dir().join(format!("gizlet-host-mock-{}", std::process::id()));
    let home = home.unwrap_or_else(|| scratch.join("home"));
    let saves = saves.unwrap_or_else(|| scratch.join("saves"));
    for dir in [&home, &saves] {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut volumes = volume.map(|mount| vec![Volume::new("tf2", mount)]).unwrap_or_default();
    volumes.push(Volume::new("home", home.clone()));
    let granted: BTreeSet<Permission> = match grant.as_deref() {
        None | Some("all") => Permission::ALL.into_iter().collect(),
        Some(list) => list.split(',').filter_map(|p| Permission::parse(p.trim())).collect(),
    };
    let declared: Vec<Permission> = Permission::ALL.to_vec();
    let ctx = Ctx {
        app_id: id,
        mode,
        desktop_session: None,
        kids,
        profile_id: "0123456789abcdef".into(),
        profile_dir: scratch.join("profile"),
        lang: std::env::var("GIZLET_LANG").unwrap_or_else(|_| "zh-CN".into()),
        effective: gizlet_packages::permissions::effective(&declared, &granted, mode, kids),
        without_kids: gizlet_packages::permissions::effective(&declared, &granted, mode, false),
    };
    let dir = socket.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));
    let paths = crate::handoff::Paths::under(&scratch.join("run"));
    let _ = std::fs::create_dir_all(scratch.join("run"));
    let mut mock = Mock::new(apps, volumes, home, saves).handing_off_in(paths.clone());
    if let Some(dir) = app_dir {
        mock = mock.with_app_dir(dir);
    }
    mock.answer = answer;
    let uid = unsafe { libc::getuid() };
    let broker = match super::HostBroker::serve_at(&dir, &socket, ctx.clone(), std::sync::Arc::new(mock), uid, paths) {
        Ok(broker) => broker,
        Err(error) => {
            eprintln!("gizlet host mock: {}: {error}", socket.display());
            return 1;
        }
    };
    println!("gizlet host mock: serving {} as {} ({}), capabilities {:?}", socket.display(), ctx.app_id, ctx.mode.as_str(), ctx.capabilities());
    println!("run your launcher with GIZLET_HOST_SOCK={}", socket.display());
    loop {
        std::thread::park();
        let _ = &broker;
    }
}
