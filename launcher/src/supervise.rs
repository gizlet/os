//! Runs an app and ends it when the player asks to go back to the launcher,
//! whether or not the app has a way out of its own: pressing Home (the R36S's
//! FN key). Select and Start are left to the app.
//!
//! Every input device is read for Home presses. If an app grabs a device,
//! Home can still be detected while held via the device's key state. The app
//! gets SIGTERM, then SIGKILL if it is still there three seconds later. Apps
//! that save progress should do so on SIGTERM.

use std::io;
#[cfg(target_os = "linux")]
use std::{
    fs::{self, File},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::PathBuf,
    sync::atomic::{AtomicU32, Ordering},
};
use std::process::{Child, Command, ExitStatus};
use std::time::{Duration, Instant};

const KILL_AFTER: Duration = Duration::from_secs(3);
const INPUT_WAIT: Duration = Duration::from_millis(20);
/// `BTN_MODE`, the R36S's FN key and a gamepad's Guide button.
const HOME: u16 = 0x13c;
/// `KEY_HOMEPAGE`, emitted by Xbox BLE and some standard BLE gamepads as Guide.
const HOMEPAGE: u16 = 172;
const KEY_A: u16 = 30;
const BTN_SOUTH: u16 = 0x130;
const BTN_THUMBR: u16 = 0x13e;
const BTN_DPAD_UP: u16 = 0x220;
const BTN_DPAD_RIGHT: u16 = 0x223;

#[cfg(target_os = "linux")]
const FOREGROUND_LOCK: &str = "GIZLET_SUPERVISOR_LOCK";

#[cfg(target_os = "linux")]
struct Foreground {
    file: File,
    path: PathBuf,
    _parent: Option<File>,
}

#[cfg(target_os = "linux")]
impl Foreground {
    fn new(cmd: &mut Command) -> io::Result<Self> {
        static SEQUENCE: AtomicU32 = AtomicU32::new(0);
        let parent = if let Some(path) = std::env::var_os(FOREGROUND_LOCK) {
            let file = File::options().write(true).open(path)?;
            Self::write_lock(&file, libc::F_OFD_SETLK)?;
            Some(file)
        } else {
            None
        };
        let path = std::env::temp_dir().join(format!(
            "gizlet-foreground-{}-{}",
            std::process::id(), SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let file = File::options().read(true).write(true).create_new(true).mode(0o600).open(&path)?;
        cmd.env(FOREGROUND_LOCK, &path);
        Ok(Self { file, path, _parent: parent })
    }

    fn write_lock(file: &File, operation: libc::c_int) -> io::Result<libc::flock> {
        let mut lock: libc::flock = unsafe { std::mem::zeroed() };
        lock.l_type = libc::F_WRLCK as _;
        lock.l_whence = libc::SEEK_SET as _;
        if unsafe { libc::fcntl(file.as_raw_fd(), operation, &mut lock) } == -1 {
            Err(io::Error::last_os_error())
        } else {
            Ok(lock)
        }
    }

    fn nested(&self) -> bool {
        Self::write_lock(&self.file, libc::F_OFD_GETLK)
            .is_ok_and(|lock| libc::c_int::from(lock.l_type) != libc::F_UNLCK)
    }
}

#[cfg(target_os = "linux")]
impl Drop for Foreground {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// What Home did since the last look, across every device.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Home {
    /// A device reported a press.
    pub pressed: bool,
    /// It is down now.
    pub down: bool,
}

/// Decides when to end the app from what Home did.
#[derive(Default)]
pub struct Exit {
    /// Set once Home has been seen up, so a Home already down when the app
    /// started does not end it.
    armed: bool,
}

impl Exit {
    /// True once Home is pressed.
    pub fn update(&mut self, home: Home) -> bool {
        let press = home.pressed || (self.armed && home.down);
        self.armed |= !home.down;
        press
    }

    #[cfg(target_os = "linux")]
    fn defer(&mut self, home: Home) {
        self.armed = !home.down;
    }
}

#[cfg(target_os = "linux")]
struct PidFd(libc::c_int);

#[cfg(target_os = "linux")]
impl PidFd {
    fn open(pid: u32) -> Option<Self> {
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0 as libc::c_uint) };
        (fd >= 0).then(|| Self(fd as libc::c_int))
    }
}

#[cfg(target_os = "linux")]
impl Drop for PidFd {
    fn drop(&mut self) {
        if self.0 >= 0 {
            unsafe { libc::close(self.0) };
        }
    }
}

/// Runs `cmd` until it exits, ending it when the player asks.
///
/// The app gets a process group of its own, in the terminal's foreground,
/// so ending it reaches every program it started, as when its entry is a
/// script such as `game & wait`. Once the entry exits, whatever is left of
/// its group is ended too, so nothing keeps the display or the app's lock.
pub fn run(cmd: &mut Command) -> io::Result<ExitStatus> {
    // Whatever happens, even a spawn that fails after the child took the
    // terminal, this process's group gets it back.
    #[cfg(target_os = "linux")]
    let foreground = Foreground::new(cmd)?;
    let _terminal = Terminal;
    let mut pad = pad::Pad::open();
    let mut exit = Exit { armed: !pad.wait(Duration::ZERO, None).down };
    let mut child = spawn(cmd)?;
    #[cfg(target_os = "linux")]
    let pidfd = PidFd::open(child.id());
    #[cfg(target_os = "linux")]
    let exit_fd = pidfd.as_ref().map(|p| p.0);
    #[cfg(not(target_os = "linux"))]
    let exit_fd: Option<i32> = None;
    let mut termed: Option<Instant> = None;
    #[cfg(target_os = "linux")]
    let mut nested = false;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        let home = pad.wait(INPUT_WAIT, exit_fd);
        if let Some(status) = child.try_wait()? {
            break status;
        }
        #[cfg(target_os = "linux")]
        {
            let was_nested = nested;
            nested = foreground.nested();
            if termed.is_none() && (was_nested || nested) {
                exit.defer(home);
                continue;
            }
        }
        let now = Instant::now();
        match termed {
            None if exit.update(home) => {
                eprintln!("gizlet: Fn pressed, ending the foreground program");
                signal_group(&child, Signal::Term);
                termed = Some(now);
            }
            Some(t) if now - t >= KILL_AFTER => {
                signal_group(&child, Signal::Kill);
                break child.wait()?;
            }
            _ => {}
        }
    };
    end_group(&child, termed);
    Ok(status)
}

/// Gives the terminal back to this process's group when dropped.
struct Terminal;

impl Drop for Terminal {
    fn drop(&mut self) {
        take_terminal();
    }
}

#[derive(Clone, Copy)]
enum Signal {
    Term,
    Kill,
}

/// Starts `cmd` as the leader of a new process group.
fn spawn(cmd: &mut Command) -> io::Result<Child> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // In the child, before exec: a group of its own, made the terminal's
        // foreground group so the app can still change the terminal's modes.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setpgid(0, 0) != 0 {
                    return Err(io::Error::last_os_error());
                }
                if libc::isatty(0) == 1 {
                    let old = libc::signal(libc::SIGTTOU, libc::SIG_IGN);
                    libc::tcsetpgrp(0, libc::getpid());
                    libc::signal(libc::SIGTTOU, old);
                }
                Ok(())
            });
        }
    }
    cmd.spawn()
}

/// Sends a signal to the app's whole group; false when nothing is left in it.
fn signal_group(child: &Child, signal: Signal) -> bool {
    #[cfg(unix)]
    {
        let sig = match signal {
            Signal::Term => libc::SIGTERM,
            Signal::Kill => libc::SIGKILL,
        };
        unsafe { libc::kill(-(child.id() as i32), sig) == 0 }
    }
    #[cfg(not(unix))]
    {
        let _ = (child, signal);
        false
    }
}

/// After the entry exits: ends what is left of its group, with SIGTERM, then
/// SIGKILL once `KILL_AFTER` has passed since the first SIGTERM. Checks liveness
/// immediately and backs off 5 → 10 → 20 ms to return to the Launcher fast.
fn end_group(child: &Child, termed: Option<Instant>) {
    if !signal_group(child, Signal::Term) {
        return;
    }
    if !alive(child) {
        return;
    }
    let deadline = termed.unwrap_or_else(Instant::now) + KILL_AFTER;
    let mut backoff_ms: u64 = 5;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(backoff_ms));
        if !alive(child) {
            return;
        }
        backoff_ms = (backoff_ms * 2).min(20);
    }
    signal_group(child, Signal::Kill);
}

fn alive(child: &Child) -> bool {
    #[cfg(unix)]
    unsafe {
        libc::kill(-(child.id() as i32), 0) == 0
    }
    #[cfg(not(unix))]
    {
        let _ = child;
        false
    }
}

/// Makes this process's group the terminal's foreground again.
fn take_terminal() {
    #[cfg(unix)]
    unsafe {
        if libc::isatty(0) == 1 {
            let old = libc::signal(libc::SIGTTOU, libc::SIG_IGN);
            libc::tcsetpgrp(0, libc::getpgrp());
            libc::signal(libc::SIGTTOU, old);
        }
    }
}

fn bit_set(bits: &[u8], code: u16) -> bool {
    let idx = code as usize;
    bits.get(idx / 8).is_some_and(|b| b & (1 << (idx % 8)) != 0)
}

/// Whether an input device's `EV_KEY` capability bitmap represents a gamepad
/// (has gamepad face/D-pad buttons and lacks alphabetic `KEY_A`).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn is_gamepad_evbit(cap_bits: &[u8]) -> bool {
    !bit_set(cap_bits, KEY_A)
        && ((BTN_SOUTH..=BTN_THUMBR).any(|b| bit_set(cap_bits, b))
            || (BTN_DPAD_UP..=BTN_DPAD_RIGHT).any(|b| bit_set(cap_bits, b)))
}

/// Whether Home is down in an `EVIOCGKEY` bitmap: one bit per key code.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn home_in_keys(bits: &[u8], homepage_is_home: bool) -> bool {
    bit_set(bits, HOME) || (homepage_is_home && bit_set(bits, HOMEPAGE))
}

/// Whether an input event is a Home press; key repeats and releases are not.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn presses_home(kind: u16, code: u16, value: i32, homepage_is_home: bool) -> bool {
    const EV_KEY: u16 = 1;
    kind == EV_KEY && value == 1 && (code == HOME || (homepage_is_home && code == HOMEPAGE))
}

#[cfg(target_os = "linux")]
mod pad {
    //! `/dev/input/event*` devices capable of reporting `BTN_MODE` (Home), read
    //! for Home presses and asked which buttons they hold down (`EVIOCGKEY`).
    //! `/dev/input` directory `(mtime, ino)` is cached so gameplay incurs zero
    //! periodic directory scans or unrelated `event*` opens; hotplug events
    //! bump `/dev/input`'s mtime and trigger an immediate targeted rescan.
    use super::Home;
    use std::collections::{HashMap, HashSet};
    use std::fs::{File, OpenOptions};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::path::PathBuf;
    use std::time::{Duration, Instant, SystemTime};

    const KEY_BYTES: usize = 0x300 / 8;
    /// `EVIOCGKEY(len)`: `_IOC(_IOC_READ, 'E', 0x18, len)`.
    const EVIOCGKEY: libc::c_ulong = (2 << 30) | ((KEY_BYTES as libc::c_ulong) << 16) | (0x45 << 8) | 0x18;
    /// `EVIOCGBIT(EV_KEY, len)`: `_IOC(_IOC_READ, 'E', 0x20 + 1, len)`.
    const EVIOCGBIT_KEY: libc::c_ulong = (2 << 30) | ((KEY_BYTES as libc::c_ulong) << 16) | (0x45 << 8) | 0x21;

    fn dir_stamp() -> Option<(SystemTime, u64)> {
        let meta = std::fs::metadata("/dev/input").ok()?;
        Some((meta.modified().ok()?, meta.ino()))
    }

    /// Returns `Some(homepage_is_home)` for input nodes able to emit Home
    /// (`BTN_MODE`, or `KEY_HOMEPAGE` when `EV_KEY` capabilities look like a gamepad).
    fn home_device_caps(fd: libc::c_int) -> Option<bool> {
        let mut bits = [0u8; KEY_BYTES];
        let rc = unsafe { libc::ioctl(fd, EVIOCGBIT_KEY as _, bits.as_mut_ptr()) };
        if rc < 0 {
            return None;
        }
        let homepage_is_home = super::is_gamepad_evbit(&bits);
        super::home_in_keys(&bits, homepage_is_home).then_some(homepage_is_home)
    }

    #[derive(Default)]
    pub struct Pad {
        devices: HashMap<PathBuf, (File, bool)>,
        ignored: HashSet<PathBuf>,
        dir_stamp: Option<(SystemTime, u64)>,
        scanned: Option<Instant>,
    }

    impl Pad {
        pub fn open() -> Pad {
            let mut pad = Pad::default();
            pad.scan(true);
            pad
        }

        fn scan(&mut self, force: bool) {
            self.scanned = Some(Instant::now());
            let stamp = dir_stamp();
            if !force && stamp.is_some() && stamp == self.dir_stamp {
                return;
            }
            self.dir_stamp = stamp;
            self.ignored.clear();
            self.devices.retain(|path, _| path.exists());
            let Ok(dir) = std::fs::read_dir("/dev/input") else { return };
            for e in dir.flatten() {
                let path = e.path();
                if !e.file_name().to_string_lossy().starts_with("event")
                    || self.devices.contains_key(&path)
                    || self.ignored.contains(&path)
                {
                    continue;
                }
                if let Ok(file) = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(&path) {
                    if let Some(homepage_is_home) = home_device_caps(file.as_raw_fd()) {
                        self.devices.insert(path, (file, homepage_is_home));
                    } else {
                        self.ignored.insert(path);
                    }
                }
            }
        }

        /// Waits up to `timeout` for input or child exit (`exit_fd`), then
        /// returns what Home did on any Home-capable device.
        pub fn wait(&mut self, timeout: Duration, exit_fd: Option<libc::c_int>) -> Home {
            let mut fds: Vec<libc::pollfd> = Vec::with_capacity(self.devices.len() + usize::from(exit_fd.is_some()));
            for (f, _) in self.devices.values() {
                fds.push(libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLIN, revents: 0 });
            }
            if let Some(pfd) = exit_fd {
                fds.push(libc::pollfd { fd: pfd, events: libc::POLLIN, revents: 0 });
            }
            if fds.is_empty() {
                if !timeout.is_zero() {
                    std::thread::sleep(timeout);
                }
            } else {
                unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout.as_millis() as libc::c_int) };
            }
            if self.scanned.is_none_or(|t| t.elapsed() >= Duration::from_secs(2)) {
                self.scan(false);
            }
            let mut home = Home::default();
            let mut gone = Vec::new();
            for (path, (file, homepage_is_home)) in &self.devices {
                let fd = file.as_raw_fd();
                match pressed(fd, *homepage_is_home) {
                    Some(pressed) => home.pressed |= pressed,
                    None => {
                        gone.push(path.clone());
                        continue;
                    }
                }
                let mut bits = [0u8; KEY_BYTES];
                if unsafe { libc::ioctl(fd, EVIOCGKEY as _, bits.as_mut_ptr()) } < 0 {
                    gone.push(path.clone());
                    continue;
                }
                home.down |= super::home_in_keys(&bits, *homepage_is_home);
            }
            if !gone.is_empty() {
                self.dir_stamp = None;
                for path in gone {
                    self.devices.remove(&path);
                }
            }
            home
        }
    }

    /// Reads every waiting event from `fd`: whether one was a Home press, or
    /// None once the device is gone.
    fn pressed(fd: libc::c_int, homepage_is_home: bool) -> Option<bool> {
        const N: usize = 64;
        let size = std::mem::size_of::<libc::input_event>();
        let mut events: [libc::input_event; N] = unsafe { std::mem::zeroed() };
        let mut press = false;
        loop {
            let bytes = unsafe { libc::read(fd, events.as_mut_ptr().cast(), size * N) };
            if bytes < 0 {
                let err = std::io::Error::last_os_error().raw_os_error();
                return (err == Some(libc::EAGAIN) || err == Some(libc::EINTR)).then_some(press);
            }
            let count = bytes as usize / size;
            press |= events[..count]
                .iter()
                .any(|event| super::presses_home(event.type_, event.code, event.value, homepage_is_home));
            if count < N {
                return Some(press);
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod pad {
    //! Elsewhere the app runs in its own window and closes as any other.
    use super::Home;
    use std::time::Duration;

    pub struct Pad;

    impl Pad {
        pub fn open() -> Pad {
            Pad
        }

        pub fn wait(&mut self, timeout: Duration, _exit_fd: Option<i32>) -> Home {
            if !timeout.is_zero() {
                std::thread::sleep(timeout);
            }
            Home::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_home_press_ends_the_app() {
        let up = Home::default();
        let down = Home { down: true, ..Home::default() };
        let tap = Home { pressed: true, ..Home::default() };

        // A tap between two looks still counts.
        let mut exit = Exit::default();
        assert!(!exit.update(up));
        assert!(exit.update(tap));

        // Seen down, as on a grabbed device.
        let mut exit = Exit::default();
        assert!(!exit.update(up));
        assert!(exit.update(down));

        // Home already down at the start counts only once let go.
        let mut exit = Exit::default();
        assert!(!exit.update(down));
        assert!(!exit.update(down));
        assert!(!exit.update(up));
        assert!(exit.update(down));
    }

    #[test]
    fn only_home_presses_count() {
        assert!(presses_home(1, 0x13c, 1, false));
        assert!(!presses_home(1, 0x13c, 0, false), "a release");
        assert!(!presses_home(1, 0x13c, 2, false), "a key repeat");
        assert!(!presses_home(1, 0x13a, 1, false), "Select");
        assert!(!presses_home(1, 0x13b, 1, false), "Start");
        assert!(!presses_home(3, 0x13c, 1, false), "an axis");

        // Xbox BLE gamepad reports KEY_HOMEPAGE (172) for Guide; keyboard KEY_HOMEPAGE is ignored.
        assert!(!presses_home(1, HOMEPAGE, 1, false));
        assert!(presses_home(1, HOMEPAGE, 1, true));
        assert!(!presses_home(1, HOMEPAGE, 0, true));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_inner_run_owns_fn_until_it_releases_the_foreground() {
        let mut command = Command::new("true");
        let foreground = Foreground::new(&mut command).unwrap();
        let inner = File::options().write(true).open(&foreground.path).unwrap();
        assert!(!foreground.nested());
        Foreground::write_lock(&inner, libc::F_OFD_SETLK).unwrap();
        assert!(foreground.nested());
        let mut outer_exit = Exit::default();
        outer_exit.defer(Home { pressed: true, down: true });
        drop(inner);
        assert!(!foreground.nested());
        let held = Home { pressed: false, down: true };
        outer_exit.defer(held);
        assert!(!outer_exit.update(held));
        assert!(!outer_exit.update(Home::default()));
        assert!(outer_exit.update(Home { pressed: true, down: true }));
    }

    /// Run in a process of its own, on a pseudo-terminal it controls (see
    /// `failed_spawn_gives_the_terminal_back`): an app that cannot start must
    /// not leave the terminal to its dead process group.
    #[cfg(unix)]
    #[test]
    fn pty_child_failed_spawn() {
        if std::env::var_os("GIZLET_PTY_CHILD").is_none() {
            return;
        }
        let err = run(&mut Command::new("/nonexistent/gizlet-app")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        let (fg, own) = unsafe { (libc::tcgetpgrp(0), libc::getpgrp()) };
        assert_eq!(fg, own, "the terminal stayed with the app's group");
    }

    #[cfg(unix)]
    #[test]
    fn failed_spawn_gives_the_terminal_back() {
        use std::os::unix::process::CommandExt;
        let (mut leader, mut follower) = (0, 0);
        let ok = unsafe {
            libc::openpty(&mut leader, &mut follower, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut())
        };
        assert_eq!(ok, 0, "openpty");
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", "supervise::tests::pty_child_failed_spawn", "--test-threads=1"])
            .env("GIZLET_PTY_CHILD", "1")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        unsafe {
            cmd.pre_exec(move || {
                // A new session whose controlling terminal is the pseudo-terminal, on stdin.
                if libc::setsid() < 0
                    || libc::ioctl(follower, libc::TIOCSCTTY as _, 0) < 0
                    || libc::dup2(follower, 0) < 0
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let status = cmd.status().unwrap();
        unsafe {
            libc::close(leader);
            libc::close(follower);
        }
        assert!(status.success(), "the terminal was not given back after a failed spawn");
    }

    #[test]
    fn reads_the_key_bitmap() {
        let mut bits = [0u8; 0x300 / 8];
        bits[0x13a / 8] |= 1 << (0x13a % 8);
        bits[0x13b / 8] |= 1 << (0x13b % 8);
        assert!(!home_in_keys(&bits, false), "Select and Start are the app's");
        bits[0x13c / 8] |= 1 << (0x13c % 8);
        assert!(home_in_keys(&bits, false));
        // A short bitmap, as from a device without Home, does not hold it.
        assert!(!home_in_keys(&bits[..8], false));

        // Gamepad capability bitmap with BTN_SOUTH and no KEY_A enables KEY_HOMEPAGE fallback.
        let mut pad_caps = [0u8; 0x300 / 8];
        pad_caps[BTN_SOUTH as usize / 8] |= 1 << (BTN_SOUTH as usize % 8);
        assert!(is_gamepad_evbit(&pad_caps));
        let mut kb_caps = pad_caps;
        kb_caps[KEY_A as usize / 8] |= 1 << (KEY_A as usize % 8);
        assert!(!is_gamepad_evbit(&kb_caps));

        let mut hp_down = [0u8; 0x300 / 8];
        hp_down[HOMEPAGE as usize / 8] |= 1 << (HOMEPAGE as usize % 8);
        assert!(!home_in_keys(&hp_down, false));
        assert!(home_in_keys(&hp_down, true));
    }

    #[cfg(unix)]
    fn gone(pid: i32) -> bool {
        // Orphans are reaped by init; a zombie counts as gone.
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let state = std::process::Command::new("ps").args(["-o", "stat=", "-p", &pid.to_string()]).output().unwrap();
            let state = String::from_utf8_lossy(&state.stdout);
            if state.trim().is_empty() || state.trim().starts_with('Z') {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    #[cfg(unix)]
    #[test]
    fn ends_what_a_wrapper_script_left() {
        let dir = std::env::temp_dir().join(format!("gizlet-supervise-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pid_file = dir.join("pid");
        // The entry starts the game in the background and exits at once.
        let status = run(Command::new("/bin/sh").args(["-c", "sleep 60 & echo $! > \"$1\"", "sh"]).arg(&pid_file)).unwrap();
        assert!(status.success());
        let pid: i32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
        assert!(gone(pid), "the background program outlived its entry");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn ending_reaches_the_whole_group() {
        let dir = std::env::temp_dir().join(format!("gizlet-supervise-group-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pid_file = dir.join("pid");
        // As pressing Home does, while the entry waits for its game.
        let mut child = spawn(Command::new("/bin/sh").args(["-c", "sleep 60 & echo $! > \"$1\"; wait", "sh"]).arg(&pid_file)).unwrap();
        while std::fs::read_to_string(&pid_file).map_or(true, |s| !s.ends_with('\n')) {
            std::thread::sleep(Duration::from_millis(20));
        }
        let pid: i32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
        assert!(signal_group(&child, Signal::Term));
        child.wait().unwrap();
        end_group(&child, Some(Instant::now()));
        assert!(gone(pid), "the game outlived the exit");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn returns_the_exit_status() {
        let status = run(Command::new("/bin/sh").args(["-c", "exit 3"])).unwrap();
        assert_eq!(status.code(), Some(3));
    }
}
