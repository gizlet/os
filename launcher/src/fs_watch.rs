//! Single resident background filesystem watcher for installed apps and inbox state.
//!
//! Replaces the 0.5 s `refresh_apps_async` + 1.0 s `update_inbox` OS thread storms
//! with ONE resident worker thread:
//! - On Linux, uses `inotify(7)` + `eventfd(2)` + `poll(2)` so idle CPU wakeups and
//!   per-second thread creation drop to zero while external installs/inbox writes
//!   are picked up immediately.
//! - On non-Linux (desktop/macOS), sleeps on a `Condvar` and serves explicit check
//!   requests on the same single thread without spawning new OS threads.

use gizlet_launcher::apps::{self, Library};
use gizlet_launcher::inbox;
use gizlet_launcher::local_assets::{self, AssetBindings, AssetIndex, MountedVolumes};
use gizlet_launcher::store::Origin;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::SystemTime;

pub struct AppsRefresh {
    pub stamp: Option<SystemTime>,
    pub runtimes_stamp: Option<SystemTime>,
    pub apps: Vec<apps::App>,
    pub runtimes: Vec<apps::RuntimeUsage>,
    pub origins: BTreeMap<String, Origin>,
    pub bindings: AssetBindings,
    pub index: AssetIndex,
    pub forced: bool,
}

pub struct InboxPoll {
    pub state: inbox::State,
    pub seen: Option<String>,
}

pub enum FsEvent {
    /// `gen == 0` marks an unsolicited inotify scan; nonzero matches `check_apps(_, gen)`.
    AppsChecked { gen: u64, refresh: Option<AppsRefresh> },
    InboxChecked(InboxPoll),
    /// Emitted on Linux when `/proc/self/mountinfo` changes (e.g. TF2 card inserted or removed).
    /// NEVER triggers any disk scanning — only refreshes cached online/offline slot state off-thread.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    MountsChanged {
        mounted: MountedVolumes,
        bindings: AssetBindings,
        index: AssetIndex,
    },
    /// Emitted on Linux when `device/store/asset-{bindings,index,rules}.json` changes
    /// externally (e.g. via CLI `gizlet assets scan/bind/unbind` or background scan worker).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    AssetsChanged {
        bindings: AssetBindings,
        index: AssetIndex,
    },
}

enum Cmd {
    CheckApps {
        prev_stamp: Option<SystemTime>,
        prev_runtimes_stamp: Option<SystemTime>,
        gen: u64,
        force: bool,
    },
    CheckInbox(PathBuf),
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    SetProfile(PathBuf),
    Stop,
}

#[derive(Default)]
struct SharedQueue {
    cmds: Vec<Cmd>,
}

pub struct FsWatcher {
    queue: Arc<(Mutex<SharedQueue>, Condvar)>,
    #[cfg(target_os = "linux")]
    wake_fd: libc::c_int,
    events: Receiver<FsEvent>,
    worker: Option<JoinHandle<()>>,
}

impl FsWatcher {
    pub fn start(
        prefix: PathBuf,
        profile: PathBuf,
        initial_stamp: Option<SystemTime>,
        initial_runtimes_stamp: Option<SystemTime>,
    ) -> Self {
        let queue = Arc::new((Mutex::new(SharedQueue::default()), Condvar::new()));
        let (tx, rx) = mpsc::channel();
        #[cfg(target_os = "linux")]
        let wake_fd = {
            let fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
            fd
        };
        let worker_q = Arc::clone(&queue);
        #[cfg(target_os = "linux")]
        let worker_wake = wake_fd;
        let handle = std::thread::Builder::new()
            .name("fs-watch".into())
            .spawn(move || {
                #[cfg(target_os = "linux")]
                linux_loop(prefix, profile, initial_stamp, initial_runtimes_stamp, worker_q, worker_wake, tx);
                #[cfg(not(target_os = "linux"))]
                {
                    let _ = (profile, initial_stamp, initial_runtimes_stamp);
                    condvar_loop(prefix, worker_q, tx);
                }
            })
            .ok();
        Self {
            queue,
            #[cfg(target_os = "linux")]
            wake_fd,
            events: rx,
            worker: handle,
        }
    }

    fn send(&self, cmd: Cmd) {
        let (lock, cv) = &*self.queue;
        {
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.cmds.push(cmd);
        }
        cv.notify_one();
        #[cfg(target_os = "linux")]
        if self.wake_fd >= 0 {
            let one: u64 = 1;
            unsafe {
                let _ = libc::write(self.wake_fd, (&one as *const u64).cast(), std::mem::size_of::<u64>());
            }
        }
    }

    pub fn check_apps(&self, prev_stamp: Option<SystemTime>, prev_runtimes_stamp: Option<SystemTime>, gen: u64) {
        self.send(Cmd::CheckApps { prev_stamp, prev_runtimes_stamp, gen, force: false });
    }

    pub fn force_check_apps(&self, gen: u64) {
        self.send(Cmd::CheckApps { prev_stamp: None, prev_runtimes_stamp: None, gen, force: true });
    }

    pub fn check_inbox(&self, profile: PathBuf) {
        self.send(Cmd::CheckInbox(profile));
    }

    pub fn set_profile(&self, profile: PathBuf) {
        self.send(Cmd::SetProfile(profile));
    }

    pub fn poll(&self) -> Vec<FsEvent> {
        self.events.try_iter().collect()
    }
}

impl Drop for FsWatcher {
    fn drop(&mut self) {
        self.send(Cmd::Stop);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        #[cfg(target_os = "linux")]
        if self.wake_fd >= 0 {
            unsafe { libc::close(self.wake_fd) };
        }
    }
}

fn load_asset_state(prefix: &std::path::Path) -> (AssetBindings, AssetIndex) {
    (local_assets::load_bindings(prefix), local_assets::load_index(prefix))
}

fn scan_apps_if_changed(
    prefix: &PathBuf,
    prev_stamp: Option<SystemTime>,
    prev_runtimes_stamp: Option<SystemTime>,
    force: bool,
) -> Option<AppsRefresh> {
    let library = Library::new(prefix.clone());
    let stamp = library.stamp();
    let runtimes_stamp = library.runtimes_stamp();
    if !force && stamp == prev_stamp && runtimes_stamp == prev_runtimes_stamp {
        return None;
    }
    let apps = library.scan();
    let runtimes = library.scan_runtimes();
    let origins = gizlet_launcher::store::Store::new(&library).all_origins(&library);
    let (bindings, index) = load_asset_state(prefix);
    Some(AppsRefresh { stamp, runtimes_stamp, apps, runtimes, origins, bindings, index, forced: force })
}

fn read_inbox(prefix: &PathBuf, _profile: &PathBuf) -> InboxPoll {
    InboxPoll {
        state: inbox::state(prefix),
        seen: inbox::summary_seen(prefix),
    }
}

#[cfg(not(target_os = "linux"))]
fn condvar_loop(prefix: PathBuf, queue: Arc<(Mutex<SharedQueue>, Condvar)>, tx: mpsc::Sender<FsEvent>) {
    let (lock, cv) = &*queue;
    loop {
        let cmds = {
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            while guard.cmds.is_empty() {
                guard = cv.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
            std::mem::take(&mut guard.cmds)
        };
        let mut check_apps: Option<(Option<SystemTime>, Option<SystemTime>, u64, bool)> = None;
        let mut check_inbox: Option<PathBuf> = None;
        for cmd in cmds {
            match cmd {
                Cmd::Stop => return,
                Cmd::SetProfile(_) => {}
                Cmd::CheckApps { prev_stamp, prev_runtimes_stamp, gen, force } => {
                    let prev_force = check_apps.map_or(false, |(_, _, _, f)| f);
                    check_apps = Some((prev_stamp, prev_runtimes_stamp, gen, force || prev_force));
                }
                Cmd::CheckInbox(profile) => check_inbox = Some(profile),
            }
        }
        if let Some((prev_stamp, prev_runtimes_stamp, gen, force)) = check_apps {
            let res = scan_apps_if_changed(&prefix, prev_stamp, prev_runtimes_stamp, force);
            if tx.send(FsEvent::AppsChecked { gen, refresh: res }).is_err() {
                return;
            }
        }
        if let Some(profile) = check_inbox {
            let res = read_inbox(&prefix, &profile);
            if tx.send(FsEvent::InboxChecked(res)).is_err() {
                return;
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn asset_files_stamp(prefix: &std::path::Path) -> [Option<(SystemTime, u64)>; 3] {
    let store = prefix.join("device/store");
    let stat = |name: &str| {
        let meta = std::fs::metadata(store.join(name)).ok()?;
        Some((meta.modified().ok()?, meta.len()))
    };
    [
        stat("asset-bindings.json"),
        stat("asset-index.json"),
        stat("asset-rules.json"),
    ]
}

/// Summary of real (non-lock) `inotify` events found in one read buffer.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct InotifyBatch {
    /// An event outside `inbox::runtime_dir()` occurred (or queue overflowed) — rescan apps/assets.
    library: bool,
    /// An inbox-relevant event occurred — refresh inbox state.
    inbox: bool,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
impl InotifyBatch {
    fn merge(&mut self, other: Self) {
        self.library |= other.library;
        self.inbox |= other.inbox;
    }

    fn any(self) -> bool {
        self.library || self.inbox
    }
}

/// Classifies a raw Linux `inotify_event` byte buffer into library vs inbox-runtime updates,
/// ignoring known scanner/store lock files (such as `apps/.lock`, `store/.lock`, and
/// `asset-*.lock` opened writable on every scan) and bare `IN_IGNORED` watch-removal
/// notifications. Directory events (including app IDs ending in `.lock`, e.g. `org.example.lock`)
/// are never discarded.
///
/// Events originating strictly from `inbox_runtime_wd` (`inbox::runtime_dir()`, where live
/// extraction writes `progress.json` and atomic temporary files several times per second) set
/// only `inbox = true` so the watcher refreshes live progress without forcing repeated full
/// library/runtime/service scans.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn classify_inotify_buffer(buf: &[u8], inbox_runtime_wd: Option<i32>) -> InotifyBatch {
    const HDR: usize = 16; // wd (i32) + mask (u32) + cookie (u32) + len (u32)
    #[cfg(target_os = "linux")]
    const _: () = assert!(std::mem::size_of::<libc::inotify_event>() == HDR);
    const IN_IGNORED: u32 = 0x0000_8000;
    const IN_Q_OVERFLOW: u32 = 0x0000_4000;
    const IN_ISDIR: u32 = 0x4000_0000;

    let mut batch = InotifyBatch::default();
    let mut offset = 0usize;
    while offset + HDR <= buf.len() {
        let wd = i32::from_ne_bytes(buf[offset..offset + 4].try_into().unwrap());
        let mask = u32::from_ne_bytes(buf[offset + 4..offset + 8].try_into().unwrap());
        let len = u32::from_ne_bytes(buf[offset + 12..offset + 16].try_into().unwrap()) as usize;
        let name_start = offset + HDR;
        let Some(next) = name_start.checked_add(len) else {
            break;
        };
        if next > buf.len() {
            break;
        }
        offset = next;

        if mask & IN_Q_OVERFLOW != 0 {
            return InotifyBatch { library: true, inbox: true };
        }
        if mask == IN_IGNORED {
            continue;
        }
        let raw_name = &buf[name_start..next];
        let name_end = raw_name.iter().position(|&b| b == 0).unwrap_or(raw_name.len());
        let name = &raw_name[..name_end];
        let is_known_lock = (mask & IN_ISDIR) == 0
            && matches!(
                name,
                b".lock"
                    | b"asset-rules.lock"
                    | b"asset-index.lock"
                    | b"asset-bindings.lock"
                    | b".device-id.lock"
                    | b".account.lock"
                    | b".uids.lock"
                    | b".audio-volumes.lock"
                    | b".lan-key.lock"
                    | b"permissions.lock"
                    | b"confirm.lock"
            );
        if is_known_lock {
            continue;
        }
        if inbox_runtime_wd.is_some_and(|iw| wd == iw) {
            batch.inbox = true;
        } else {
            batch.library = true;
            batch.inbox = true;
        }
    }
    batch
}

#[cfg(target_os = "linux")]
fn linux_loop(
    prefix: PathBuf,
    mut profile: PathBuf,
    mut last_stamp: Option<SystemTime>,
    mut last_runtimes_stamp: Option<SystemTime>,
    queue: Arc<(Mutex<SharedQueue>, Condvar)>,
    wake_fd: libc::c_int,
    tx: mpsc::Sender<FsEvent>,
) {
    use std::collections::HashMap;
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;

    let mut last_assets_stamp = asset_files_stamp(&prefix);

    let inotify_fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    if inotify_fd < 0 || wake_fd < 0 {
        if inotify_fd >= 0 {
            unsafe { libc::close(inotify_fd) };
        }
        // Fallback cleanly to timed single-thread rescans if kernel limits block
        // inotify/eventfd so external installs and inbox changes still appear.
        let (lock, cv) = &*queue;
        let fallback_period = std::time::Duration::from_secs(2);
        loop {
            let (cmds, timed_out) = {
                let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                let mut timed_out = false;
                if guard.cmds.is_empty() {
                    let (g, res) = cv.wait_timeout(guard, fallback_period).unwrap_or_else(|e| e.into_inner());
                    guard = g;
                    timed_out = res.timed_out();
                }
                (std::mem::take(&mut guard.cmds), timed_out)
            };
            let mut check_apps: Option<(Option<SystemTime>, Option<SystemTime>, u64, bool)> = None;
            let mut check_inbox: Option<PathBuf> = None;
            for cmd in cmds {
                match cmd {
                    Cmd::Stop => return,
                    Cmd::SetProfile(p) => profile = p,
                    Cmd::CheckApps { prev_stamp, prev_runtimes_stamp, gen, force } => {
                        let prev_force = check_apps.map_or(false, |(_, _, _, f)| f);
                        check_apps = Some((prev_stamp, prev_runtimes_stamp, gen, force || prev_force));
                    }
                    Cmd::CheckInbox(p) => check_inbox = Some(p),
                }
            }
            if timed_out && check_apps.is_none() {
                check_apps = Some((last_stamp, last_runtimes_stamp, 0, false));
            }
            if timed_out && check_inbox.is_none() {
                check_inbox = Some(profile.clone());
            }
            if let Some((prev, prev_rt, gen, force)) = check_apps {
                let res = scan_apps_if_changed(&prefix, prev, prev_rt, force);
                if let Some(ref r) = res {
                    last_stamp = r.stamp;
                    last_runtimes_stamp = r.runtimes_stamp;
                }
                if tx.send(FsEvent::AppsChecked { gen, refresh: res }).is_err() {
                    return;
                }
            }
            if let Some(p) = check_inbox {
                if tx.send(FsEvent::InboxChecked(read_inbox(&prefix, &p))).is_err() {
                    return;
                }
            }
            if timed_out {
                let next_assets = asset_files_stamp(&prefix);
                if next_assets != last_assets_stamp {
                    last_assets_stamp = next_assets;
                    let (bindings, index) = load_asset_state(&prefix);
                    if tx.send(FsEvent::AssetsChanged { bindings, index }).is_err() {
                        return;
                    }
                }
            }
        }
    }

    const WATCH_MASK: u32 = libc::IN_CREATE
        | libc::IN_DELETE
        | libc::IN_MOVED_TO
        | libc::IN_MOVED_FROM
        | libc::IN_CLOSE_WRITE
        | libc::IN_ATTRIB
        | libc::IN_DELETE_SELF
        | libc::IN_MOVE_SELF;

    let dir_id = |dir: &PathBuf| -> Option<(u64, u64)> {
        let meta = std::fs::metadata(dir).ok()?;
        meta.is_dir().then(|| (meta.dev(), meta.ino()))
    };

    let inbox_run_dir = inbox::runtime_dir(&prefix);
    let register_watches = |watched: &mut HashMap<PathBuf, ((u64, u64), i32)>, profile: &PathBuf| {
        let lib = Library::new(prefix.clone());
        let candidates = [
            prefix.clone(),
            lib.device_dir().to_path_buf(),
            lib.apps_dir(),
            lib.apps_rw_dir(),
            lib.runtimes_dir(),
            lib.device_dir().join("packages"),
            lib.device_dir().join("store"),
            inbox::dir(&prefix),
            inbox_run_dir.clone(),
            profile.clone(),
            profile.join("launcher"),
        ];
        for dir in candidates {
            let Some(id) = dir_id(&dir) else {
                watched.remove(&dir);
                continue;
            };
            if watched.get(&dir).is_some_and(|(cur, _)| *cur == id) {
                continue;
            }
            if let Ok(cpath) = CString::new(dir.as_os_str().as_bytes()) {
                let wd = unsafe { libc::inotify_add_watch(inotify_fd, cpath.as_ptr(), WATCH_MASK) };
                if wd >= 0 {
                    watched.insert(dir, (id, wd));
                }
            }
        }
    };

    let mut watched: HashMap<PathBuf, ((u64, u64), i32)> = HashMap::new();
    register_watches(&mut watched, &profile);

    // Watch `/proc/self/mountinfo` with POLLPRI | POLLERR for zero-scan TF2 hot-plug status updates.
    let mountinfo_fd = {
        let cpath = CString::new("/proc/self/mountinfo").unwrap();
        let fd = unsafe { libc::open(cpath.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
        if fd >= 0 {
            let mut drain = [0u8; 4096];
            unsafe {
                while libc::read(fd, drain.as_mut_ptr().cast(), drain.len()) > 0 {}
            }
        }
        fd
    };
    let close_fds = || {
        unsafe {
            libc::close(inotify_fd);
            if mountinfo_fd >= 0 {
                libc::close(mountinfo_fd);
            }
        }
    };

    let mut ev_buf = [0u8; 4096];
    let mut wake_buf = [0u8; 8];
    let (lock, _) = &*queue;

    loop {
        // First drain any pending commands before blocking in poll(2).
        let cmds = {
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut guard.cmds)
        };
        let mut check_apps: Option<(Option<SystemTime>, Option<SystemTime>, u64, bool)> = None;
        let mut check_inbox: Option<PathBuf> = None;
        for cmd in cmds {
            match cmd {
                Cmd::Stop => {
                    close_fds();
                    return;
                }
                Cmd::SetProfile(p) => {
                    profile = p;
                    register_watches(&mut watched, &profile);
                }
                Cmd::CheckApps { prev_stamp, prev_runtimes_stamp, gen, force } => {
                    let prev_force = check_apps.map_or(false, |(_, _, _, f)| f);
                    check_apps = Some((prev_stamp, prev_runtimes_stamp, gen, force || prev_force));
                }
                Cmd::CheckInbox(p) => check_inbox = Some(p),
            }
        }
        if let Some((prev, prev_rt, gen, force)) = check_apps {
            let res = scan_apps_if_changed(&prefix, prev, prev_rt, force);
            if let Some(ref r) = res {
                last_stamp = r.stamp;
                last_runtimes_stamp = r.runtimes_stamp;
            }
            if tx.send(FsEvent::AppsChecked { gen, refresh: res }).is_err() {
                close_fds();
                return;
            }
        }
        if let Some(p) = check_inbox {
            if !watched.contains_key(&inbox_run_dir) {
                register_watches(&mut watched, &profile);
            }
            if tx.send(FsEvent::InboxChecked(read_inbox(&prefix, &p))).is_err() {
                close_fds();
                return;
            }
        }

        let mut fds = [
            libc::pollfd { fd: inotify_fd, events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: wake_fd, events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: mountinfo_fd, events: libc::POLLPRI | libc::POLLERR, revents: 0 },
        ];
        let nfds = if mountinfo_fd >= 0 { 3 } else { 2 };
        // Sleep indefinitely until an inotify event, mountinfo change, or explicit wake arrives.
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), nfds, -1) };
        if rc <= 0 {
            continue;
        }
        if fds[1].revents & libc::POLLIN != 0 {
            unsafe {
                while libc::read(wake_fd, wake_buf.as_mut_ptr().cast(), wake_buf.len()) > 0 {}
            }
        }
        if mountinfo_fd >= 0 && (fds[2].revents & (libc::POLLPRI | libc::POLLERR) != 0) {
            // Rewind and read mountinfo to reset the kernel event flag; ZERO disk scanning.
            let mut drain = [0u8; 4096];
            unsafe {
                let _ = libc::lseek(mountinfo_fd, 0, libc::SEEK_SET);
                while libc::read(mountinfo_fd, drain.as_mut_ptr().cast(), drain.len()) > 0 {}
            }
            let mounted = MountedVolumes::detect();
            let (bindings, index) = load_asset_state(&prefix);
            if tx.send(FsEvent::MountsChanged { mounted, bindings, index }).is_err() {
                close_fds();
                return;
            }
        }
        if fds[0].revents & libc::POLLIN != 0 {
            // Brief debounce so multi-file atomic installs coalesce into one scan.
            std::thread::sleep(std::time::Duration::from_millis(50));
            let inbox_runtime_wd = watched.get(&inbox_run_dir).map(|(_, wd)| *wd);
            let mut batch = InotifyBatch::default();
            loop {
                let n = unsafe { libc::read(inotify_fd, ev_buf.as_mut_ptr().cast(), ev_buf.len()) };
                if n <= 0 {
                    break;
                }
                batch.merge(classify_inotify_buffer(&ev_buf[..n as usize], inbox_runtime_wd));
            }
            if batch.any() {
                // Re-scan watched set in case directories were created or replaced.
                watched.retain(|d, (id, _)| dir_id(d) == Some(*id));
                register_watches(&mut watched, &profile);
                if batch.library {
                    // Force-scan on real library inotify events so exFAT/FAT32 coarse mtime buckets
                    // (e.g. creating `.install-<pid>` then renaming to `<id>` within the same tick)
                    // never skip picking up a newly installed app.
                    if let Some(refresh) = scan_apps_if_changed(&prefix, last_stamp, last_runtimes_stamp, true) {
                        last_stamp = refresh.stamp;
                        last_runtimes_stamp = refresh.runtimes_stamp;
                        if tx.send(FsEvent::AppsChecked { gen: 0, refresh: Some(refresh) }).is_err() {
                            close_fds();
                            return;
                        }
                    }
                    let next_assets = asset_files_stamp(&prefix);
                    if next_assets != last_assets_stamp {
                        last_assets_stamp = next_assets;
                        let (bindings, index) = load_asset_state(&prefix);
                        if tx.send(FsEvent::AssetsChanged { bindings, index }).is_err() {
                            close_fds();
                            return;
                        }
                    }
                }
                if batch.inbox {
                    if tx.send(FsEvent::InboxChecked(read_inbox(&prefix, &profile))).is_err() {
                        close_fds();
                        return;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_inotify_event(wd: i32, mask: u32, cookie: u32, name: &[u8]) -> Vec<u8> {
        let len = if name.is_empty() {
            0usize
        } else {
            // Include trailing NUL and round up to 4-byte alignment like the Linux kernel.
            (name.len() + 1).div_ceil(4) * 4
        };
        let mut out = Vec::with_capacity(16 + len);
        out.extend_from_slice(&wd.to_ne_bytes());
        out.extend_from_slice(&mask.to_ne_bytes());
        out.extend_from_slice(&cookie.to_ne_bytes());
        out.extend_from_slice(&(len as u32).to_ne_bytes());
        if len > 0 {
            out.extend_from_slice(name);
            out.resize(16 + len, 0);
        }
        out
    }

    #[test]
    fn inotify_filter_ignores_lock_events_and_keeps_app_and_overflow_events() {
        const IN_CREATE: u32 = 0x0000_0100;
        const IN_DELETE: u32 = 0x0000_0200;
        const IN_CLOSE_WRITE: u32 = 0x0000_0008;
        const IN_MOVED_TO: u32 = 0x0000_0080;
        const IN_DELETE_SELF: u32 = 0x0000_0400;
        const IN_Q_OVERFLOW: u32 = 0x0000_4000;
        const IN_IGNORED: u32 = 0x0000_8000;
        const IN_ISDIR: u32 = 0x4000_0000;

        let mut lock_only = Vec::new();
        lock_only.extend(encode_inotify_event(1, IN_CREATE, 0, b".lock"));
        lock_only.extend(encode_inotify_event(1, IN_CLOSE_WRITE, 0, b".lock"));
        lock_only.extend(encode_inotify_event(2, IN_CLOSE_WRITE, 0, b"asset-rules.lock"));
        lock_only.extend(encode_inotify_event(3, IN_IGNORED, 0, b""));
        assert_eq!(classify_inotify_buffer(&lock_only, Some(9)), InotifyBatch::default());

        let mut lock_plus_app = lock_only.clone();
        lock_plus_app.extend(encode_inotify_event(1, IN_MOVED_TO, 7, b"io.gizlet.audiofilus"));
        assert_eq!(
            classify_inotify_buffer(&lock_plus_app, Some(9)),
            InotifyBatch { library: true, inbox: true }
        );

        // Progress updates (including atomic temp files) inside inbox runtime_dir refresh
        // inbox state only and never force a full library scan.
        let mut progress_only = Vec::new();
        progress_only.extend(encode_inotify_event(9, IN_CREATE, 0, b".progress.json.tmp.42"));
        progress_only.extend(encode_inotify_event(9, IN_CLOSE_WRITE, 0, b".progress.json.tmp.42"));
        progress_only.extend(encode_inotify_event(9, IN_MOVED_TO, 11, b"progress.json"));
        assert_eq!(
            classify_inotify_buffer(&progress_only, Some(9)),
            InotifyBatch { library: false, inbox: true }
        );

        // Valid app directories whose ID ends with `.lock` must never be filtered out.
        let lock_named_app_dir = encode_inotify_event(1, IN_DELETE | IN_ISDIR, 0, b"org.example.lock");
        assert!(classify_inotify_buffer(&lock_named_app_dir, Some(9)).library);
        let lock_named_entry = encode_inotify_event(1, IN_MOVED_TO, 0, b"org.example.lock");
        assert!(classify_inotify_buffer(&lock_named_entry, Some(9)).library);

        let overflow = encode_inotify_event(-1, IN_Q_OVERFLOW, 0, b"");
        assert_eq!(
            classify_inotify_buffer(&overflow, Some(9)),
            InotifyBatch { library: true, inbox: true }
        );

        let self_deleted = encode_inotify_event(1, IN_DELETE_SELF, 0, b"");
        assert!(classify_inotify_buffer(&self_deleted, Some(9)).library);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_watcher_settles_after_scan_without_lock_loop() {
        use std::fs;
        use std::time::{Duration, Instant};

        let uniq = format!(
            "gizlet-fswatch-settle-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );
        let root = std::env::temp_dir().join(uniq);
        let prefix = root.join("prefix");
        let profile = prefix.join("profiles/default");
        let lib = Library::new(prefix.clone());
        let apps_dir = lib.apps_dir();
        fs::create_dir_all(&apps_dir).unwrap();
        fs::create_dir_all(profile.join("launcher")).unwrap();
        // Prime initial cache/store directories (just like App::new before spawning FsWatcher)
        // so steady-state scans only touch `.lock`.
        let _ = lib.scan();

        let watcher = FsWatcher::start(prefix.clone(), profile, lib.stamp(), lib.runtimes_stamp());

        // Trigger a forced scan; Library::scan() opens and closes `apps/.lock` writable inside the
        // watched directory. The watcher must emit the requested gen=1 refresh and then settle.
        watcher.force_check_apps(1);
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut saw_gen1 = false;
        while Instant::now() < deadline && !saw_gen1 {
            for ev in watcher.poll() {
                if matches!(ev, FsEvent::AppsChecked { gen: 1, refresh: Some(_) }) {
                    saw_gen1 = true;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(saw_gen1, "expected forced gen=1 AppsChecked");

        // Wait past multiple 50ms debounce cycles: `.lock` close events must NOT re-trigger scans.
        std::thread::sleep(Duration::from_millis(350));
        let spurious: usize = watcher
            .poll()
            .into_iter()
            .filter(|ev| matches!(ev, FsEvent::AppsChecked { .. }))
            .count();
        assert_eq!(spurious, 0, "scanner `.lock` close must not cause a self-sustaining scan loop");

        // Now install a real app directory atomically (staging dir -> rename into apps_dir)
        // and verify inotify picks it up and then settles.
        let staging = root.join("staging-watched");
        fs::create_dir_all(&staging).unwrap();
        let target = gizlet_launcher::apps::device_target();
        let tier = gizlet_launcher::apps::device_tier();
        fs::write(
            staging.join("manifest.json"),
            format!(
                r#"{{"schema":1,"id":"dev.example.watched","name":"Watched","version":"1.0.0","runtime":1,"target":"{target}","tier":"{tier}","entry":"bin/run"}}"#
            ),
        )
        .unwrap();
        fs::rename(&staging, apps_dir.join("dev.example.watched")).unwrap();

        let deadline = Instant::now() + Duration::from_secs(3);
        let mut saw_app = false;
        while Instant::now() < deadline && !saw_app {
            for ev in watcher.poll() {
                if let FsEvent::AppsChecked { refresh: Some(r), .. } = ev {
                    if r.apps.iter().any(|a| a.id() == "dev.example.watched") {
                        saw_app = true;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(saw_app, "expected inotify refresh to pick up newly created app");

        // Drain any single one-shot cache sync event, then verify the watcher completely settles.
        std::thread::sleep(Duration::from_millis(200));
        let _ = watcher.poll();
        std::thread::sleep(Duration::from_millis(350));
        let trailing: usize = watcher
            .poll()
            .into_iter()
            .filter(|ev| matches!(ev, FsEvent::AppsChecked { .. }))
            .count();
        assert_eq!(trailing, 0, "watcher must settle after picking up external app install");

        drop(watcher);
        let _ = fs::remove_dir_all(&root);
    }
}
