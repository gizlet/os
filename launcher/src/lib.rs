//! What the Launcher, its command line and its services share.
//!
//! The modules are in layers. A module uses only its own layer and the ones listed before it, so
//! what the whole system stands on never depends on one feature. When something needs a part of a
//! later layer, move that part down (as [`cast_status`] is out of [`cast`]) or take it as an
//! argument (as [`profiles::Profiles::prepare_switch`] does).

// The base: paths, names, users, profiles, settings, processes, the network and gizlet.io's sites.
pub mod accounts;
pub mod bootfs;
#[cfg(unix)]
pub mod dbus;
mod desktop_userns;
pub mod http;
pub mod image_size;
pub mod machine;
pub mod manual_time;
pub mod mdns;
pub mod mirror_ip;
pub mod names;
pub mod network;
pub mod ownership;
pub mod parental;
pub mod paths;
pub mod platforms;
pub mod process;
pub mod profiles;
mod region_timezones;
pub mod relay_status;
pub mod rir_geoip;
pub mod settings;
pub mod sites;
pub mod stun;
#[cfg(test)]
mod testing;
pub mod units;
pub mod version;

// The hardware: sound, display, input, radios, power.
pub mod audio_tuning;
pub mod audio_volume;
#[cfg(unix)]
pub mod awake;
pub mod backlight;
pub mod bluetooth;
pub mod cast_status;
pub mod device_levels;
pub mod drm_reset;
pub mod freq;
pub mod gpu_driver;
pub mod input_resolve;
pub mod lan;
pub mod mixer;
pub mod osd;
pub mod pipewire;
pub mod rgb_leds;
pub mod usb;
pub mod usb_audio;
pub mod virtual_input;
#[cfg(all(target_os = "linux", feature = "gizlet-os"))]
pub mod volume_keys;
pub mod wifi_power_save;
pub mod zram;

// gizlet.io: requests to it, and the account the handheld is signed in to.
pub mod account;
pub mod gizlet_io;
pub mod wifi_access;

// Packages and files: apps, services, the Store, updates, games and their assets.
pub mod apps;
#[cfg(unix)]
pub mod downloads;
#[cfg(unix)]
pub mod files;
pub mod inbox;
pub mod layout;
pub mod local_assets;
pub mod ota;
pub mod permissions;
pub mod rom_catalog;
pub mod services;
pub mod storage_v2;
pub mod store;
pub mod store_jobs;
#[cfg(unix)]
pub mod zip;

// Features. None uses another, but for the pairs `bt_remote` and `inputd`, `compatibility` and
// `diagnostics`, `usb_relay` and `usb_gamepad`.
pub mod ai;
pub mod bt_remote;
pub mod cast;
pub mod compatibility;
pub mod diagnostics;
pub mod inputd;
pub mod print;
pub mod usb_gamepad;
#[cfg(unix)]
pub mod usb_relay;

// What runs on the screen, and what the running program may ask for.
pub mod broker;
pub mod confirm;
pub mod handoff;
pub mod hold_select;
#[cfg(unix)]
pub mod host_broker;
pub mod launch;
mod supervise;
#[cfg(unix)]
pub mod system_ui;
pub mod uinput_broker;

// Wi-Fi Access.
pub mod remote;

// The command line, and what only the Launcher's interface needs.
pub mod cli;
pub mod custom_audio;
pub mod splash;

/// Fsyncs a directory so renames, creations and removals inside it survive power loss
/// without stalling the entire filesystem via global `libc::sync()`.
pub fn sync_dir(dir: &std::path::Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        match std::fs::File::open(dir) {
            Ok(d) => match d.sync_all() {
                Ok(()) => Ok(()),
                // Some virtual/read-only/FAT mounts reject fsync on directory fds with EINVAL/EROFS/EBADF.
                Err(e) if matches!(e.raw_os_error(), Some(libc::EINVAL | libc::EROFS | libc::EBADF)) => Ok(()),
                Err(e) => Err(e),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

/// Fsyncs the parent directory of `path`.
pub fn sync_parent_dir(path: &std::path::Path) -> std::io::Result<()> {
    match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => sync_dir(dir),
        _ => Ok(()),
    }
}

/// Fsyncs a single file at `path`, if it exists.
pub fn sync_file(path: &std::path::Path) -> std::io::Result<()> {
    match std::fs::File::open(path) {
        Ok(file) => file.sync_all(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// [`write_atomic`] for a file every program reads whatever user it runs
/// as, such as the ALSA configuration in `/run`: 0644 whatever the umask.
/// Unchanged content is not written again, but still gets that mode.
pub fn write_readable(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    accounts::create_traversable_parents(path)?;
    if std::fs::read(path).ok().as_deref() != Some(bytes) {
        write_atomic(path, bytes)?;
    }
    accounts::set_mode(path, 0o644)
}

/// Atomically writes `bytes` to `path` via a unique sibling temp file,
/// `file.sync_all()`, atomic `rename`, and parent-directory `fsync`.
pub fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::{fs, io::Write};

    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    if let Some(dir) = path.parent() {
        if !dir.as_os_str().is_empty() {
            fs::create_dir_all(dir)?;
        }
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let name = path
        .file_name()
        .map(|n| format!(".{}.{}.{}.tmp", n.to_string_lossy(), std::process::id(), seq))
        .unwrap_or_else(|| format!(".{}.{}.tmp", std::process::id(), seq));
    let tmp = path.with_file_name(name);
    let write_res = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    sync_parent_dir(path)
}

enum BgWriteOp {
    Atomic { path: std::path::PathBuf, bytes: Vec<u8> },
    Custom(Box<dyn FnOnce() -> std::io::Result<()> + Send>),
}

struct BgWriterState {
    queue: std::collections::VecDeque<BgWriteOp>,
    in_flight: bool,
    stop: bool,
}

/// Single ordered background writer for lightweight preference files.
/// Coalesces repeated writes to the same path while preserving order across
/// different files, performs atomic `write + fsync + rename + dir-fsync` off
/// the UI thread, reports failures back via [`poll_errors`], and flushes
/// pending writes on [`Drop`].
pub struct BgWriter {
    state: std::sync::Arc<(std::sync::Mutex<BgWriterState>, std::sync::Condvar)>,
    errors: std::sync::Mutex<std::sync::mpsc::Receiver<String>>,
    worker: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl BgWriter {
    pub fn start() -> Self {
        let state = std::sync::Arc::new((
            std::sync::Mutex::new(BgWriterState {
                queue: std::collections::VecDeque::new(),
                in_flight: false,
                stop: false,
            }),
            std::sync::Condvar::new(),
        ));
        let (err_tx, err_rx) = std::sync::mpsc::channel();
        let worker_state = std::sync::Arc::clone(&state);
        let handle = std::thread::Builder::new()
            .name("bg-writer".into())
            .spawn(move || Self::run(worker_state, err_tx))
            .ok();
        Self {
            state,
            errors: std::sync::Mutex::new(err_rx),
            worker: std::sync::Mutex::new(handle),
        }
    }

    fn run(
        state: std::sync::Arc<(std::sync::Mutex<BgWriterState>, std::sync::Condvar)>,
        err_tx: std::sync::mpsc::Sender<String>,
    ) {
        let (lock, cv) = &*state;
        loop {
            let op = {
                let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                while guard.queue.is_empty() && !guard.stop {
                    guard = cv.wait(guard).unwrap_or_else(|e| e.into_inner());
                }
                match guard.queue.pop_front() {
                    Some(op) => {
                        guard.in_flight = true;
                        op
                    }
                    None if guard.stop => return,
                    None => continue,
                }
            };
            let result = match op {
                BgWriteOp::Atomic { path, bytes } => write_atomic(&path, &bytes),
                BgWriteOp::Custom(f) => f(),
            };
            if let Err(err) = result {
                let _ = err_tx.send(err.to_string());
            }
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.in_flight = false;
            if guard.queue.is_empty() {
                cv.notify_all();
            }
        }
    }

    /// Enqueues an atomic write to `path`, replacing any not-yet-started write
    /// to the same `path` (after the last custom barrier) so rapid toggles
    /// coalesce to one disk write without violating ordering.
    pub fn write_atomic(&self, path: std::path::PathBuf, bytes: Vec<u8>) {
        if self.worker.lock().unwrap_or_else(|e| e.into_inner()).is_none() {
            let _ = write_atomic(&path, &bytes);
            return;
        }
        let (lock, cv) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let tail_start = guard
            .queue
            .iter()
            .rposition(|op| matches!(op, BgWriteOp::Custom(_)))
            .map_or(0, |i| i + 1);
        if let Some(BgWriteOp::Atomic { bytes: existing, .. }) = guard
            .queue
            .iter_mut()
            .skip(tail_start)
            .find(|op| matches!(op, BgWriteOp::Atomic { path: p, .. } if p == &path))
        {
            *existing = bytes;
        } else {
            guard.queue.push_back(BgWriteOp::Atomic { path, bytes });
        }
        cv.notify_one();
    }

    /// Enqueues a custom off-thread persistence job (e.g. lock-protected writes).
    pub fn run_job(&self, job: impl FnOnce() -> std::io::Result<()> + Send + 'static) {
        if self.worker.lock().unwrap_or_else(|e| e.into_inner()).is_none() {
            let _ = job();
            return;
        }
        let (lock, cv) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.queue.push_back(BgWriteOp::Custom(Box::new(job)));
        cv.notify_one();
    }

    /// Drains any background write errors recorded since the last poll.
    pub fn poll_errors(&self) -> Vec<String> {
        let guard = self.errors.lock().unwrap_or_else(|e| e.into_inner());
        guard.try_iter().collect()
    }

    /// Blocks until all queued writes have completed.
    pub fn flush(&self) {
        let (lock, cv) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        while guard.in_flight || !guard.queue.is_empty() {
            guard = cv.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
    }
}

impl Default for BgWriter {
    fn default() -> Self {
        Self::start()
    }
}

impl Drop for BgWriter {
    fn drop(&mut self) {
        {
            let (lock, cv) = &*self.state;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.stop = true;
            cv.notify_all();
        }
        if let Some(handle) = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod bg_writer_tests {
    use super::*;

    #[test]
    fn coalesces_repeated_writes_preserves_order_and_flushes_on_drop() {
        let dir = std::env::temp_dir().join(format!("gizlet-bg-writer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let a = dir.join("a.ini");
        let b = dir.join("b.ini");
        {
            let writer = BgWriter::start();
            for i in 0..20 {
                writer.write_atomic(a.clone(), format!("v={i}\n").into_bytes());
            }
            writer.write_atomic(b.clone(), b"ok=true\n".to_vec());
            writer.flush();
            assert!(writer.poll_errors().is_empty());
        }
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "v=19\n");
        assert_eq!(std::fs::read_to_string(&b).unwrap(), "ok=true\n");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
