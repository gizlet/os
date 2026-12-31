//! The host proxy's [`Backend`] on the device: the installed packages, the system UI service's
//! Now Playing and controls, the Store's queue, sound, the backlight, gizlet-power, the removable
//! volumes and the overlay that confirms.

use super::{code, Backend, Ctx, Error, ResolvedStoreInstall, StoreInstallResolution, Volume};
use crate::handoff::{Paths, ReturnContext, Target};
use crate::system_ui::proto::{Command, ControlLine};
use gizlet_packages::apps::{Kind, Library};
use gizlet_packages::local_assets::{self, AppPlayability, AssetIndex, MountedVolumes};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

/// How long the Store's word on updates holds.
const UPDATES_FOR: Duration = Duration::from_secs(600);

/// Where the host proxy stages the packages it installs, on the data partition of `prefix`.
pub fn staging_dir(prefix: &Path) -> PathBuf {
    prefix.join("device/cache/host")
}
/// How long a call waits for the system UI service's first word on what plays: a new watch,
/// as each `gizlet host` command makes, connects and hears the answer a moment later.
const HEAR_WAIT: Duration = Duration::from_millis(500);
/// How long the system UI service may take to handle a command before the call says it did not.
const CONTROL_WAIT: Duration = if cfg!(test) { Duration::from_millis(300) } else { Duration::from_secs(2) };
/// The most of the system UI service's answer kept: a line or two.
const ANSWER_MAX: usize = 4096;

pub struct Device {
    prefix: PathBuf,
    #[cfg(target_os = "linux")]
    media: Option<super::removable::Session>,
    paths: Paths,
    /// The system UI service's socket, when not the usual one ([`crate::system_ui::control_socket`]).
    system_ui: Option<PathBuf>,
    /// The system UI service's Now Playing, watched while the app runs.
    watch: Mutex<Option<crate::system_ui::client::Watch>>,
    /// The IDs the Store last said have an update, and when; read in the background.
    updates: Updates,
    checking: Arc<std::sync::atomic::AtomicBool>,
    /// Optional mounted-volume override for tests (otherwise detects host volumes live).
    asset_volumes: Option<MountedVolumes>,
    /// CLI arguments the running app was started with, preserved across `--open confirm` handoffs.
    caller_args: Vec<String>,
    /// Local fallback serial install queue when not running on Gizlet OS Linux (`store_jobs::Remote`).
    #[cfg(not(all(feature = "gizlet-os", target_os = "linux")))]
    local_queue: gizlet_packages::store_jobs::Queue,
}

/// The IDs with an update, and when the Store said so; none until it has.
type Updates = Arc<Mutex<Option<(Instant, BTreeSet<String>)>>>;

impl Device {
    pub fn new(prefix: PathBuf, paths: Paths) -> Device {
        #[cfg(not(all(feature = "gizlet-os", target_os = "linux")))]
        let local_queue = gizlet_packages::store_jobs::Queue::new(prefix.clone(), None);
        Device {
            prefix,
            #[cfg(target_os = "linux")]
            media: None,
            paths,
            system_ui: None,
            watch: Mutex::new(None),
            updates: Arc::new(Mutex::new(None)),
            checking: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            asset_volumes: None,
            caller_args: Vec::new(),
            #[cfg(not(all(feature = "gizlet-os", target_os = "linux")))]
            local_queue,
        }
    }

    pub fn with_caller_args(mut self, args: Vec<String>) -> Self {
        self.caller_args = args;
        self
    }

    #[cfg(test)]
    pub fn with_asset_volumes(mut self, volumes: MountedVolumes) -> Self {
        self.asset_volumes = Some(volumes);
        self
    }

    fn asset_mounted(&self) -> (MountedVolumes, Vec<local_assets::VolumeInfo>) {
        if let Some(ref mounted) = self.asset_volumes {
            let vols = mounted
                .volumes
                .iter()
                .filter(|v| !local_assets::is_forbidden_path(&v.mount_root, true))
                .cloned()
                .collect();
            (mounted.clone(), vols)
        } else {
            let mounted = MountedVolumes::detect();
            let vols = mounted.scannable_volumes(&self.prefix);
            (mounted, vols)
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn prepare_media(&mut self, ctx: &Ctx, cmd: &mut std::process::Command) -> Result<(), String> {
        if let Some(access) = super::removable::access(ctx) {
            self.media = Some(super::removable::Session::start(access, cmd)
                .map_err(|e| format!("cannot prepare desktop storage: {e}"))?);
        }
        Ok(())
    }

    fn library(&self) -> Library {
        Library::new(self.prefix.clone())
    }

    /// The IDs with an update, if the Store said lately; asks it again in the background otherwise.
    fn with_updates(&self) -> Option<BTreeSet<String>> {
        let known = self.updates.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let fresh = known.as_ref().is_some_and(|(at, _)| at.elapsed() < UPDATES_FOR);
        if !fresh && !self.checking.swap(true, std::sync::atomic::Ordering::SeqCst) {
            let (prefix, updates, checking) = (self.prefix.clone(), self.updates.clone(), self.checking.clone());
            let _ = std::thread::Builder::new().name("host-updates".into()).spawn(move || {
                let library = Library::new(prefix);
                if let Ok(list) = gizlet_packages::store::Store::new(&library).updates(&library) {
                    let ids = list.into_iter().filter(|u| u.has_update()).map(|u| u.id).collect();
                    *updates.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), ids));
                }
                checking.store(false, std::sync::atomic::Ordering::SeqCst);
            });
        }
        known.map(|(_, ids)| ids)
    }

    fn now_playing_session(now: &crate::system_ui::client::NowPlaying) -> Option<Value> {
        let session = now.current()?;
        Some(json!({
            "id": session.id,
            "source": session.source,
            "title": session.title,
            "subtitle": session.artist,
            "album": session.album,
            "art_path": Some(&session.art).filter(|art| !art.is_empty()),
            "playing": session.playing(),
            "background": session.background,
            "duration": session.duration,
            "position": session.position,
            "music_volume": session.volume,
            "commands": session.commands,
        }))
    }

    fn with_watch<T>(&self, f: impl FnOnce(&mut crate::system_ui::client::Watch) -> T) -> T {
        let mut watch = self.watch.lock().unwrap_or_else(|e| e.into_inner());
        f(watch.get_or_insert_with(crate::system_ui::client::Watch::new))
    }

    /// This backend, with the system UI service listening at `socket`.
    #[cfg(test)]
    pub(super) fn at_system_ui(self, socket: PathBuf) -> Device {
        let watch = crate::system_ui::client::Watch::at(socket.clone());
        Device { system_ui: Some(socket), watch: Mutex::new(Some(watch)), ..self }
    }

    /// The system UI service's control socket, connected; an error when the service is not there.
    fn connect_system_ui(&self) -> std::io::Result<std::os::unix::net::UnixStream> {
        std::os::unix::net::UnixStream::connect(self.system_ui.clone().unwrap_or_else(crate::system_ui::control_socket))
    }

    /// Has the system UI service handle `line`. It is sent, then the end of what this sends, and the
    /// call waits for the service to hang up, which it does once it has handled every line before
    /// that end: done means done, not sent and perhaps lost.
    fn control(&self, line: &ControlLine) -> Result<(), Error> {
        let stream = self.connect_system_ui().map_err(|e| Error::io(format!("the system UI service is not running: {e}")))?;
        Self::ask(stream, line).map(drop)
    }

    /// As [`Device::control`], on `stream`: what the service answered before it hung up, line by line.
    fn ask(mut stream: std::os::unix::net::UnixStream, line: &ControlLine) -> Result<Vec<String>, Error> {
        use std::io::{ErrorKind, Read};
        let failed = |e: std::io::Error| Error::io(format!("the system UI service: {e}"));
        stream.set_write_timeout(Some(CONTROL_WAIT)).map_err(failed)?;
        stream.set_read_timeout(Some(CONTROL_WAIT)).map_err(failed)?;
        stream.write_all(format!("{}\n", line.to_line()).as_bytes()).map_err(failed)?;
        stream.shutdown(std::net::Shutdown::Write).map_err(failed)?;
        let late = || Error::io("the system UI service did not handle it in time");
        let deadline = Instant::now() + CONTROL_WAIT;
        let mut answer = Vec::new();
        let mut buf = [0u8; 1024];
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(late());
            }
            // Each read waits at most what is left. Once the service has hung up, macOS refuses to
            // change that (EINVAL), and the read returns at once anyway; else the wait set before
            // the line went out still bounds it.
            let _ = stream.set_read_timeout(Some(left));
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => answer.extend_from_slice(&buf[..n.min(ANSWER_MAX.saturating_sub(answer.len()))]),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => return Err(late()),
                Err(e) => return Err(failed(e)),
            }
        }
        Ok(String::from_utf8_lossy(&answer).lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect())
    }

    /// Mutes or unmutes without the system UI service: the mixer, and the level to come back to,
    /// kept where the service reads it as it starts, for its Mute key to go on from.
    fn set_muted_here(&self, muted: bool) -> Result<bool, Error> {
        // The level to come back to: the one kept for this output, else what it plays at now.
        let level = saved_volume(&self.prefix)
            .map(|v| v.level)
            .or_else(|| read_volume().map(|v| (v * 100.0).round() as u8).filter(|level| *level > 0))
            .unwrap_or(50);
        write_volume(if muted { 0.0 } else { f32::from(level) / 100.0 })?;
        persist_volume(&self.prefix, gizlet_device::device_levels::SavedVolume::new(level, muted));
        Ok(muted)
    }
}

/// Where the volume keys' volume goes now, as the Launcher keeps each one's level: a USB output's
/// by its ID, the speaker's and headphones' together, and a Bluetooth device's on the device.
#[cfg_attr(not(all(target_os = "linux", feature = "gizlet-os")), allow(dead_code))]
enum VolumeRoute {
    Onboard,
    Usb(String),
    /// The Bluetooth device's MAC address, as `volume_keys::detect_target` names it too.
    Bluetooth(String),
}

fn volume_route() -> VolumeRoute {
    #[cfg(all(target_os = "linux", feature = "gizlet-os"))]
    {
        if let Ok(graph) = gizlet_device::pipewire::query_graph() {
            if let Some(sink) = graph.default_sink() {
                match &sink.kind {
                    gizlet_device::pipewire::SinkKind::Bluetooth { mac, .. } => {
                        return VolumeRoute::Bluetooth(mac.clone());
                    }
                    gizlet_device::pipewire::SinkKind::Usb { vid_pid, .. } => {
                        if let Some(id) = vid_pid
                            .clone()
                            .or_else(|| gizlet_device::usb_audio::active_playback_card().map(|c| c.usbid))
                        {
                            return VolumeRoute::Usb(id);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    VolumeRoute::Onboard
}

fn onboard_headphones_inserted() -> bool {
    #[cfg(target_os = "linux")]
    {
        gizlet_device::audio_volume::JackSwitch::default().headphones_inserted()
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// What the Launcher keeps for the output the volume goes to now; for a Bluetooth device, which
/// keeps its own level, what its mute set aside ([`gizlet_device::device_levels::BLUETOOTH_MUTED`]).
fn saved_volume(prefix: &Path) -> Option<gizlet_device::device_levels::SavedVolume> {
    let store = gizlet_device::device_levels::AudioVolumeStore::load(prefix);
    match volume_route() {
        VolumeRoute::Onboard => store.onboard_for(onboard_headphones_inserted()),
        VolumeRoute::Usb(usbid) => store.usb(&usbid),
        VolumeRoute::Bluetooth(device) => gizlet_device::device_levels::bluetooth_muted(Path::new(gizlet_device::device_levels::BLUETOOTH_MUTED), &device),
    }
}

/// Keeps `saved` for the output the volume goes to now, as the volume keys do.
fn persist_volume(prefix: &Path, saved: gizlet_device::device_levels::SavedVolume) {
    let writer = Arc::new(gizlet_base::BgWriter::start());
    let persister = gizlet_device::device_levels::LevelPersister::new(prefix.to_path_buf(), writer);
    match volume_route() {
        VolumeRoute::Onboard => {
            persister.save_onboard_volume_for(onboard_headphones_inserted(), saved);
            gizlet_device::device_levels::mark_restored(
                &gizlet_device::device_levels::volume_stamp_path(prefix),
            );
        }
        VolumeRoute::Usb(usbid) => persister.save_usb_volume(&usbid, saved),
        VolumeRoute::Bluetooth(device) => {
            gizlet_device::device_levels::keep_bluetooth_muted(Path::new(gizlet_device::device_levels::BLUETOOTH_MUTED), &device, saved)
        }
    }
    persister.flush();
}

/// The volume of the output it goes to now, 0.0–1.0; none without a mixer (or off Linux).
fn read_volume() -> Option<f32> {
    #[cfg(target_os = "linux")]
    {
        let mut volume = gizlet_device::audio_volume::AudioVolume::detect().ok()?;
        gizlet_device::audio_volume::VolumeLevel::get(&mut volume)
    }
    #[cfg(not(target_os = "linux"))]
    None
}

/// Sets the volume of the output it goes to now, 0.0–1.0.
fn write_volume(value: f32) -> Result<(), Error> {
    #[cfg(target_os = "linux")]
    {
        let mut volume = gizlet_device::audio_volume::AudioVolume::detect().map_err(|e| Error::io(format!("no volume control: {e:?}")))?;
        gizlet_device::audio_volume::VolumeLevel::set(&mut volume, value).map_err(Error::io)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = value;
        Err(Error::io("no volume control here"))
    }
}

/// What sound plays through now.
fn output() -> &'static str {
    if gizlet_device::cast_status::active_audio_device(&gizlet_base::paths::prefix()).is_some() {
        return "cast";
    }
    if let Ok(graph) = gizlet_device::pipewire::query_graph() {
        if let Some(sink) = graph.default_sink() {
            match sink.kind {
                gizlet_device::pipewire::SinkKind::CastNull => return "cast",
                gizlet_device::pipewire::SinkKind::Bluetooth { .. } => return "bluetooth",
                gizlet_device::pipewire::SinkKind::Usb { .. } => return "usb",
                gizlet_device::pipewire::SinkKind::Onboard | gizlet_device::pipewire::SinkKind::Other => {}
            }
        }
    }
    // The jack's switch, as the Launcher reads it.
    let jack = std::fs::read_dir("/sys/class/extcon").into_iter().flatten().flatten().any(|e| {
        std::fs::read_to_string(e.path().join("state")).is_ok_and(|s| s.contains("HEADPHONE=1"))
    });
    if jack { "headphones" } else { "speaker" }
}

/// The device's connection as `status.get` gives it: the link most of its traffic takes (Wi-Fi
/// first, then any other but the cable to a computer), its kind, and whether the computer gives
/// it internet through that cable, by Gizlet Desktop's relay (`relay_sharing`) or by an address
/// the computer handed it. Internet only through the cable is online, of kind `usb`.
pub(super) fn network_status(links: &[gizlet_base::network::Link], relay_sharing: bool) -> (Option<&gizlet_base::network::Link>, Option<&'static str>, bool) {
    use gizlet_base::network::{is_usb_gadget, Kind};
    let main = links.iter().find(|l| l.kind == Kind::Wifi).or_else(|| links.iter().find(|l| !is_usb_gadget(l)));
    let usb_sharing = relay_sharing || gizlet_base::network::usb_routable(links);
    let kind = match main.map(|l| l.kind) {
        Some(Kind::Wifi) => Some("wifi"),
        Some(Kind::Ethernet) => Some("ethernet"),
        Some(Kind::Cellular) => Some("cellular"),
        Some(Kind::Other) => Some("other"),
        None => usb_sharing.then_some("usb"),
    };
    (main, kind, usb_sharing)
}

/// The Wi-Fi link's signal, 0–100: the connected network's strength as iwd reports it, as the
/// Launcher's status bar shows it, else the link quality in `/proc/net/wireless` (kernels with the
/// wireless extensions; Gizlet OS's has none).
fn wifi_signal(name: &str) -> Option<u8> {
    if let Some(dbm) = iwd_signal_dbm() {
        return Some(((dbm + 100) * 2).clamp(0, 100) as u8);
    }
    let text = std::fs::read_to_string("/proc/net/wireless").ok()?;
    let line = text.lines().find(|l| l.trim_start().starts_with(&format!("{name}:")))?;
    let quality: f32 = line.split_whitespace().nth(2)?.trim_end_matches('.').parse().ok()?;
    Some(((quality / 70.0) * 100.0).round().clamp(0.0, 100.0) as u8)
}

/// The RSSI in dBm of the network iwd's connected station is on, over the system bus; none
/// without iwd (never started for this), a connection or an answer within a second.
fn iwd_signal_dbm() -> Option<i32> {
    use gizlet_base::dbus::{Connection, Value, NO_AUTO_START};
    const IWD: &str = "net.connman.iwd";
    // Every read and write of the bus gives up after a second, the handshake's too.
    let stream = std::os::unix::net::UnixStream::connect(gizlet_base::dbus::system_bus_socket_path()).ok()?;
    let second = Some(std::time::Duration::from_secs(1));
    stream.set_read_timeout(second).ok()?;
    stream.set_write_timeout(second).ok()?;
    let mut bus = Connection::from_stream(stream, false).ok()?;
    let mut call = |path: &str, iface: &str, member: &str| -> Option<Vec<Value>> {
        let serial = bus.send_call_with_flags(NO_AUTO_START, IWD, path, iface, member, Vec::new()).ok()?;
        bus.wait_reply(serial, None).ok().map(|reply| reply.body)
    };
    let objects = call("/", "org.freedesktop.DBus.ObjectManager", "GetManagedObjects")?;
    let (station, network) = objects.first()?.as_dict_entries()?.into_iter().find_map(|(path, ifaces)| {
        let station = ifaces.dict_get("net.connman.iwd.Station")?;
        (station.dict_get("State")?.as_str()? == "connected").then_some(())?;
        let Value::ObjectPath(network) = station.dict_get("ConnectedNetwork")? else { return None };
        let Value::ObjectPath(path) = path else { return None };
        Some((path.clone(), network.clone()))
    })?;
    let networks = call(&station, "net.connman.iwd.Station", "GetOrderedNetworks")?;
    let Value::Array(_, networks) = networks.first()? else { return None };
    networks.iter().find_map(|entry| match entry {
        Value::Struct(fields) => match fields.as_slice() {
            [Value::ObjectPath(path), Value::Int16(rssi)] if *path == network => Some(i32::from(*rssi) / 100),
            _ => None,
        },
        _ => None,
    })
}

/// Bluetooth devices connected now, from BlueZ's objects in sysfs: each connection has an `hci*:N` link.
fn bluetooth_connected() -> Option<usize> {
    let dirs = std::fs::read_dir("/sys/class/bluetooth").ok()?;
    Some(dirs.flatten().filter(|e| e.file_name().to_string_lossy().contains(':')).count())
}

/// Only installed apps have entry metadata. A dropped archive can already appear on the shelf
/// while it waits to be unpacked. Keep the entry path and launch arguments private.
pub(super) fn entry_metadata(package: &gizlet_packages::apps::App) -> (Option<&str>, Option<String>) {
    let m = &package.manifest;
    if package.is_pending_gzl() || m.kind() != Kind::App {
        return (None, None);
    }
    let extension = Path::new(&m.entry)
        .extension()
        .and_then(|ext| ext.to_str())
        .filter(|ext| !ext.is_empty())
        .map(str::to_lowercase);
    (m.runner.as_deref(), extension)
}

impl Device {
    /// Resolve only the requested app on a get or launch, even in a large ROM library.
    fn app_metadata(&self, ctx: &Ctx, only: Option<&str>) -> Vec<Value> {
        let library = self.library();
        let origins = gizlet_packages::store::Store::new(&library).origins();
        let played: BTreeMap<String, u64> = std::fs::read_to_string(ctx.profile_dir.join("launcher/recent.ini"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| {
                let (id, t) = l.split_once(' ')?;
                Some((id.to_string(), t.trim().parse().ok()?))
            })
            .collect();
        let updates = self.with_updates();
        let meta = |package: &gizlet_packages::apps::App, kind: &str, running: Option<bool>| {
            let m = &package.manifest;
            let (runner, entry_extension) = entry_metadata(package);
            let origin = origins.get(m.id.as_str());
            let raw: Value = std::fs::read(package.dir.join(gizlet_packages::apps::MANIFEST)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
            json!({
                "id": m.id,
                "kind": kind,
                "name": m.name,
                "localized_name": m.name_for(&ctx.lang),
                "category": origin.and_then(|o| o.category.clone()).or_else(|| m.category.clone()),
                "platform": origin.and_then(|o| o.platform.clone()).or_else(|| m.platform.clone()),
                "runner": runner,
                "entry_extension": entry_extension,
                "tags": origin.and_then(|o| o.tags.clone()).unwrap_or_else(|| m.tags.clone()),
                "color": m.color,
                "icon_path": package.icon_path,
                "version": m.version,
                "installed_at": package.installed.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()),
                "last_played_at": played.get(m.id.as_str()),
                "has_update": updates.as_ref().map(|ids| ids.contains(m.id.as_str())),
                "background": raw.get("background").cloned().unwrap_or_else(|| json!([])),
                "running": running,
                "is_self": m.id == ctx.app_id,
            })
        };
        let mut snapshot = None;
        let mut list = Vec::new();
        for app in library.scan().iter().filter(|app| only.is_none_or(|id| app.id() == id)) {
            let mut row = meta(app, "app", None);
            if !app.is_pending_gzl() && app.manifest.assets.iter().any(|slot| slot.required) {
                // The index supplies only volume labels. Keep those and slot details private.
                let (bindings, mounted, index) = snapshot.get_or_insert_with(|| {
                    (local_assets::load_bindings(&self.prefix), MountedVolumes::detect(), AssetIndex::default())
                });
                let state = local_assets::app_playability_with(&library, app, mounted, bindings, index, &ctx.lang);
                row["playability"] = match state {
                    AppPlayability::Ready => "ready",
                    AppPlayability::Missing { .. } => "missing",
                    AppPlayability::Offline { .. } => "offline",
                }.into();
            }
            list.push(row);
        }
        if only.is_some() && !list.is_empty() {
            return list;
        }
        for service in library.services().unwrap_or_default() {
            if only.is_some_and(|id| service.package.id() != id) {
                continue;
            }
            let running = matches!(service.state, gizlet_packages::services::State::Running);
            list.push(meta(&service.package, "service", Some(running)));
        }
        list
    }
}

impl Backend for Device {
    fn apps(&self, ctx: &Ctx) -> Vec<Value> {
        self.app_metadata(ctx, None)
    }

    fn app(&self, ctx: &Ctx, id: &str) -> Option<Value> {
        self.app_metadata(ctx, Some(id)).into_iter().next()
    }

    fn allowed(&self, ctx: &Ctx, id: &str) -> bool {
        let parental = gizlet_base::parental::Parental::load(&gizlet_base::parental::Parental::path_in(&self.prefix));
        parental.allowed(&ctx.profile_id, id)
    }

    fn profile(&self, ctx: &Ctx) -> Value {
        let profiles = gizlet_base::profiles::Profiles::new(self.prefix.clone());
        let name = profiles.find(&ctx.profile_id).map(|p| p.label().to_string()).unwrap_or_default();
        let s = gizlet_base::settings::Settings::load(&gizlet_base::settings::settings_path(&ctx.profile_dir));
        json!({
            "id": ctx.profile_id,
            "name": name,
            "language": ctx.lang,
            "theme": match s.theme { gizlet_base::settings::Theme::Dark => "dark", gizlet_base::settings::Theme::Light => "light" },
            "swap_ab": s.swap_ab,
            "clock_24h": s.clock_24h,
            "battery_percent": s.battery_percent,
            "ui_sounds": s.ui_sounds,
        })
    }

    fn return_context(&self) -> Option<ReturnContext> {
        self.paths.read_state().return_context
    }

    fn return_to(&self) -> Option<Target> {
        self.paths.read_state().return_to
    }

    fn handoff(&self, next: Target, return_to: Option<Target>) -> Result<(), Error> {
        self.paths.request(next, return_to).map_err(|e| Error::io(format!("cannot hand the screen over: {e}")))
    }

    fn backgrounded(&self) -> Option<String> {
        self.paths.backgrounded()
    }

    fn status(&self) -> Value {
        let battery = gizlet_base::machine::battery_level(Path::new("/sys/class/power_supply"));
        let links = gizlet_base::network::links();
        let relay_sharing = gizlet_base::relay_status::read().is_some_and(|r| r.connected && r.sharing);
        let (main, kind, usb_sharing) = network_status(&links, relay_sharing);
        let signal = main.filter(|l| l.kind == gizlet_base::network::Kind::Wifi).and_then(|l| wifi_signal(&l.name));
        let volume = read_volume();
        let muted = saved_volume(&self.prefix).is_some_and(|v| v.muted);
        let brightness = gizlet_device::backlight::Backlight::detect().ok().and_then(|mut b| b.percent());
        json!({
            "battery": battery.map(|b| json!({ "percent": b.percent, "charging": b.charging })),
            "network": { "online": kind.is_some(), "kind": kind, "signal": signal, "usb_sharing": usb_sharing },
            "bluetooth": { "connected": bluetooth_connected() },
            "audio": { "volume": volume.map(|v| (v * 100.0).round() as u8), "muted": muted, "output": output() },
            "brightness": brightness,
        })
    }

    fn now_playing(&self) -> Option<Value> {
        self.with_watch(|watch| {
            watch.wait_heard(HEAR_WAIT);
            Self::now_playing_session(&watch.now)
        })
    }

    fn now_playing_changed(&self) -> Option<Option<Value>> {
        self.with_watch(|watch| watch.poll().then(|| Self::now_playing_session(&watch.now)))
    }

    fn downloads(&self) -> Vec<Value> {
        #[cfg(all(feature = "gizlet-os", target_os = "linux"))]
        {
            let library = self.library();
            let Ok(snapshot) = gizlet_packages::store_jobs::Remote::new(&library).snapshot() else { return Vec::new() };
            let job = |job: &gizlet_packages::store_jobs::Job, active: bool| {
                let progress = match job.progress {
                    Some(gizlet_packages::store::Progress::Downloading(done, total)) => json!({ "stage": "downloading", "done": done, "total": total }),
                    Some(gizlet_packages::store::Progress::Unpacking(done, total)) => json!({ "stage": "unpacking", "done": done, "total": total }),
                    Some(gizlet_packages::store::Progress::Installing) => json!({ "stage": "installing" }),
                    None => Value::Null,
                };
                json!({ "id": job.id, "name": job.name, "repo": job.repo, "active": active, "removing": job.removing, "can_cancel": job.can_cancel, "progress": progress })
            };
            snapshot.active.iter().map(|j| job(j, true)).chain(snapshot.waiting.iter().map(|j| job(j, false))).collect()
        }
        #[cfg(not(all(feature = "gizlet-os", target_os = "linux")))]
        Vec::new()
    }

    fn set_volume(&self, percent: u8) -> Result<u8, Error> {
        write_volume(f32::from(percent) / 100.0)?;
        persist_volume(&self.prefix, gizlet_device::device_levels::SavedVolume::new(percent, false));
        Ok(percent)
    }

    fn set_muted(&self, muted: bool) -> Result<bool, Error> {
        // The system UI service mutes as its Mute key does, remembering the level to come back to,
        // so the key, its menu and the volume keys go on from there. Without it, or with one from
        // before it took this line (it answers nothing), the proxy mutes on its own.
        if let Ok(stream) = self.connect_system_ui() {
            match Self::ask(stream, &ControlLine::Mute(muted))?.first().map(String::as_str) {
                Some("muted 1") => return Ok(true),
                Some("muted 0") => return Ok(false),
                Some("no") => return Err(Error::io("no volume control")),
                _ => {}
            }
        }
        self.set_muted_here(muted)
    }

    fn set_brightness(&self, percent: u8) -> Result<u8, Error> {
        let mut backlight = gizlet_device::backlight::Backlight::detect().map_err(|e| Error::io(format!("no backlight: {e:?}")))?;
        backlight.set(f32::from(percent) / 100.0).map_err(Error::io)?;
        let writer = Arc::new(gizlet_base::BgWriter::start());
        let persister = gizlet_device::device_levels::LevelPersister::new(self.prefix.clone(), writer.clone());
        persister.save_brightness_percent(percent);
        persister.flush();
        Ok(percent)
    }

    fn media_command(&self, id: &str, command: Command) -> Result<(), Error> {
        let known = self.with_watch(|watch| {
            watch.wait_heard(HEAR_WAIT);
            watch.now.session(id).map(|s| s.accepts(command.word()))
        });
        match known {
            None => Err(Error::not_found(format!("{id} has no media session"))),
            Some(false) => Err(Error::invalid(format!("{id} does not take {}", command.word()))),
            Some(true) => self.control(&ControlLine::Command(id.into(), command)),
        }
    }

    fn media_volume(&self, id: &str, percent: u8) -> Result<u8, Error> {
        self.control(&ControlLine::Volume(id.into(), percent)).map(|()| percent)
    }

    fn cancel_download(&self, id: &str) -> Result<(), Error> {
        #[cfg(all(feature = "gizlet-os", target_os = "linux"))]
        {
            let library = self.library();
            let remote = gizlet_packages::store_jobs::Remote::new(&library);
            let snapshot = remote.snapshot().map_err(|e| Error::io(e.to_string()))?;
            if !snapshot.active.iter().chain(snapshot.waiting.iter()).any(|j| j.id == id && j.can_cancel) {
                return Err(Error::not_found(format!("no download of {id} to cancel")));
            }
            remote.cancel(id).map_err(|e| Error::io(e.to_string()))
        }
        #[cfg(not(all(feature = "gizlet-os", target_os = "linux")))]
        Err(Error::not_found(format!("no download of {id} to cancel")))
    }

    fn sleep(&self) -> Result<(), Error> {
        let socket = std::env::var_os("GIZLET_POWER_SOCKET").map_or_else(|| PathBuf::from("/run/gizlet/power.sock"), PathBuf::from);
        let mut stream = std::os::unix::net::UnixStream::connect(&socket).map_err(|e| Error::io(format!("gizlet-power is not running: {e}")))?;
        stream.write_all(b"sleep\n").map_err(|e| Error::io(e.to_string()))
    }

    #[cfg(target_os = "linux")]
    fn external_volumes(&self, ctx: &Ctx) -> Result<Vec<Value>, Error> {
        match &self.media {
            Some(session) => session.volumes(),
            None if ctx.desktop_session.is_some() => Err(Error::not_found("no active desktop storage session")),
            None => Ok(super::files::volumes(&self.volumes())),
        }
    }

    #[cfg(target_os = "linux")]
    fn eject(&self, volume: &str, token: &str) -> Result<(), Error> {
        self.media.as_ref().ok_or_else(|| Error::not_found("no ejectable volume"))?
            .eject(&self.prefix, volume, token)
    }

    fn volumes(&self) -> Vec<Volume> {
        let tf1 = gizlet_packages::storage_v2::detect_tf1(&self.prefix);
        let tf2 = gizlet_packages::storage_v2::tf2_mount(&self.prefix);
        let mut volumes = Vec::new();
        let home = self.home();
        if home.is_dir() {
            volumes.push(Volume::new("home", home));
        }
        if let Some(tf1) = &tf1 {
            volumes.push(Volume {
                id: "tf1".into(),
                mount: tf1.public_root.clone(),
                rw_mount: Some(tf1.rw_root.clone()),
                protected_dirs: vec![
                    gizlet_packages::storage_v2::TF1_APPS_DIR.into(),
                    gizlet_base::paths::TF1_SHARED_DIR.into(),
                ],
            });
        }
        if let Some(path) = tf2.as_ref().filter(|p| gizlet_packages::files::mounted(p)) {
            volumes.push(Volume::new("tf2", path.clone()));
        }
        let mut others: Vec<PathBuf> = std::fs::read_dir("/media").into_iter().flatten().flatten().map(|e| e.path()).collect();
        others.sort();
        for path in others {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if name == "home"
                || name == "tf1"
                || tf1.as_ref().is_some_and(|t| t.public_root == path)
                || Some(&path) == tf2.as_ref()
                || name == "emmc"
                || name.starts_with('.')
                || !gizlet_packages::files::mounted(&path)
            {
                continue;
            }
            if path == Path::new("/") || path.starts_with(&self.prefix) {
                continue;
            }
            volumes.push(Volume::new(name, path));
        }
        volumes
    }

    fn home(&self) -> PathBuf {
        gizlet_base::profiles::Profiles::new(self.prefix.clone()).current_dir().map(|dir| dir.join("home")).unwrap_or_else(|_| PathBuf::from("/home"))
    }

    fn saves(&self, ctx: &Ctx, id: &str) -> Result<(PathBuf, u32), Error> {
        let uid = self.library().package_uid(id).map_err(|e| Error::not_found(format!("{id}: {e}")))?;
        Ok((ctx.profile_dir.join("apps").join(id), uid))
    }

    fn confirm(&self, _ctx: &Ctx, request: crate::confirm::InstallRequest) -> crate::confirm::HostAnswer {
        crate::confirm::ask_host(&crate::confirm::queue_dir(&self.prefix), &request)
    }

    fn confirm_store_install(
        &self,
        _ctx: &Ctx,
        request: crate::confirm::InstallRequest,
        items: &[crate::confirm::InstallItem],
    ) -> crate::confirm::HostAnswer {
        crate::confirm::ask_host_install(&crate::confirm::queue_dir(&self.prefix), &request, items)
    }

    fn handoff_confirm(&self, ctx: &Ctx) -> Result<(), Error> {
        let return_to = match ctx.mode {
            gizlet_packages::permissions::Mode::Launcher => Target::Launcher {
                id: ctx.app_id.clone(),
                mode: crate::handoff::LauncherMode::Launcher,
            },
            gizlet_packages::permissions::Mode::Preview => Target::Launcher {
                id: ctx.app_id.clone(),
                mode: crate::handoff::LauncherMode::Preview,
            },
            gizlet_packages::permissions::Mode::App => Target::App {
                id: ctx.app_id.clone(),
                args: self.caller_args.clone(),
            },
        };
        self.paths
            .push_handoff(
                Target::System { target: crate::handoff::SystemTarget::Confirm.as_string() },
                return_to,
            )
            .map_err(|e| Error::io(format!("cannot hand the screen over for confirmation: {e}")))
    }

    fn storage(&self) -> Value {
        let library = self.library();
        let (total, free) = std::fs::File::open(&self.prefix)
            .ok()
            .and_then(|dir| gizlet_packages::files::space_of(std::os::fd::AsRawFd::as_raw_fd(&dir)).ok())
            .map_or((None, None), |s| (Some(s.total), Some(s.free)));
        let (tf1_mount, tf1_total, tf1_free) = match library.tf1() {
            Some(tf1) => {
                let space = std::fs::File::open(&tf1.public_root)
                    .ok()
                    .and_then(|dir| gizlet_packages::files::space_of(std::os::fd::AsRawFd::as_raw_fd(&dir)).ok());
                (
                    Some(tf1.public_root.to_string_lossy().into_owned()),
                    space.map(|s| s.total),
                    space.map(|s| s.free),
                )
            }
            None => (None, None, None),
        };
        let apps: Vec<Value> = library.scan().iter().map(|app| json!({ "id": app.id(), "bytes": gizlet_packages::apps::disk_size(&app.dir) })).collect();
        let runtimes: Vec<Value> = library.scan_runtimes().iter().map(|rt| json!({ "id": rt.package.id(), "bytes": rt.size, "used_by": rt.dependents })).collect();
        let mut obj = json!({ "data_total": total, "data_free": free, "apps": apps, "runtimes": runtimes });
        if let Some(mount) = tf1_mount {
            obj["tf1_mount"] = json!(mount);
            obj["tf1_total"] = json!(tf1_total);
            obj["tf1_free"] = json!(tf1_free);
        }
        obj
    }

    fn staging(&self) -> PathBuf {
        let dir = staging_dir(&self.prefix);
        if std::fs::create_dir_all(&dir).is_ok() && gizlet_base::users::is_root() {
            let _ = gizlet_base::ownership::fix_dir(&dir, 0, 0, 0o700);
        }
        dir
    }

    fn install_local(&self, file: &Path) -> Result<(String, String), Error> {
        let library = self.library();
        let app = gizlet_packages::store::Store::new(&library).install_file(&library, file).map_err(|e| Error::invalid(e.to_string()))?;
        if app.manifest.kind() != Kind::App {
            return Err(Error::invalid(format!("{} is not an app", app.manifest.id)));
        }
        Ok((app.manifest.id.clone(), app.manifest.version.clone()))
    }

    fn uninstall(&self, id: &str) -> Result<Vec<String>, Error> {
        let library = self.library();
        let before: BTreeSet<String> = library.runtimes().iter().map(|rt| rt.id().to_string()).collect();
        gizlet_packages::store::Store::new(&library).uninstall(&library, id).map_err(|e| Error::io(e.to_string()))?;
        let after: BTreeSet<String> = library.runtimes().iter().map(|rt| rt.id().to_string()).collect();
        Ok(before.difference(&after).cloned().collect())
    }

    fn in_use(&self, id: &str) -> bool {
        self.library().in_use(id)
    }

    fn exclude_runs(&self, id: &str) -> Result<Option<gizlet_base::FileLock>, Error> {
        let library = self.library();
        library.not_running(&library.apps_lock_dir(), id).map(Some).map_err(|e| Error::new(code::BUSY, e))
    }

    fn package_size(&self, id: &str) -> u64 {
        let library = self.library();
        library
            .get(id)
            .map(|app| gizlet_packages::apps::disk_size(&app.dir))
            .unwrap_or_else(|_| gizlet_packages::apps::disk_size(&library.apps_dir().join(id)))
    }

    fn app_dir(&self, ctx: &Ctx) -> Result<PathBuf, Error> {
        self.library()
            .get(&ctx.app_id)
            .map(|app| app.dir)
            .map_err(|e| Error::not_found(format!("app {} not found: {e}", ctx.app_id)))
    }

    fn assets_volumes(&self) -> Result<Vec<local_assets::StatelessVolumeStatus>, Error> {
        let (_, vols) = self.asset_mounted();
        Ok(local_assets::volume_statuses(&self.prefix, &vols))
    }

    fn assets_refresh_index(
        &self,
        volume: Option<&str>,
        mode: local_assets::ScanMode,
    ) -> Result<local_assets::RefreshIndexSummary, Error> {
        let (mounted, vols) = self.asset_mounted();
        let cancel = std::sync::atomic::AtomicBool::new(false);
        local_assets::refresh_volume_file_index(
            &self.prefix,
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
        let (_, vols) = self.asset_mounted();
        let cancel = std::sync::atomic::AtomicBool::new(false);
        local_assets::match_rules_against_file_index(
            &self.prefix,
            entries,
            &vols,
            volume,
            mode,
            &cancel,
        )
        .map_err(|e| match e {
            local_assets::ScanRunError::Cancelled => Error::new(code::USER_CANCELLED, "scan cancelled"),
            local_assets::ScanRunError::Message(msg) if msg.contains("is not mounted") => Error::not_found(msg),
            local_assets::ScanRunError::Message(msg) => Error::io(msg),
        })
    }

    fn resolve_store_install(
        &self,
        _ctx: &Ctx,
        repo: &str,
        channel: Option<gizlet_packages::store::Channel>,
    ) -> Result<StoreInstallResolution, Error> {
        let library = self.library();
        let store = gizlet_packages::store::Store::new(&library);
        for (installed_id, origin) in store.origins() {
            if origin.repo.eq_ignore_ascii_case(repo)
                && library
                    .get(&installed_id)
                    .ok()
                    .is_some_and(|installed| installed.manifest.kind() == Kind::App)
            {
                return Ok(StoreInstallResolution::AlreadyInstalled);
            }
        }
        let (offer, effective) = match store.offer_on(repo, channel) {
            Ok(pair) => pair,
            Err(gizlet_packages::store::Error::Offline) => {
                return Err(Error::io("cannot reach gizlet.io; check the network"));
            }
            Err(err) => return Ok(StoreInstallResolution::Unavailable(err.to_string())),
        };
        if offer.kind != "app" {
            return Ok(StoreInstallResolution::DisallowedKind(offer.kind));
        }
        if let Ok(installed) = library.get(&offer.id) {
            if installed.manifest.kind() == Kind::App {
                return Ok(StoreInstallResolution::AlreadyInstalled);
            }
            return Ok(StoreInstallResolution::Unavailable(format!(
                "{} is already installed with a different package kind",
                offer.id
            )));
        }
        if offer.package.url.is_none() || offer.package.sha256.is_none() || offer.package.size.is_none() {
            return Ok(StoreInstallResolution::Unavailable("package metadata incomplete".into()));
        }
        let mut size_bytes = offer.package.size.unwrap_or(0);
        if let Some(assets) = offer.package.assets.as_deref() {
            for asset in assets {
                if asset.required && asset.download {
                    size_bytes = size_bytes.saturating_add(asset.size.unwrap_or(0));
                }
            }
        }
        let mut runtimes = Vec::new();
        for rt in &offer.runtimes {
            let up_to_date = library.get(&rt.id).ok().is_some_and(|installed| {
                installed.manifest.kind() == Kind::Runtime && installed.manifest.version == rt.version
            });
            if !up_to_date {
                runtimes.push((rt.id.clone(), rt.size.unwrap_or(0)));
            }
        }
        Ok(StoreInstallResolution::Ready(ResolvedStoreInstall {
            repo: offer.repo,
            id: offer.id,
            name: offer.name,
            kind: Kind::App,
            version: offer.version,
            channel: effective,
            size_bytes,
            runtimes,
        }))
    }

    fn enqueue_store_installs(&self, items: &[ResolvedStoreInstall]) -> Result<Vec<String>, Error> {
        let requests: Vec<gizlet_packages::store_jobs::Request> = items
            .iter()
            .map(|item| gizlet_packages::store_jobs::Request {
                repo: item.repo.clone(),
                id: item.id.clone(),
                name: item.name.clone(),
                operation: gizlet_packages::store_jobs::Operation::Install(Kind::App),
                channel: Some(item.channel),
            })
            .collect();
        #[cfg(all(feature = "gizlet-os", target_os = "linux"))]
        let accepted = {
            let library = self.library();
            gizlet_packages::store_jobs::Remote::new(&library)
                .submit(requests)
                .map_err(|e| Error::io(e.to_string()))?
        };
        #[cfg(not(all(feature = "gizlet-os", target_os = "linux")))]
        let accepted = self.local_queue.submit(requests);
        Ok(accepted.into_iter().map(|job| job.repo).collect())
    }
}
