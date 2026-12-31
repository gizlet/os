//! A per-launch worker in its own mount namespace receives the host's /media
//! changes. Only its filtered tmpfs is shared downstream. Closing the launcher
//! tears the namespace down even on an interrupted startup or forced exit.

use super::{mounts, Access, Mount, TREE};
use crate::host_broker::{code, files, Error, Volume};
use gizlet_base::names::{DESKTOP_GUARD_ENV, DESKTOP_MEDIA_ENV};
use gizlet_packages::apps::AssetKind;
use gizlet_packages::local_assets::{self, MountPlan};
use gizlet_packages::storage_v2::{TF1_PUBLIC_ROOT, TF1_READY_MARKER};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::time::Duration;

const HANDOFF: &str = "GIZLET_INTERNAL_DESKTOP_MEDIA";
const EXCHANGE_GROUP: u32 = 19999;
const USB_STATE: &str = "/run/gizlet-usb";
const USB_EJECT: &str = "/usr/lib/gizlet/gizlet-usb-eject";
const TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Drive {
    mount: Mount,
    sequence: u64,
}

fn sequence(disk: &str) -> Option<u64> {
    fs::read_to_string(format!("/sys/class/block/{disk}/diskseq"))
        .ok()?
        .trim()
        .parse()
        .ok()
}

fn table() -> io::Result<String> {
    // /proc/self would describe the thread group leader, i.e. the host.
    Ok(String::from_utf8_lossy(&fs::read("/proc/thread-self/mountinfo")?).into_owned())
}

fn drives(mounts: &str) -> BTreeMap<String, Drive> {
    let mut result = BTreeMap::new();
    for mount in mounts.lines().filter_map(Mount::parse) {
        let Some(seq) = sequence(&mount.disk) else {
            continue;
        };
        let Ok(dev) = fs::read_to_string(format!("/sys/class/block/{}/dev", mount.node)) else {
            continue;
        };
        if dev.trim() != mount.dev {
            continue;
        }
        let state = if mount.disk.starts_with("sd") {
            format!("{USB_STATE}/{}.mount", mount.node)
        } else {
            format!("/run/udev/data/b{}", mount.dev)
        };
        let Ok(props) = fs::read_to_string(state) else {
            continue;
        };
        let Some(slot) = mount.slot(&props, seq) else {
            continue;
        };
        if sequence(&mount.disk) == Some(seq) {
            result.insert(
                slot,
                Drive {
                    mount,
                    sequence: seq,
                },
            );
        }
    }
    result
}

fn slot_path(slot: &str) -> PathBuf {
    Path::new(TREE).join(slot)
}

fn attach(slot: &str, file: &File, writable: bool) -> io::Result<()> {
    let path = slot_path(slot);
    let tree = mounts::clone_tree(file, writable)?;
    mounts::directory(&path)?;
    if let Err(error) = mounts::publish(tree, &path) {
        let _ = fs::remove_dir(path);
        return Err(error);
    }
    Ok(())
}

fn static_views(access: Access) -> io::Result<()> {
    mounts::isolate()?;
    let root = Path::new(TREE);
    match mounts::directory(root) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            let meta = fs::symlink_metadata(root)?;
            if !meta.is_dir() || meta.uid() != 0 || meta.mode() & 0o022 != 0 {
                return Err(io::Error::other("unsafe media mountpoint"));
            }
        }
        result => result?,
    }
    mounts::tmpfs(root, false)?;
    mounts::directory(&slot_path("shared"))?;
    if access != Access::SharedOnly {
        attach("home", &mounts::open(Path::new("/home"), None)?, false)?;
        if Path::new(TF1_READY_MARKER).exists() {
            attach(
                "tf1",
                &mounts::open(Path::new(TF1_PUBLIC_ROOT), None)?,
                false,
            )?;
            // Mask both protected directories before sharing this namespace.
            // The launcher supplies only this package's shared folder separately.
            for name in ["apps", "shared"] {
                let path = slot_path("tf1").join(name);
                if !fs::symlink_metadata(&path)?.is_dir() {
                    return Err(io::Error::other("invalid TF1 layout"));
                }
                mounts::tmpfs(&path, true)?;
            }
        }
    }
    mounts::propagation(root, libc::MS_SHARED)
}

/// An external asset must come from a filtered, read-only view that was
/// actually exported to this session. Keep only the selected file or subtree
/// live while the mount plan runs. No original volume mount enters the app.
fn apply_assets(plan: &mut MountPlan, original: &str) -> io::Result<()> {
    let stage = Path::new("/media/.desktop-assets");
    let mut temporary = Vec::new();
    let mut pin = |source: &mut PathBuf, kind: AssetKind| -> io::Result<()> {
        if source
            .components()
            .any(|c| c == std::path::Component::ParentDir)
        {
            return Err(io::Error::other("invalid desktop asset path"));
        }
        if !source.starts_with("/media")
            || source.starts_with(plan.pkg_dir.join(".gizlet/user-assets"))
        {
            return Ok(());
        }
        if local_assets::is_forbidden_path(source, false) {
            return Err(io::Error::other("protected asset source"));
        }
        let (root, rel) = if let Ok(rel) = source.strip_prefix(TF1_PUBLIC_ROOT) {
            (mounts::open(&slot_path("tf1"), None)?, rel)
        } else {
            let mounted = original
                .lines()
                .filter_map(Mount::parse)
                .find(|m| source.starts_with(&m.path))
                .ok_or_else(|| io::Error::other("unavailable asset volume"))?;
            let root = if mounted.disk.starts_with("sd") {
                slot_path(&format!("usb-{}", mounted.node))
            } else {
                slot_path("tf2")
            };
            let root = mounts::open(&root, None)?;
            let meta = root.metadata()?;
            if format!("{}:{}", libc::major(meta.dev()), libc::minor(meta.dev())) != mounted.dev {
                return Err(io::Error::other("asset volume changed"));
            }
            (
                root,
                source
                    .strip_prefix(&mounted.path)
                    .map_err(io::Error::other)?,
            )
        };
        let directory = kind == AssetKind::Dir;
        let tree = mounts::asset(&root, rel, directory)?;
        if temporary.is_empty() {
            fs::create_dir(stage)?;
        }
        let path = stage.join(temporary.len().to_string());
        if directory {
            fs::create_dir(&path)?;
        } else {
            File::create_new(&path)?;
        }
        mounts::publish(tree, &path)?;
        *source = path.clone();
        temporary.push((path, directory));
        Ok(())
    };
    if let Some(root) = &mut plan.root_overlay_lower {
        pin(root, AssetKind::Dir)?;
    }
    for bind in &mut plan.binds {
        pin(&mut bind.source, bind.kind)?;
    }
    local_assets::apply_mount_plan_in_ns(plan, true).map_err(io::Error::other)?;
    // On any error the child exits before dropping privileges or running an
    // entry. A successful launch must leave no secondary path to a bound slot.
    for (path, directory) in &temporary {
        mounts::unmount(path, false)?;
        if *directory {
            fs::remove_dir(path)?;
        } else {
            fs::remove_file(path)?;
        }
    }
    if !temporary.is_empty() {
        fs::remove_dir(stage)?;
    }
    Ok(())
}

/// Handoff is root-to-root through the existing systemd scope command. It is
/// consumed before dropping credentials and never contains user-specified paths.
pub(crate) fn enter(
    user: &mut gizlet_base::users::Credentials,
    pending: &mut Option<MountPlan>,
) -> io::Result<bool> {
    let handoff = std::env::var(HANDOFF);
    // SAFETY: single threaded --drop-privileges, before exec.
    unsafe {
        std::env::remove_var(HANDOFF);
    }
    let guarded = std::env::var(DESKTOP_GUARD_ENV).as_deref() == Ok("1");
    if !gizlet_base::users::enforced() || (!guarded && handoff.is_err()) {
        return Ok(false);
    }
    let invalid = || io::Error::other("missing or stale desktop media namespace");
    let app_id = std::env::var("GIZLET_APP_ID")
        .ok()
        .filter(|id| gizlet_base::names::is_valid_id(id))
        .ok_or_else(invalid)?;
    let handoff = handoff.map_err(|_| invalid())?;
    let mut fields = handoff.split(':');
    let tid = fields
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .ok_or_else(invalid)?;
    let ino = fields
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .ok_or_else(invalid)?;
    let mode = fields.next().ok_or_else(invalid)?;
    if !matches!(mode, "shared" | "read" | "exchange") || fields.next().is_some() {
        return Err(invalid());
    }
    let ns = File::open(format!("/proc/{tid}/ns/mnt"))?;
    if ns.metadata()?.ino() != ino || fs::metadata(format!("/proc/{tid}"))?.uid() != 0 {
        return Err(invalid());
    }
    let cwd = std::env::current_dir()?;
    // SAFETY: the worker owns the checked namespace. Clone before making changes.
    if unsafe { libc::setns(ns.as_raw_fd(), libc::CLONE_NEWNS) } != 0 {
        return Err(io::Error::last_os_error());
    }
    mounts::isolate()?;
    // Even when the host creates media.mount *after* this launch, its new
    // top-level mount must never cover the restricted /media in the child.
    // The separately shared TREE mount remains a slave of the worker.
    mounts::propagation(Path::new("/"), libc::MS_PRIVATE)?;
    // No inherited raw /media mounts, not even inaccessible duplicates that
    // would keep a hot-unplugged drive busy. Preserve only our own package.
    let app_dir = std::env::var_os("GIZLET_APP_DIR")
        .map(PathBuf::from)
        .ok_or_else(invalid)?;
    let mut plan = pending.take();
    let pkg_dir = match &plan {
        Some(p) => {
            if p.app_id != app_id
                || p.overlay_view_dir.as_ref().is_some_and(|view| {
                    view != &app_dir || view != &Path::new(local_assets::APP_VIEW_ROOT).join(&app_id)
                })
            {
                return Err(invalid());
            }
            p.pkg_dir.clone()
        }
        None => app_dir,
    };
    let original = table()?;
    let package = if pkg_dir.parent() == Some(Path::new("/media/tf1/apps")) {
        Some(mounts::clone_tree(&mounts::open(&pkg_dir, None)?, false)?)
    } else {
        None
    };
    let raw = Path::new("/media");
    if original
        .lines()
        .any(|l| l.split_ascii_whitespace().nth(4) == Some("/media"))
    {
        mounts::propagation(raw, libc::MS_PRIVATE | libc::MS_REC)?;
        mounts::unmount(raw, true)?;
    }
    mounts::tmpfs(raw, false)?;
    if !super::isolated(&table()?) {
        return Err(io::Error::other("desktop media propagation check failed"));
    }
    if Path::new(TF1_READY_MARKER).exists() {
        let own_shared = format!("tf1/shared/{app_id}");
        for dir in ["tf1", "tf1/apps", "tf1/shared", own_shared.as_str()] {
            mounts::directory(&raw.join(dir))?;
        }
        if let Some(package) = package {
            mounts::directory(&pkg_dir)?;
            mounts::publish(package, &pkg_dir)?;
        }
    }
    // The regular drop path now overlays this package's own shared directory.
    // Cover both public-home aliases, including on bases predating private HOME.
    for home in [Path::new("/home"), Path::new("/run/gizlet/profile/home")] {
        if mode == "shared" {
            mounts::tmpfs(home, true)?;
        } else {
            mounts::publish(mounts::clone_tree(&mounts::open(home, None)?, false)?, home)?;
        }
    }
    if let Some(p) = &mut plan {
        apply_assets(p, &original)?;
    }
    let path = plan
        .as_ref()
        .and_then(|p| p.overlay_view_dir.as_deref())
        .unwrap_or(&cwd);
    std::env::set_current_dir(path)?;
    if mode == "exchange" {
        user.groups.push(EXCHANGE_GROUP);
    }
    Ok(true)
}

// Keep the host and desktop synchronized without placing an I/O operation on
// the supervisor's event loop. A release pauses re-publication until the host
// completes (or abandons) its ordinary, non-lazy unmount.
struct Release {
    slot: String,
    drive: Drive,
    reply: SyncSender<io::Result<()>>,
    done: Receiver<()>,
}

pub(crate) struct Session {
    release: SyncSender<Release>,
}

struct Published {
    drive: Drive,
    exchange: bool,
}

impl Published {
    fn remove(&mut self, slot: &str, surprise: bool) -> io::Result<()> {
        if self.exchange {
            let path = slot_path(&format!("exchange-{slot}"));
            mounts::unmount(&path, surprise)?;
            self.exchange = false;
            let _ = fs::remove_dir(path);
        }
        let path = slot_path(slot);
        mounts::unmount(&path, surprise)?;
        let _ = fs::remove_dir(path);
        Ok(())
    }
}

#[derive(Default)]
struct Views(BTreeMap<String, Published>);

/// A drive may disappear between its mountinfo snapshot and the open. Only
/// those races are optional. A real error must reach the launch handshake.
fn present_volume<T>(opened: io::Result<T>) -> io::Result<Option<T>> {
    match opened {
        Ok(volume) => Ok(Some(volume)),
        Err(error)
            if matches!(
                error.raw_os_error(),
                Some(libc::ENOENT | libc::ENODEV | libc::ESTALE | libc::ENXIO)
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

impl Views {
    fn refresh(&mut self, access: Access) -> io::Result<()> {
        if access == Access::SharedOnly {
            return Ok(());
        }
        // The USB helper's markers use mount IDs from the host namespace. Match
        // only those verified hosts to corresponding mounts in this thread.
        let host = fs::read("/proc/self/mountinfo")?;
        let mut current = drives(&String::from_utf8_lossy(&host));
        let local: Vec<_> = table()?.lines().filter_map(Mount::parse).collect();
        current.retain(|_, drive| {
            let original = &drive.mount;
            if let Some(m) = local.iter().find(|m| {
                m.dev == original.dev && m.node == original.node && m.path == original.path
            }) {
                drive.mount = m.clone();
                true
            } else {
                false
            }
        });
        self.0.retain(|slot, view| {
            current.get(slot) == Some(&view.drive) || view.remove(slot, true).is_err()
        });
        for (slot, drive) in current {
            let m = &drive.mount;
            if !self.0.contains_key(&slot) {
                let Some(dir) = present_volume(mounts::open(Path::new(&m.path), Some(m.id)))?
                else {
                    continue;
                };
                attach(&slot, &dir, false)?;
                self.0.insert(
                    slot.clone(),
                    Published {
                        drive: drive.clone(),
                        exchange: false,
                    },
                );
            }
            let view = self.0.get_mut(&slot).unwrap();
            if view.drive == drive && access == Access::Exchange && m.exchange && !view.exchange {
                // Never create directories on insertion. The owner opts in to
                // this drive with an existing Gizlet directory on FAT/exFAT.
                let path = Path::new(&m.path).join("Gizlet");
                let Ok(dir) = mounts::open(&path, Some(m.id)) else {
                    continue;
                };
                if dir.metadata()?.gid() == EXCHANGE_GROUP {
                    attach(&format!("exchange-{slot}"), &dir, true)?;
                    view.exchange = true;
                }
            }
        }
        Ok(())
    }

    fn release(&mut self, slot: &str, requested: &Drive) -> io::Result<()> {
        let changed = || io::Error::from_raw_os_error(libc::ESTALE);
        let view = self.0.get_mut(slot).ok_or_else(changed)?;
        // Each namespace has its own mount ID. Match the physical drive instead.
        if view.drive.sequence != requested.sequence
            || view.drive.mount.node != requested.mount.node
            || view.drive.mount.dev != requested.mount.dev
            || view.drive.mount.path != requested.mount.path
        {
            return Err(changed());
        }
        // The system USB helper ejects the whole physical disk, including
        // siblings. Leave other USB disks and the TF slots untouched.
        let slots: Vec<_> = self
            .0
            .iter()
            .filter(|(_, entry)| {
                entry.drive.mount.disk == requested.mount.disk
                    && entry.drive.sequence == requested.sequence
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in slots {
            self.0.get_mut(&id).unwrap().remove(&id, false)?;
            self.0.remove(&id);
        }
        Ok(())
    }
}

fn worker(access: Access, ready: SyncSender<io::Result<String>>, requests: Receiver<Release>) {
    let start = || -> io::Result<(String, File)> {
        static_views(access)?;
        let ino = fs::metadata("/proc/thread-self/ns/mnt")?.ino();
        let mode = match access {
            Access::SharedOnly => "shared",
            Access::Read => "read",
            Access::Exchange => "exchange",
        };
        // SAFETY: gettid takes no arguments.
        let identity = format!("{}:{ino}:{mode}", unsafe { libc::gettid() });
        Ok((identity, File::open("/proc/thread-self/mountinfo")?))
    };
    let (identity, watch) = match start() {
        Ok(pair) => pair,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    serve_views(identity, watch, ready, requests, |views| {
        views.refresh(access)
    });
}

fn serve_views(
    identity: String,
    watch: File,
    ready: SyncSender<io::Result<String>>,
    requests: Receiver<Release>,
    mut refresh: impl FnMut(&mut Views) -> io::Result<()>,
) {
    let mut views = Views::default();
    // No background disk reads on a quiet system. poll on mountinfo signals
    // mount/unmount changes even if the underlying directory name is reused.
    let mut poll = libc::pollfd {
        fd: watch.as_raw_fd(),
        events: libc::POLLPRI,
        revents: 0,
    };
    // The host writes the marker just after mount(2). Observe the tmpfs
    // directory as well, including its first creation on a late insertion.
    let usb_stamp = || fs::metadata(USB_STATE).and_then(|m| m.modified()).ok();
    let mut last_usb = usb_stamp();
    // A launch may immediately bind an asset on TF2. Publish every initial
    // view before handing the namespace to the CLI. Both watches are already
    // armed so changes during the scan still trigger the next refresh.
    if let Err(error) = refresh(&mut views) {
        let _ = ready.send(Err(error));
        return;
    }
    if ready.send(Ok(identity)).is_err() {
        return;
    }
    loop {
        let changed = match requests.recv_timeout(Duration::from_millis(300)) {
            Ok(request) => {
                let result = views.release(&request.slot, &request.drive);
                let released = result.is_ok();
                if request.reply.send(result).is_ok() && released {
                    let _ = request.done.recv_timeout(Duration::from_secs(25));
                }
                true
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // SAFETY: one pollfd for our still-open mount table; nonblocking.
                let stamp = usb_stamp();
                let changed = unsafe { libc::poll(&mut poll, 1, 0) } != 0 || stamp != last_usb;
                last_usb = stamp;
                changed
            }
        };
        if changed {
            if let Err(e) = refresh(&mut views) {
                eprintln!("gizlet: refreshing external storage: {e}");
            }
        }
    }
}

fn busy() -> Error {
    Error::new(
        code::BUSY,
        "storage is busy, close open files and try again",
    )
}
fn changed() -> Error {
    Error::not_found("storage changed, refresh the volume list")
}
fn io_error(e: io::Error) -> Error {
    match e.raw_os_error() {
        Some(libc::EBUSY | libc::EAGAIN) => busy(),
        Some(libc::ESTALE | libc::ENOENT | libc::ENODEV | libc::ENXIO) => changed(),
        _ => Error::io(format!("external storage: {e}")),
    }
}

impl Session {
    pub(crate) fn start(access: Access, cmd: &mut Command) -> io::Result<Self> {
        let (ready, receive) = mpsc::sync_channel(1);
        let (release, requests) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("desktop-media".into())
            .spawn(move || worker(access, ready, requests))?;
        cmd.env(
            HANDOFF,
            receive.recv_timeout(TIMEOUT).map_err(io::Error::other)??,
        )
        .env(DESKTOP_MEDIA_ENV, TREE);
        Ok(Self { release })
    }

    pub(crate) fn volumes(&self) -> Result<Vec<Value>, Error> {
        let mut result = Vec::new();
        for (slot, drive) in drives(&table().map_err(io_error)?) {
            let m = &drive.mount;
            if let Some(mut row) =
                files::volumes(&[Volume::new(slot.clone(), PathBuf::from(&m.path))]).pop()
            {
                row["mount"] = format!("/media/{slot}").into();
                row["eject_token"] = m.token(drive.sequence).into();
                result.push(row);
            }
        }
        Ok(result)
    }

    pub(crate) fn eject(&self, prefix: &Path, slot: &str, token: &str) -> Result<(), Error> {
        if !gizlet_base::users::enforced() || !gizlet_base::paths::is_system_data_root(prefix) {
            return Err(changed());
        }
        // Serialize desktop eject requests with OTG mode switching. Never
        // queue an action on an old drive behind a pending operation.
        let lock = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .custom_flags(libc::O_NOFOLLOW)
            .open("/run/gizlet/usb-mode.lock")
            .map_err(io_error)?;
        // SAFETY: the lock is held by the live file until the end of the call.
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(busy());
        }
        let mounts = table().map_err(io_error)?;
        let drive = drives(&mounts).remove(slot).ok_or_else(changed)?;
        let m = &drive.mount;
        if m.token(drive.sequence) != token {
            return Err(changed());
        }
        if (slot == "tf2" && m.has_other_mount(&mounts))
            || gizlet_packages::local_assets::jobs::snapshot(prefix)
                .map_err(|_| busy())?
                .is_some_and(|job| job.is_running())
        {
            return Err(busy());
        }
        let path = Path::new(&m.path);
        let dir = mounts::open(path, Some(m.id)).map_err(io_error)?;
        let (reply, response) = mpsc::sync_channel(1);
        let (_hold, done) = mpsc::channel();
        self.release
            .try_send(Release {
                slot: slot.to_owned(),
                drive: drive.clone(),
                reply,
                done,
            })
            .map_err(|_| busy())?;
        response
            .recv_timeout(TIMEOUT)
            .map_err(|_| busy())?
            .map_err(io_error)?;
        if slot != "tf2" {
            // Only call the system helper with a revalidated name and generation.
            // It serializes all partitions of this USB drive and checks private
            // users and mount IDs under its per-disk lock before unmounting.
            drop(dir);
            let generation = format!("{}:{}", drive.sequence, m.id);
            let (status, _, _) = gizlet_base::process::run_status_for(
                Duration::from_secs(15),
                USB_EJECT,
                &[&m.node, &generation],
            )
            .map_err(Error::io)?;
            if !status.success() {
                return Err(busy());
            }
            if sequence(&m.disk) != Some(drive.sequence)
                || drives(&table().map_err(io_error)?)
                    .values()
                    .any(|d| d.mount.disk == m.disk)
            {
                return Err(changed());
            }
            return Ok(());
        }
        // Flush this filesystem only, after the last desktop writer closed.
        // SAFETY: the exact mount's fd remains live until syncfs completes.
        if unsafe { libc::syncfs(dir.as_raw_fd()) } != 0 {
            return Err(io_error(io::Error::last_os_error()));
        }
        // Same boot-local marker consumed by the Launcher's TF2 row.
        let remember = |state: &str| {
            let text = format!("{state} {} {}", m.node, drive.sequence);
            gizlet_base::write_atomic(Path::new("/run/gizlet/tf2-state"), text.as_bytes())
                .map_err(io_error)
        };
        remember("retry")?;
        let current = table().map_err(io_error)?;
        if drives(&current).get(slot) != Some(&drive) || m.has_other_mount(&current) {
            return Err(changed());
        }
        drop(dir);
        mounts::unmount(path, false).map_err(io_error)?;
        // A private namespace, another partition or a loop device can still
        // hold the filesystem. Require an exclusive claim on the entire disk.
        let _claim = File::options()
            .read(true)
            .custom_flags(libc::O_EXCL | libc::O_NOFOLLOW)
            .open(format!("/dev/{}", m.disk))
            .map_err(io_error)?;
        if sequence(&m.disk) != Some(drive.sequence) {
            return Err(changed());
        }
        remember("ejected")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_volumes_are_tolerated_but_real_open_errors_reach_the_launcher() {
        assert_eq!(present_volume(Ok(7)).unwrap(), Some(7));
        for errno in [libc::ENOENT, libc::ENODEV, libc::ESTALE, libc::ENXIO] {
            assert_eq!(
                present_volume::<()>(Err(io::Error::from_raw_os_error(errno))).unwrap(),
                None
            );
        }
        for errno in [libc::EIO, libc::EACCES, libc::ENOMEM, libc::EMFILE] {
            let result = present_volume::<()>(Err(io::Error::from_raw_os_error(errno)));
            assert_eq!(result.unwrap_err().raw_os_error(), Some(errno));
        }
    }

    #[test]
    fn launch_waits_for_initial_media_and_receives_publication_errors() {
        for failed in [false, true] {
            let (ready, receive) = mpsc::sync_channel(1);
            let (release, requests) = mpsc::sync_channel(1);
            let (scanning, started) = mpsc::sync_channel(1);
            let (resume, proceed) = mpsc::sync_channel(1);
            let watch = File::open("/proc/thread-self/mountinfo").unwrap();
            let worker = std::thread::spawn(move || {
                let mut first = true;
                serve_views("desktop".into(), watch, ready, requests, |_| {
                    if std::mem::take(&mut first) {
                        scanning.send(()).unwrap();
                        proceed.recv_timeout(TIMEOUT).unwrap();
                        if failed {
                            return Err(io::Error::from_raw_os_error(libc::EIO));
                        }
                    }
                    Ok(())
                });
            });
            started.recv_timeout(TIMEOUT).unwrap();
            assert!(matches!(receive.try_recv(), Err(mpsc::TryRecvError::Empty)));
            resume.send(()).unwrap();
            let result = receive.recv_timeout(TIMEOUT).unwrap();
            if failed {
                assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EIO));
            } else {
                assert_eq!(result.unwrap(), "desktop");
            }
            drop(release);
            worker.join().unwrap();
            assert!(matches!(
                receive.try_recv(),
                Err(mpsc::TryRecvError::Disconnected)
            ));
        }
    }
}
