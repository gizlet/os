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
    /// NEVER triggers any disk scanning — only refreshes cached online/offline slot state.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    MountsChanged,
    /// Emitted on Linux when `device/store/asset-{bindings,index,rules}.json` changes
    /// externally (e.g. via CLI `gizlet assets scan/bind/unbind` or background scan worker).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    AssetsChanged,
}

enum Cmd {
    CheckApps {
        prev_stamp: Option<SystemTime>,
        prev_runtimes_stamp: Option<SystemTime>,
        gen: u64,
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
        self.send(Cmd::CheckApps { prev_stamp, prev_runtimes_stamp, gen });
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

fn scan_apps_if_changed(
    prefix: &PathBuf,
    prev_stamp: Option<SystemTime>,
    prev_runtimes_stamp: Option<SystemTime>,
) -> Option<AppsRefresh> {
    let library = Library::new(prefix.clone());
    let stamp = library.stamp();
    let runtimes_stamp = library.runtimes_stamp();
    if stamp == prev_stamp && runtimes_stamp == prev_runtimes_stamp {
        return None;
    }
    let apps = library.scan();
    let runtimes = library.scan_runtimes();
    let origins = gizlet_launcher::store::Store::new(&library).all_origins(&library);
    Some(AppsRefresh { stamp, runtimes_stamp, apps, runtimes, origins })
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
        let mut check_apps: Option<(Option<SystemTime>, Option<SystemTime>, u64)> = None;
        let mut check_inbox: Option<PathBuf> = None;
        for cmd in cmds {
            match cmd {
                Cmd::Stop => return,
                Cmd::SetProfile(_) => {}
                Cmd::CheckApps { prev_stamp, prev_runtimes_stamp, gen } => check_apps = Some((prev_stamp, prev_runtimes_stamp, gen)),
                Cmd::CheckInbox(profile) => check_inbox = Some(profile),
            }
        }
        if let Some((prev_stamp, prev_runtimes_stamp, gen)) = check_apps {
            let res = scan_apps_if_changed(&prefix, prev_stamp, prev_runtimes_stamp);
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
            let mut check_apps: Option<(Option<SystemTime>, Option<SystemTime>, u64)> = None;
            let mut check_inbox: Option<PathBuf> = None;
            for cmd in cmds {
                match cmd {
                    Cmd::Stop => return,
                    Cmd::SetProfile(p) => profile = p,
                    Cmd::CheckApps { prev_stamp, prev_runtimes_stamp, gen } => check_apps = Some((prev_stamp, prev_runtimes_stamp, gen)),
                    Cmd::CheckInbox(p) => check_inbox = Some(p),
                }
            }
            if timed_out && check_apps.is_none() {
                check_apps = Some((last_stamp, last_runtimes_stamp, 0));
            }
            if timed_out && check_inbox.is_none() {
                check_inbox = Some(profile.clone());
            }
            if let Some((prev, prev_rt, gen)) = check_apps {
                let res = scan_apps_if_changed(&prefix, prev, prev_rt);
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
                    if tx.send(FsEvent::AssetsChanged).is_err() {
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

    let register_watches = |watched: &mut HashMap<PathBuf, (u64, u64)>, profile: &PathBuf| {
        let lib = Library::new(prefix.clone());
        let candidates = [
            prefix.clone(),
            lib.device_dir().to_path_buf(),
            lib.apps_dir(),
            lib.runtimes_dir(),
            lib.device_dir().join("packages"),
            lib.device_dir().join("store"),
            inbox::dir(&prefix),
            inbox::runtime_dir(&prefix),
            profile.clone(),
            profile.join("launcher"),
        ];
        for dir in candidates {
            let Some(id) = dir_id(&dir) else {
                watched.remove(&dir);
                continue;
            };
            if watched.get(&dir) == Some(&id) {
                continue;
            }
            if let Ok(cpath) = CString::new(dir.as_os_str().as_bytes()) {
                let wd = unsafe { libc::inotify_add_watch(inotify_fd, cpath.as_ptr(), WATCH_MASK) };
                if wd >= 0 {
                    watched.insert(dir, id);
                }
            }
        }
    };

    let mut watched: HashMap<PathBuf, (u64, u64)> = HashMap::new();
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
        let mut check_apps: Option<(Option<SystemTime>, Option<SystemTime>, u64)> = None;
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
                Cmd::CheckApps { prev_stamp, prev_runtimes_stamp, gen } => check_apps = Some((prev_stamp, prev_runtimes_stamp, gen)),
                Cmd::CheckInbox(p) => check_inbox = Some(p),
            }
        }
        if let Some((prev, prev_rt, gen)) = check_apps {
            let res = scan_apps_if_changed(&prefix, prev, prev_rt);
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
            if tx.send(FsEvent::MountsChanged).is_err() {
                close_fds();
                return;
            }
        }
        if fds[0].revents & libc::POLLIN != 0 {
            // Brief debounce so multi-file atomic installs coalesce into one scan.
            std::thread::sleep(std::time::Duration::from_millis(50));
            let mut got_fs_event = false;
            unsafe {
                while libc::read(inotify_fd, ev_buf.as_mut_ptr().cast(), ev_buf.len()) > 0 {
                    got_fs_event = true;
                }
            }
            if got_fs_event {
                // Re-scan watched set in case directories were created or replaced.
                watched.retain(|d, id| dir_id(d) == Some(*id));
                register_watches(&mut watched, &profile);
                if let Some(refresh) = scan_apps_if_changed(&prefix, last_stamp, last_runtimes_stamp) {
                    last_stamp = refresh.stamp;
                    last_runtimes_stamp = refresh.runtimes_stamp;
                    if tx.send(FsEvent::AppsChecked { gen: 0, refresh: Some(refresh) }).is_err() {
                        close_fds();
                        return;
                    }
                }
                if tx.send(FsEvent::InboxChecked(read_inbox(&prefix, &profile))).is_err() {
                    close_fds();
                    return;
                }
                let next_assets = asset_files_stamp(&prefix);
                if next_assets != last_assets_stamp {
                    last_assets_stamp = next_assets;
                    if tx.send(FsEvent::AssetsChanged).is_err() {
                        close_fds();
                        return;
                    }
                }
            }
        }
    }
}
