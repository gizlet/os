//! Runs an app and ends it when the player asks to go back to the launcher,
//! whether or not the app has a way out of its own: pressing Home (the R36S's
//! FN key). Select and Start are left to the app.
//!
//! Every input device is read for Home presses. If an app grabs a device,
//! Home can still be detected while held via the device's key state. The app
//! gets SIGTERM, then SIGKILL if it is still there three seconds later. Apps
//! that save progress should do so on SIGTERM.
//!
//! On Gizlet OS, [`run_app`] puts each app in a systemd scope of its own,
//! `gizlet-app-<id>.scope`, and tells the system UI service it runs. When
//! the service can draw the FN system menu (`fn 1`), FN opens that menu
//! instead, and the service says when to end the app (`exit`) or that it went
//! to the background (`home`), where it keeps running without this
//! supervisor. Starting an app that is in the background brings that process
//! forward again (`resume`) instead of starting another.
//!
//! SIGTERM, SIGINT or SIGHUP to the supervising `gizlet run` ends the app the
//! same way, so ending an app's `gizlet run OTHER` ends the other app too.

use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(target_os = "linux")]
use std::{
    fs::{self, File},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::PathBuf,
    sync::atomic::AtomicU32,
};
use std::process::{Child, Command, ExitStatus};
use std::time::{Duration, Instant};

#[cfg(all(target_os = "linux", feature = "gizlet-os"))]
pub(crate) mod desktop;
#[cfg(any(test, all(target_os = "linux", feature = "gizlet-os")))]
mod desktop_policy;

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
        // An app brought back from the background may name a supervisor long gone.
        let parent = std::env::var_os(FOREGROUND_LOCK)
            .and_then(|path| File::options().write(true).open(path).ok())
            .filter(|file| Self::write_lock(file, libc::F_OFD_SETLK).is_ok());
        let path = Self::dir().join(format!(
            "gizlet-foreground-{}-{}",
            std::process::id(), SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let file = File::options().read(true).write(true).create_new(true).mode(0o600).open(&path)?;
        cmd.env(FOREGROUND_LOCK, &path);
        Ok(Self { file, path, _parent: parent })
    }

    /// Where the lock files are: root's own folder when root runs apps as
    /// other users, so none of them can take a lock file's name first.
    fn dir() -> PathBuf {
        let own = Path::new("/run/gizlet/foreground");
        if gizlet_base::users::is_root() && own.parent().is_some_and(Path::is_dir) {
            if fs::create_dir_all(own).is_ok() && gizlet_base::users::set_mode(own, 0o700).is_ok() {
                return own.to_owned();
            }
        }
        std::env::temp_dir()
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
#[allow(dead_code)]
pub fn run(cmd: &mut Command) -> io::Result<ExitStatus> {
    match supervise(cmd, None, None, false, |_, _| {})? {
        Outcome::Ended(status) | Outcome::Quit(status) | Outcome::ReturnHome(status) => Ok(status),
        // Without the system UI service nothing goes to the background.
        Outcome::Background | Outcome::EndedAway => Ok(exit_status(0)),
    }
}

/// What became of an app [`run_app`] ran.
pub enum Outcome {
    /// It ended with this status.
    Ended(ExitStatus),
    /// The player ended it, from the FN menu's 退出 (or FN without the system UI service), and it
    /// ended with this status.
    Quit(ExitStatus),
    /// The player chose 返回主页 (or a system action requested unwinding the app return stack),
    /// and it ended with this status.
    #[cfg_attr(not(all(target_os = "linux", feature = "gizlet-os")), allow(dead_code))]
    ReturnHome(ExitStatus),
    /// It ended after coming back from the background; its status went to
    /// the supervisor that started it.
    #[cfg_attr(not(all(target_os = "linux", feature = "gizlet-os")), allow(dead_code))]
    EndedAway,
    /// It went to the background and keeps running.
    Background,
}

/// Runs app ID with `cmd` as [`run`] does, and on Gizlet OS with the system
/// UI service: in a scope of its own, with FN opening the system menu, and
/// coming forward from the background instead of starting again.
#[allow(dead_code)]
pub fn run_app(id: &str, cmd: &mut Command) -> io::Result<Outcome> {
    supervise(cmd, Some(id), None, false, |_, _| {})
}

/// [`run_app`], calling `started` once the app runs, with its process ID, the
/// leader of its process group, and the foreground lock a nested run takes.
/// A `launcher` is the profile's launcher in place of the built-in home: the
/// system UI service offers to open what plays in the background over it, and
/// never sends it to the background. When `desktop_session` is `Some(...)`,
/// the app runs inside a root-owned cgroup v2 desktop scope instead.
pub fn run_app_with(
    id: &str,
    cmd: &mut Command,
    desktop_session: Option<gizlet_packages::apps::DesktopSession>,
    launcher: bool,
    started: impl FnOnce(u32, Option<&Path>),
) -> io::Result<Outcome> {
    supervise(cmd, Some(id), desktop_session, launcher, started)
}

/// Ends the program this process supervises, as SIGTERM to it would: the app gets SIGTERM,
/// then SIGKILL three seconds later, and its run reports it [`Outcome::Ended`].
pub fn end_supervised() {
    ENDING.store(true, Ordering::SeqCst);
}

/// The app being supervised: a child, or a process brought back from the background.
enum Running {
    Child(Child),
    #[cfg(target_os = "linux")]
    Attached { pid: u32, pidfd: Option<PidFd> },
}

impl Running {
    fn id(&self) -> u32 {
        match self {
            Running::Child(child) => child.id(),
            #[cfg(target_os = "linux")]
            Running::Attached { pid, .. } => *pid,
        }
    }

    /// The status once it has ended.
    fn try_wait(&mut self) -> io::Result<Option<Outcome>> {
        match self {
            Running::Child(child) => Ok(child.try_wait()?.map(Outcome::Ended)),
            #[cfg(target_os = "linux")]
            Running::Attached { pid, pidfd } => {
                let ended = match pidfd {
                    Some(fd) => {
                        let mut poll = libc::pollfd { fd: fd.0, events: libc::POLLIN, revents: 0 };
                        (unsafe { libc::poll(&mut poll, 1, 0) }) > 0
                    }
                    None => (unsafe { libc::kill(*pid as libc::pid_t, 0) }) != 0,
                };
                Ok(ended.then_some(Outcome::EndedAway))
            }
        }
    }

    fn wait(&mut self) -> io::Result<Outcome> {
        match self {
            Running::Child(child) => Ok(Outcome::Ended(child.wait()?)),
            #[cfg(target_os = "linux")]
            Running::Attached { .. } => loop {
                if let Some(outcome) = self.try_wait()? {
                    return Ok(outcome);
                }
                std::thread::sleep(Duration::from_millis(50));
            },
        }
    }
}

fn guarded_app<'a>(
    id: Option<&'a str>,
    desktop_session: Option<gizlet_packages::apps::DesktopSession>,
    cmd: &Command,
) -> Option<(&'a str, gizlet_packages::apps::DesktopSession)> {
    let (id, session) = (id?, desktop_session?);
    // Service settings have a distinct launch path and no GIZLET_APP_ID.
    // A missing identity on an ordinary app must go through (and fail) the
    // guard, rather than allowing an unwrapped launch.
    let is_app = cmd.get_envs().any(|(k, v)| k == "GIZLET_APP_ID" && v.is_some())
        || !cmd.get_envs().any(|(k, v)| k == "GIZLET_SERVICE_ID" && v.is_some());
    is_app.then_some((id, session))
}

fn supervise(
    cmd: &mut Command,
    id: Option<&str>,
    desktop_session: Option<gizlet_packages::apps::DesktopSession>,
    launcher: bool,
    started: impl FnOnce(u32, Option<&Path>),
) -> io::Result<Outcome> {
    // Whatever happens, even a spawn that fails after the child took the
    // terminal, this process's group gets it back.
    #[cfg(target_os = "linux")]
    let foreground = Foreground::new(cmd)?;
    let _terminal = Terminal;
    let _ending = Ending::catch();
    let mut pad = pad::Pad::open();
    let mut exit = Exit { armed: !pad.wait(Duration::ZERO, None).down };
    // A desktop session is always foreground. Never reach resume, the optional
    // scope, or the process-group-only cleanup below, even on an older system.
    if let Some((app_id, session_mode)) = guarded_app(id, desktop_session, cmd) {
        #[cfg(all(target_os = "linux", feature = "gizlet-os"))]
        return desktop::run(app_id, session_mode, cmd, launcher, started, &foreground, &mut pad, &mut exit);
        #[cfg(not(all(target_os = "linux", feature = "gizlet-os")))]
        {
            let _ = (app_id, session_mode, launcher, started, &mut pad, &mut exit);
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "desktop session needs Gizlet OS memory protection",
            ));
        }
    }
    let mut control = id.and_then(system_ui::Control::connect);
    let resumed = match (&mut control, id) {
        (Some(control), Some(id)) => control.resume(id),
        _ => None,
    };
    let mut running = match resumed {
        #[cfg(target_os = "linux")]
        Some(pid) => {
            eprintln!("gizlet: {} comes back from the background", id.unwrap_or_default());
            give_terminal(pid);
            Running::Attached { pid, pidfd: PidFd::open(pid) }
        }
        _ => {
            let mut scoped = id.and_then(|id| system_ui::scoped(id, cmd));
            Running::Child(spawn(scoped.as_mut().unwrap_or(cmd))?)
        }
    };
    // The pad's wait also wakes the moment the app exits.
    #[cfg(target_os = "linux")]
    let own_pidfd = match &running {
        Running::Child(child) => PidFd::open(child.id()),
        Running::Attached { .. } => None,
    };
    #[cfg(target_os = "linux")]
    let exit_fd = match &running {
        Running::Attached { pidfd, .. } => pidfd.as_ref().map(|p| p.0),
        Running::Child(_) => own_pidfd.as_ref().map(|p| p.0),
    };
    #[cfg(not(target_os = "linux"))]
    let exit_fd: Option<i32> = None;
    let mut owns_fn = false;
    if let (Some(c), Some(id)) = (&mut control, id) {
        match c.register(id, running.id(), launcher) {
            system_ui::RegisterReply::OwnsFn(owns) => owns_fn = owns,
            system_ui::RegisterReply::Disconnected => control = None,
            system_ui::RegisterReply::TimedOut => {}
        }
    }
    #[cfg(target_os = "linux")]
    let is_service_settings = cmd
        .get_envs()
        .any(|(k, v)| k == "GIZLET_SERVICE_ID" && v.is_some());
    #[cfg(target_os = "linux")]
    let mut inputd_lease = id
        .filter(|_| !launcher && !is_service_settings)
        .map(gizlet_controllers::inputd::InputdForegroundLease::acquire);
    #[cfg(target_os = "linux")]
    started(running.id(), Some(&foreground.path));
    #[cfg(not(target_os = "linux"))]
    started(running.id(), None);
    let compat_deadline = id
        .filter(|_| !launcher)
        .and_then(|app_id| gizlet_diagnostics::compatibility::auto_launch_window(&gizlet_base::paths::prefix(), app_id))
        .map(|window| Instant::now() + window);
    let mut compat_auto_ended = false;
    let mut force_killed = false;
    let mut termed: Option<Instant> = None;
    // The player asked to end it: 退出 / 返回主页 in the FN menu, or FN itself without the menu.
    let mut quit = false;
    let mut return_home = false;
    #[cfg(target_os = "linux")]
    let mut nested = false;
    let outcome = loop {
        if let Some(outcome) = running.try_wait()? {
            break outcome;
        }
        let home = pad.wait(INPUT_WAIT, exit_fd);
        if let Some(outcome) = running.try_wait()? {
            break outcome;
        }
        if termed.is_none() && ENDING.swap(false, Ordering::SeqCst) {
            eprintln!("gizlet: asked to stop, ending the foreground program");
            signal_pid_group(running.id(), Signal::Term);
            termed = Some(Instant::now());
            continue;
        }
        let mut asked = false;
        while let Some(c) = &mut control {
            match c.poll() {
                system_ui::Said::Nothing => break,
                system_ui::Said::Fn(owns) => {
                    if owns_fn && !owns {
                        exit.defer(home);
                    }
                    owns_fn = owns;
                }
                system_ui::Said::Exit => {
                    asked = true;
                    break;
                }
                system_ui::Said::ReturnHome => {
                    asked = true;
                    return_home = true;
                    break;
                }
                system_ui::Said::Home => {
                    eprintln!("gizlet: {} goes on in the background", id.unwrap_or_default());
                    return Ok(Outcome::Background);
                }
                system_ui::Said::Gone => {
                    // The service stopped: FN is this supervisor's again.
                    control = None;
                    owns_fn = false;
                    exit.defer(home);
                    break;
                }
            }
        }
        let now = Instant::now();
        let compat_stop = compat_deadline
            .is_some_and(|deadline| now >= deadline || gizlet_diagnostics::compatibility::is_cancel_requested());
        #[cfg(target_os = "linux")]
        {
            let was_nested = nested;
            nested = foreground.nested();
            // Compatibility deadlines and cancel requests must still end the
            // outer app group even while a nested `gizlet run` owns foreground.
            if termed.is_none() && !asked && !compat_stop && (was_nested || nested) {
                exit.defer(home);
                continue;
            }
            if !nested {
                if let Some(lease) = &mut inputd_lease {
                    lease.poll_reconnect();
                }
            }
        }
        // A profile's home launcher (`launcher == true`) is stack-bottom Home:
        // even without `gizlet-system-ui` (e.g. boards without `/dev/gizlet-osd`),
        // pressing physical FN never kills it back to the built-in Launcher.
        let pressed = if owns_fn || launcher { false } else { exit.update(home) };
        match termed {
            None if pressed || asked || compat_stop => {
                if compat_stop && !pressed && !asked {
                    compat_auto_ended = true;
                    eprintln!("gizlet: compatibility test ending foreground program cleanly");
                } else {
                    eprintln!(
                        "gizlet: {}, ending the foreground program",
                        if return_home { "Return Home chosen" } else if asked { "Quit chosen" } else { "Fn pressed" }
                    );
                }
                signal_pid_group(running.id(), Signal::Term);
                termed = Some(now);
                quit = true;
            }
            Some(t) if now - t >= KILL_AFTER => {
                force_killed = true;
                signal_pid_group(running.id(), Signal::Kill);
                break running.wait()?;
            }
            _ => {}
        }
    };
    #[cfg(target_os = "linux")]
    drop(inputd_lease);
    if let Some(c) = &mut control {
        c.done();
    }
    end_pid_group(running.id(), termed);
    if compat_deadline.is_some() {
        if let Some(app_id) = id {
            let (code, clean_stop) =
                classify_compat_outcome(&outcome, compat_auto_ended || quit, force_killed);
            let _ = gizlet_diagnostics::compatibility::record_handoff_outcome(
                &gizlet_base::paths::prefix(),
                app_id,
                code,
                clean_stop,
            );
        }
    }
    Ok(match outcome {
        Outcome::Ended(status) if return_home => Outcome::ReturnHome(status),
        Outcome::EndedAway if return_home => Outcome::ReturnHome(exit_status(0)),
        Outcome::Ended(status) if quit => Outcome::Quit(status),
        Outcome::EndedAway if quit => Outcome::Quit(exit_status(0)),
        outcome => outcome,
    })
}

/// Classifies a supervised compatibility-test app's exit into `(exit_code, clean_stop)`.
///
/// Only a zero exit status, or `SIGTERM` after the supervisor explicitly asked
/// the app to stop (without escalating to `SIGKILL`), counts as a clean stop.
/// Crashes (`SIGSEGV`/`SIGABRT`/nonzero exits during shutdown) and forced kills
/// after the `KILL_AFTER` grace period are reported as abnormal (`clean_stop = false`).
fn classify_compat_outcome(outcome: &Outcome, stop_requested: bool, force_killed: bool) -> (i32, bool) {
    match outcome {
        Outcome::Ended(status) | Outcome::Quit(status) | Outcome::ReturnHome(status) => {
            if let Some(code) = status.code() {
                return (code, !force_killed && code == 0);
            }
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                if let Some(sig) = status.signal() {
                    let clean = !force_killed && stop_requested && sig == libc::SIGTERM;
                    return (128 + sig, clean);
                }
            }
            (1, false)
        }
        Outcome::Background | Outcome::EndedAway => (0, true),
    }
}

/// Set when this process is asked to stop while it runs an app.
static ENDING: AtomicBool = AtomicBool::new(false);

/// SIGTERM, SIGINT and SIGHUP end the app rather than this process, until dropped.
struct Ending {
    #[cfg(unix)]
    before: Vec<(libc::c_int, libc::sigaction)>,
}

#[cfg(unix)]
extern "C" fn asked_to_end(_: libc::c_int) {
    ENDING.store(true, Ordering::SeqCst);
}

impl Ending {
    fn catch() -> Ending {
        ENDING.store(false, Ordering::SeqCst);
        #[cfg(unix)]
        {
            let mut before = Vec::new();
            for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
                // SAFETY: the handler only stores to an atomic; the app gets default handlers back at exec.
                unsafe {
                    let mut action: libc::sigaction = std::mem::zeroed();
                    action.sa_sigaction = asked_to_end as extern "C" fn(libc::c_int) as libc::sighandler_t;
                    libc::sigemptyset(&mut action.sa_mask);
                    action.sa_flags = libc::SA_RESTART;
                    let mut old: libc::sigaction = std::mem::zeroed();
                    // A signal ignored when this started stays ignored, as for any program.
                    if libc::sigaction(signal, std::ptr::null(), &mut old) == 0 && old.sa_sigaction != libc::SIG_IGN
                        && libc::sigaction(signal, &action, std::ptr::null_mut()) == 0
                    {
                        before.push((signal, old));
                    }
                }
            }
            Ending { before }
        }
        #[cfg(not(unix))]
        Ending {}
    }
}

impl Drop for Ending {
    fn drop(&mut self) {
        #[cfg(unix)]
        for (signal, old) in &self.before {
            unsafe { libc::sigaction(*signal, old, std::ptr::null_mut()) };
        }
    }
}

#[cfg(unix)]
fn exit_status(code: i32) -> ExitStatus {
    use std::os::unix::process::ExitStatusExt;
    ExitStatus::from_raw(code << 8)
}

#[cfg(not(unix))]
fn exit_status(_code: i32) -> ExitStatus {
    Command::new("cmd").arg("/C").arg("exit 0").status().expect("cmd")
}

/// Makes PID's group the terminal's foreground, as a spawned app's is.
#[cfg(target_os = "linux")]
fn give_terminal(pid: u32) {
    unsafe {
        if libc::isatty(0) == 1 {
            let old = libc::signal(libc::SIGTTOU, libc::SIG_IGN);
            libc::tcsetpgrp(0, pid as libc::pid_t);
            libc::signal(libc::SIGTTOU, old);
        }
    }
}

/// The supervisor's side of the system UI service (`system-ui.sock`).
#[cfg(all(target_os = "linux", feature = "gizlet-os"))]
mod system_ui {
    use crate::system_ui::client;
    use crate::system_ui::proto::{ControlLine, Lines};
    use std::collections::VecDeque;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::path::Path;
    use std::process::Command;
    use std::time::{Duration, Instant};

    /// What the service said since the last look.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Said {
        Nothing,
        Fn(bool),
        Exit,
        ReturnHome,
        Home,
        Gone,
    }

    /// Result of registering a supervised foreground program with `system-ui`.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum RegisterReply {
        OwnsFn(bool),
        Disconnected,
        TimedOut,
    }

    pub struct Control {
        stream: UnixStream,
        lines: Lines,
        pending: VecDeque<String>,
    }

    impl Control {
        pub fn connect(id: &str) -> Option<Control> {
            let path = crate::system_ui::control_socket();
            match Self::connect_at(&path) {
                Ok(control) => Some(control),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => {
                    eprintln!(
                        "gizlet: system-ui control socket unavailable for {id} ({error}); FN will exit directly"
                    );
                    None
                }
            }
        }

        pub(super) fn connect_at(path: &Path) -> std::io::Result<Control> {
            let stream = UnixStream::connect(path)?;
            Ok(Control { stream, lines: Lines::default(), pending: VecDeque::new() })
        }

        /// Asks for ID to come forward from the background; its PID when it did.
        pub fn resume(&mut self, id: &str) -> Option<u32> {
            let answer = client::request(&ControlLine::Resume(id.to_string()), Duration::from_millis(crate::system_ui::HANDOFF_TIMEOUT_MS + 1000))?;
            answer.strip_prefix("resumed ")?.trim().parse().ok()
        }

        /// Says the app runs, or the profile's launcher; answers whether the service takes FN for its menu.
        pub fn register(&mut self, id: &str, pid: u32, launcher: bool) -> RegisterReply {
            let line = if launcher {
                ControlLine::Launcher { id: id.to_string(), pid }
            } else {
                ControlLine::Run { id: id.to_string(), pid }
            };
            self.send_register(id, line)
        }

        /// Says a guarded desktop session runs (optionally as the profile's launcher).
        pub fn register_desktop(&mut self, id: &str, pid: u32, launcher: bool) -> RegisterReply {
            self.send_register(id, ControlLine::Desktop { id: id.to_string(), pid, launcher })
        }

        fn send_register(&mut self, id: &str, line: ControlLine) -> RegisterReply {
            let wire = format!("{}\n", line.to_line());
            if let Err(error) = self.stream.write_all(wire.as_bytes()) {
                eprintln!("gizlet: system-ui registration write failed for {id}: {error}");
                return RegisterReply::Disconnected;
            }
            let _ = self.stream.set_read_timeout(Some(Duration::from_millis(100)));
            let deadline = Instant::now() + Duration::from_millis(500);
            let mut reply = RegisterReply::TimedOut;
            let mut buf = [0u8; 256];
            'wait: while Instant::now() < deadline {
                match self.stream.read(&mut buf) {
                    Ok(0) => {
                        reply = RegisterReply::Disconnected;
                        break;
                    }
                    Ok(n) => {
                        let mut lines = self.lines.push(&buf[..n]).into_iter();
                        while let Some(received) = lines.next() {
                            if let Some(answer) = received.strip_prefix("fn ") {
                                self.pending.extend(lines);
                                reply = RegisterReply::OwnsFn(answer == "1");
                                break 'wait;
                            }
                            self.pending.push_back(received);
                        }
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock
                                | std::io::ErrorKind::TimedOut
                                | std::io::ErrorKind::Interrupted
                        ) => {}
                    Err(_) => {
                        reply = RegisterReply::Disconnected;
                        break;
                    }
                }
            }
            let _ = self.stream.set_nonblocking(true);
            match reply {
                // `fn 0` is the normal reply on devices without a full-screen hardware OSD.
                RegisterReply::OwnsFn(_) => {}
                RegisterReply::Disconnected => {
                    eprintln!("gizlet: system-ui disconnected during registration for {id}; FN will exit directly");
                }
                RegisterReply::TimedOut => {
                    eprintln!(
                        "gizlet: system-ui registration timed out after 500 ms for {id}; waiting for late fn reply"
                    );
                }
            }
            reply
        }

        fn parse_said(line: &str) -> Option<Said> {
            match line {
                "exit" => Some(Said::Exit),
                "return-home" => Some(Said::ReturnHome),
                "home" => Some(Said::Home),
                _ => line.strip_prefix("fn ").map(|answer| Said::Fn(answer == "1")),
            }
        }

        pub fn poll(&mut self) -> Said {
            while let Some(line) = self.pending.pop_front() {
                if let Some(said) = Self::parse_said(&line) {
                    return said;
                }
            }
            let mut buf = [0u8; 256];
            loop {
                match self.stream.read(&mut buf) {
                    Ok(0) => return Said::Gone,
                    Ok(n) => {
                        let mut lines = self.lines.push(&buf[..n]).into_iter();
                        while let Some(line) = lines.next() {
                            if let Some(said) = Self::parse_said(&line) {
                                self.pending.extend(lines);
                                return said;
                            }
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Said::Nothing,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => return Said::Gone,
                }
            }
        }

        pub fn done(&mut self) {
            let _ = self.stream.write_all(b"done\n");
        }
    }

    /// `cmd` run in `gizlet-app-<id>.scope` through `systemd-run`, so the app
    /// can outlive this supervisor in the background and the service knows
    /// it by its cgroup. `None` without systemd, or while a scope of that
    /// name is still there.
    pub fn scoped(id: &str, cmd: &Command) -> Option<Command> {
        if !Path::new("/run/systemd/system").is_dir() {
            return None;
        }
        let systemd_run = ["/usr/bin/systemd-run", "/bin/systemd-run"].into_iter().find(|p| Path::new(p).is_file())?;
        let unit = format!("gizlet-app-{id}");
        if Path::new(&format!("/sys/fs/cgroup/system.slice/{unit}.scope")).exists() {
            return None;
        }
        let mut scoped = Command::new(systemd_run);
        scoped.args(["--scope", "--quiet", "--collect", "--property=TimeoutStopSec=3"]);
        scoped.arg(format!("--unit={unit}")).arg("--").arg(cmd.get_program()).args(cmd.get_args());
        if let Some(dir) = cmd.get_current_dir() {
            scoped.current_dir(dir);
        }
        for (key, value) in cmd.get_envs() {
            match value {
                Some(value) => scoped.env(key, value),
                None => scoped.env_remove(key),
            };
        }
        Some(scoped)
    }
}

/// Elsewhere there is no system UI service.
#[cfg(not(all(target_os = "linux", feature = "gizlet-os")))]
mod system_ui {
    use std::process::Command;

    #[allow(dead_code)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Said {
        Nothing,
        Fn(bool),
        Exit,
        ReturnHome,
        Home,
        Gone,
    }

    #[allow(dead_code)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum RegisterReply {
        OwnsFn(bool),
        Disconnected,
        TimedOut,
    }

    pub struct Control;

    impl Control {
        pub fn connect(_id: &str) -> Option<Control> {
            None
        }
        pub fn resume(&mut self, _id: &str) -> Option<u32> {
            None
        }
        pub fn register(&mut self, _id: &str, _pid: u32, _launcher: bool) -> RegisterReply {
            RegisterReply::OwnsFn(false)
        }
        #[allow(dead_code)]
        pub fn register_desktop(&mut self, _id: &str, _pid: u32, _launcher: bool) -> RegisterReply {
            RegisterReply::OwnsFn(false)
        }
        pub fn poll(&mut self) -> Said {
            Said::Nothing
        }
        pub fn done(&mut self) {}
    }

    pub fn scoped(_id: &str, _cmd: &Command) -> Option<Command> {
        None
    }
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

/// Resets `oom_score_adj` to `0` for supervised child processes (apps, custom
/// launchers, service settings, and desktop sessions) so they never inherit
/// `gizlet-session.service`'s negative OOM protection across `systemd-run --scope`
/// or direct `fork`/`exec`. Uses only async-signal-safe syscalls.
#[cfg(target_os = "linux")]
fn reset_oom_score_adj() {
    unsafe {
        let fd = libc::open(c"/proc/self/oom_score_adj".as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
        if fd >= 0 {
            let _ = libc::write(fd, b"0".as_ptr().cast(), 1);
            libc::close(fd);
        }
    }
}

/// Starts `cmd` as the leader of a new process group.
fn spawn(cmd: &mut Command) -> io::Result<Child> {
    // Note: do not set FD_CLOEXEC across all FDs >= 3 here — `launch::run` clears
    // FD_CLOEXEC on the exclusive app lock file so the app (and any background
    // children it leaves behind) keeps holding the lock across exec.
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
                #[cfg(target_os = "linux")]
                reset_oom_score_adj();
                Ok(())
            });
        }
    }
    cmd.spawn()
}

/// Sends a signal to the whole group PID leads; false when nothing is left in it.
fn signal_pid_group(pid: u32, signal: Signal) -> bool {
    #[cfg(unix)]
    {
        let sig = match signal {
            Signal::Term => libc::SIGTERM,
            Signal::Kill => libc::SIGKILL,
        };
        unsafe { libc::kill(-(pid as i32), sig) == 0 }
    }
    #[cfg(not(unix))]
    {
        let _ = (pid, signal);
        false
    }
}

/// After the entry exits: ends what is left of its group, with SIGTERM, then
/// SIGKILL once `KILL_AFTER` has passed since the first SIGTERM. Checks liveness
/// immediately and backs off 5 → 10 → 20 ms to return to the Launcher fast.
fn end_pid_group(pid: u32, termed: Option<Instant>) {
    if !signal_pid_group(pid, Signal::Term) {
        return;
    }
    if !alive(pid) {
        return;
    }
    let deadline = termed.unwrap_or_else(Instant::now) + KILL_AFTER;
    let mut backoff_ms: u64 = 5;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(backoff_ms));
        if !alive(pid) {
            return;
        }
        backoff_ms = (backoff_ms * 2).min(20);
    }
    signal_pid_group(pid, Signal::Kill);
}

fn alive(pid: u32) -> bool {
    #[cfg(unix)]
    unsafe {
        libc::kill(-(pid as i32), 0) == 0
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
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
            let vpad_active = gizlet_controllers::inputd::has_active_vpad();
            self.devices.retain(|path, (file, is_gp)| {
                path.exists() && !(*is_gp && vpad_active && !gizlet_controllers::inputd::is_vpad_fd(file.as_raw_fd()))
            });
            let Ok(dir) = std::fs::read_dir("/dev/input") else { return };
            for e in dir.flatten() {
                let path = e.path();
                if !e.file_name().to_string_lossy().starts_with("event")
                    || self.devices.contains_key(&path)
                    || self.ignored.contains(&path)
                {
                    continue;
                }
                if let Ok(file) = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC).open(&path) {
                    if gizlet_device::virtual_input::is_broker_device_fd(file.as_raw_fd()) {
                        self.ignored.insert(path);
                        continue;
                    }
                    if let Some(homepage_is_home) = home_device_caps(file.as_raw_fd()) {
                        if homepage_is_home && gizlet_controllers::inputd::should_skip_physical_gamepad(file.as_raw_fd()) {
                            self.ignored.insert(path);
                            continue;
                        }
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
    fn guard_only_declared_desktop_sessions_and_never_run_an_unwrapped_entry() {
        use gizlet_packages::apps::DesktopSession;
        let mut cmd = Command::new("not-an-entry");
        let id = "dev.example.desktop";
        assert!(guarded_app(None, Some(DesktopSession::Container), &cmd).is_none());
        assert!(guarded_app(Some(id), None, &cmd).is_none());
        assert_eq!(
            guarded_app(Some(id), Some(DesktopSession::Container), &cmd),
            Some((id, DesktopSession::Container))
        );
        assert_eq!(
            guarded_app(Some(id), Some(DesktopSession::Guarded), &cmd),
            Some((id, DesktopSession::Guarded))
        );
        cmd.env("GIZLET_SERVICE_ID", id);
        assert!(guarded_app(Some(id), Some(DesktopSession::Container), &cmd).is_none());
        cmd.env("GIZLET_APP_ID", id);
        assert_eq!(
            guarded_app(Some(id), Some(DesktopSession::Container), &cmd),
            Some((id, DesktopSession::Container))
        );
        #[cfg(not(all(target_os = "linux", feature = "gizlet-os")))]
        assert!(matches!(
            run_app_with(id, &mut cmd, Some(DesktopSession::Container), false, |_, _| {}),
            Err(e) if e.kind() == io::ErrorKind::Unsupported
        ));
    }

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
        assert!(signal_pid_group(child.id(), Signal::Term));
        child.wait().unwrap();
        end_pid_group(child.id(), Some(Instant::now()));
        assert!(gone(pid), "the game outlived the exit");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn returns_the_exit_status() {
        let status = run(Command::new("/bin/sh").args(["-c", "exit 3"])).unwrap();
        assert_eq!(status.code(), Some(3));
    }

    #[cfg(unix)]
    #[test]
    fn compat_outcome_distinguishes_clean_stop_from_crashes_and_sigkill() {
        use std::os::unix::process::ExitStatusExt;

        let ok = Outcome::Ended(ExitStatus::from_raw(0));
        assert_eq!(classify_compat_outcome(&ok, false, false), (0, true));
        assert_eq!(classify_compat_outcome(&ok, true, false), (0, true));

        let nonzero = Outcome::Ended(ExitStatus::from_raw(2 << 8));
        assert_eq!(classify_compat_outcome(&nonzero, false, false), (2, false));
        assert_eq!(
            classify_compat_outcome(&nonzero, true, false),
            (2, false),
            "nonzero exit during shutdown must not be classified as clean"
        );

        let term = Outcome::Ended(ExitStatus::from_raw(libc::SIGTERM));
        assert_eq!(
            classify_compat_outcome(&term, true, false),
            (128 + libc::SIGTERM, true),
            "expected SIGTERM after stop request is clean"
        );
        assert_eq!(
            classify_compat_outcome(&term, false, false),
            (128 + libc::SIGTERM, false),
            "unsolicited SIGTERM is abnormal"
        );

        let segv = Outcome::Ended(ExitStatus::from_raw(libc::SIGSEGV));
        assert_eq!(
            classify_compat_outcome(&segv, true, false),
            (128 + libc::SIGSEGV, false),
            "SIGSEGV during shutdown must fail"
        );

        let kill = Outcome::Ended(ExitStatus::from_raw(libc::SIGKILL));
        assert_eq!(
            classify_compat_outcome(&kill, true, true),
            (128 + libc::SIGKILL, false),
            "forced SIGKILL after grace timeout must fail"
        );
        assert_eq!(
            classify_compat_outcome(&ok, true, true),
            (0, false),
            "force_killed must never be classified as clean"
        );
    }

    #[cfg(all(target_os = "linux", feature = "gizlet-os"))]
    #[test]
    fn control_register_handles_replies_disconnect_late_fn_and_coalesced_commands() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let dir = std::env::temp_dir().join(format!("gizlet-supervise-ctrl-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("system-ui.sock");
        let listener = UnixListener::bind(&sock).unwrap();

        // 1. Coalesced "fn 1\nexit\n" preserves the follow-up exit command in pending queue.
        let mut ctrl = system_ui::Control::connect_at(&sock).unwrap();
        let (mut server, _) = listener.accept().unwrap();
        let srv = std::thread::spawn(move || {
            let mut reader = BufReader::new(server.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line, "desktop io.gizlet.xfce 4242\n");
            server.write_all(b"fn 1\nexit\n").unwrap();
            server
        });
        assert_eq!(
            ctrl.register_desktop("io.gizlet.xfce", 4242, false),
            system_ui::RegisterReply::OwnsFn(true)
        );
        let _keep = srv.join().unwrap();
        assert_eq!(ctrl.poll(), system_ui::Said::Exit);
        assert_eq!(ctrl.poll(), system_ui::Said::Nothing);

        // 2. Explicit "fn 0" returns OwnsFn(false).
        let mut ctrl = system_ui::Control::connect_at(&sock).unwrap();
        let (mut server, _) = listener.accept().unwrap();
        let srv = std::thread::spawn(move || {
            let mut reader = BufReader::new(server.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            server.write_all(b"fn 0\n").unwrap();
            server
        });
        assert_eq!(
            ctrl.register("io.gizlet.app", 100, false),
            system_ui::RegisterReply::OwnsFn(false)
        );
        let _keep = srv.join().unwrap();

        // 3. Immediate peer hang-up reports Disconnected.
        let mut ctrl = system_ui::Control::connect_at(&sock).unwrap();
        let (server, _) = listener.accept().unwrap();
        drop(server);
        assert_eq!(
            ctrl.register_desktop("io.gizlet.xfce", 4243, false),
            system_ui::RegisterReply::Disconnected
        );

        // 4. Timeout after 500 ms stays open and adopts a late "fn 1" via poll().
        let mut ctrl = system_ui::Control::connect_at(&sock).unwrap();
        let (mut server, _) = listener.accept().unwrap();
        assert_eq!(
            ctrl.register_desktop("io.gizlet.xfce", 4244, false),
            system_ui::RegisterReply::TimedOut
        );
        server.write_all(b"fn 1\n").unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut got = system_ui::Said::Nothing;
        while Instant::now() < deadline {
            got = ctrl.poll();
            if got != system_ui::Said::Nothing {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(got, system_ui::Said::Fn(true));

        // 5. "return-home" parses to Said::ReturnHome cleanly.
        server.write_all(b"return-home\n").unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut got = system_ui::Said::Nothing;
        while Instant::now() < deadline {
            got = ctrl.poll();
            if got != system_ui::Said::Nothing {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(got, system_ui::Said::ReturnHome);

        drop(listener);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn spawn_resets_child_oom_score_adj_to_zero() {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "cat /proc/self/oom_score_adj"]);
        cmd.stdout(std::process::Stdio::piped());
        let child = spawn(&mut cmd).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        let score: i32 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
        let parent: i32 = fs::read_to_string("/proc/self/oom_score_adj")
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // When `parent <= 0` or running as root, `pre_exec` must always reset
        // the child to `0`. When `parent > 0` without root, Linux permits
        // lowering down to `mm->oom_score_adj_min` (e.g. GitHub-hosted runners
        // raised from 0 -> 500 still allow lowering back to `0`) or denies with
        // `EACCES` (leaving `parent`), so either `0` or `parent` is valid.
        if parent <= 0 || gizlet_base::users::is_root() {
            assert_eq!(score, 0);
        } else {
            assert!(
                score == 0 || score == parent,
                "expected child oom_score_adj to be 0 or inherited {parent}, got {score}"
            );
        }
    }
}
