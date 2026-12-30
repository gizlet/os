//! Foreground only. The FN listener, watchdog, brokers, system UI and the
//! Launcher all stay outside the app's resource domain. Only the host writes
//! cgroupfs. In particular, Delegate=yes delegates to this root supervisor,
//! never to the UID or to root inside its user namespace.

mod groups;

use super::xfce_policy::{controllers_available, field, meminfo, Action, Budget, Events, Pressure, RESERVE, TASKS};
use super::{pad, spawn, system_ui, Exit, Foreground, Outcome, PidFd, ENDING, INPUT_WAIT, KILL_AFTER};
use crate::handoff::{Paths, XfceNotice as Notice, XFCE_PRESSURE};
use gizlet_base::names::XFCE_ID;
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::{fs::MetadataExt, process::CommandExt};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const ROOT: &str = "/sys/fs/cgroup";
const SLICE: &str = "/sys/fs/cgroup/system.slice";
const UNIT: &str = "gizlet-app-io.gizlet.xfce.scope";
const SCOPE: &str = "/sys/fs/cgroup/system.slice/gizlet-app-io.gizlet.xfce.scope";
const DESKTOP: &str = "0::/system.slice/gizlet-app-io.gizlet.xfce.scope/desktop\n";
const OWNER: &str = "/run/gizlet/xfce-owner";
const SAMPLE: Duration = Duration::from_millis(200);
const DRAIN: Duration = Duration::from_millis(1500);

pub(super) fn run(
    cmd: &mut Command,
    launcher: bool,
    started: impl FnOnce(u32, Option<&Path>),
    foreground: &Foreground,
    pad: &mut pad::Pad,
    exit: &mut Exit,
    mut control: Option<system_ui::Control>,
) -> io::Result<Outcome> {
    let mut reason = Notice::Unavailable;
    let result = (|| {
        if launcher || !gizlet_base::users::is_root() || !is_wrapped_app(cmd)? {
            return Err(io::Error::other("XFCE requires the ordinary app privilege drop"));
        }
        let (mut scope, mut app) = Scope::start(cmd, &mut reason)?;
        let mut owns_fn = control.as_mut().is_some_and(|c| c.register(XFCE_ID, app.id(), false));
        started(app.id(), Some(&foreground.path));
        let entry = PidFd::open(app.id());
        let mut user_quit = false;
        let mut next_sample = Instant::now();
        let mut session = groups::Session::new(app.id(), scope.budget);
        reason = Notice::Closed;
        let stopped = loop {
            match app.try_wait() {
                Ok(Some(_)) => break true,
                Err(e) => {
                    eprintln!("gizlet: XFCE wait failed: {e}");
                    reason = Notice::Failed;
                    break false;
                }
                Ok(None) => {}
            }
            let home = pad.wait(INPUT_WAIT, entry.as_ref().map(|fd| fd.0));
            if ENDING.swap(false, Ordering::SeqCst) {
                break false;
            }
            if let Some(c) = &mut control {
                match c.poll() {
                    system_ui::Said::Nothing => {}
                    // Never detach the desktop, even from an older system UI.
                    system_ui::Said::Exit | system_ui::Said::Home => user_quit = true,
                    system_ui::Said::Gone => {
                        control = None;
                        owns_fn = false;
                        exit.defer(home);
                    }
                }
            }
            if user_quit || (!owns_fn && exit.update(home)) {
                user_quit = true;
                eprintln!("gizlet: XFCE FN exit requested");
                break false;
            }
            if Instant::now() >= next_sample {
                next_sample = Instant::now() + SAMPLE;
                match scope.tick(&mut session) {
                    Ok(None) => {}
                    Ok(Some(why)) => {
                        reason = why;
                        break false;
                    }
                    Err(error) => {
                        // The last process and systemd may have already exited
                        // between try_wait and opening a controller file.
                        if matches!(app.try_wait(), Ok(Some(_))) {
                            break true;
                        }
                        eprintln!("gizlet: lost XFCE protection: {error}");
                        reason = Notice::Limits;
                        break false;
                    }
                }
            }
        };
        let result = scope.finish(&mut app);
        if let Some(c) = &mut control {
            c.done();
        }
        let (status, forced) = result.inspect_err(|_| reason = Notice::Cleanup)?;
        if reason == Notice::Closed {
            if forced {
                reason = Notice::Forced;
            } else if stopped && !status.success() {
                reason = Notice::Failed;
            }
        }
        Ok(if user_quit {
            Outcome::Quit(status)
        } else {
            Outcome::Ended(status)
        })
    })();
    eprintln!("gizlet: XFCE ended: {reason:?}");
    if gizlet_base::users::is_root() {
        Paths::system().record_xfce_notice(reason);
    }
    result
}

fn is_wrapped_app(cmd: &Command) -> io::Result<bool> {
    if cmd.get_program() != std::env::current_exe()?
        || !cmd
            .get_envs()
            .any(|(k, v)| k == "GIZLET_APP_ID" && v.is_some_and(|id| id == XFCE_ID))
    {
        return Ok(false);
    }
    let mut args = cmd.get_args();
    if !args.next().is_some_and(|a| a == gizlet_base::users::DROP_PRIVILEGES) {
        return Ok(false);
    }
    let args = args
        .take(6)
        .map(|a| a.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    Ok(gizlet_base::users::Credentials::parse_drop(&args)
        .is_some_and(|(c, _)| c.umask == Some(gizlet_base::users::APP_UMASK)))
}

fn memory() -> io::Result<(u64, u64)> {
    meminfo(&fs::read_to_string("/proc/meminfo")?)
        .ok_or_else(|| io::Error::other("no usable MemAvailable or SwapTotal"))
}

fn number(dir: &Path, key: &str) -> io::Result<u64> {
    fs::read_to_string(dir.join(key))?
        .trim()
        .parse()
        .map_err(|_| io::Error::other(format!("invalid {key}")))
}

fn events(dir: &Path) -> io::Result<Events> {
    Events::parse(&fs::read_to_string(dir.join("memory.events"))?)
        .ok_or_else(|| io::Error::other("invalid memory.events"))
}

fn populated(dir: &Path) -> io::Result<bool> {
    match field(&fs::read_to_string(dir.join("cgroup.events"))?, "populated") {
        Some(0) => Ok(false),
        Some(1) => Ok(true),
        _ => Err(io::Error::other("invalid cgroup.events")),
    }
}

fn writable(path: impl AsRef<Path>) -> io::Result<File> {
    // Never create ordinary files when a controller is missing.
    File::options().write(true).open(path)
}

fn set(dir: &Path, key: &str, value: impl ToString) -> io::Result<()> {
    writable(dir.join(key))?.write_all(value.to_string().as_bytes())
}

fn check(dir: &Path, key: &str, expected: u64) -> io::Result<()> {
    if number(dir, key)? != expected {
        return Err(io::Error::other(format!("{key} mismatch, expected {expected}")));
    }
    Ok(())
}

fn verify(dir: &Path, budget: Budget) -> io::Result<()> {
    for (key, value) in budget.limits() {
        // system.slice is the only non-root ancestor of the fixed unit.
        let leaf = fs::read_to_string(dir.join(key))?;
        let parent = fs::read_to_string(Path::new(SLICE).join(key))?;
        if !budget.verify(key, &leaf, &parent) {
            return Err(io::Error::other(format!(
                "{key}: expected {value}, scope={leaf:?} parent={parent:?}"
            )));
        }
    }
    check(dir, "memory.oom.group", 0)?;
    Ok(())
}

/// A trusted, short-lived process keeps the scope populated while its leaf
/// and controllers are prepared. No application argv, env, working directory
/// or inherited broker/lock descriptors are sent to systemd-run.
struct Anchor(Child);

impl Anchor {
    fn open(budget: Budget) -> io::Result<Self> {
        let mut cmd = Command::new("/usr/bin/systemd-run");
        cmd.env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .args([
                "--scope",
                "--quiet",
                "--collect",
                "--slice=system.slice",
                "--property=Delegate=yes",
                "--property=TimeoutStopSec=3",
                "--property=OOMPolicy=continue",
            ])
            .arg(format!("--unit={UNIT}"))
            .arg(format!("--property=MemoryHigh={}", budget.high))
            .arg(format!("--property=MemoryMax={}", budget.max))
            .arg(format!("--property=MemorySwapMax={}", budget.swap))
            .arg(format!("--property=TasksMax={TASKS}"))
            .args(["--", "/usr/bin/sleep", "8"]);
        let mut anchor = Self(gizlet_base::process::isolate_child(&mut cmd).spawn()?);
        let deadline = Instant::now() + Duration::from_secs(3);
        let proc = format!("/proc/{}/cgroup", anchor.0.id());
        let expected = format!("0::/system.slice/{UNIT}\n");
        while Instant::now() < deadline {
            if let Some(status) = anchor.0.try_wait()? {
                return Err(io::Error::other(format!("systemd-run failed: {status}")));
            }
            if fs::read_to_string(&proc)? == expected {
                return Ok(anchor);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "systemd did not place the XFCE scope",
        ))
    }
}

impl Drop for Anchor {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Scope {
    ino: u64,
    killer: File,
    budget: Budget,
    start: Instant,
    pressure: Pressure,
    published: &'static str,
    finished: bool,
}

impl Scope {
    fn start(cmd: &mut Command, notice: &mut Notice) -> io::Result<(Self, Child)> {
        let dir = Path::new(SCOPE);
        if dir.try_exists()? {
            *notice = Notice::Busy;
            return Err(io::Error::other("previous XFCE scope still exists"));
        }
        let mut stats = std::mem::MaybeUninit::<libc::statfs>::uninit();
        // SAFETY: statfs initializes the structure on success only.
        let unified = unsafe {
            libc::statfs(c"/sys/fs/cgroup".as_ptr(), stats.as_mut_ptr()) == 0
                && stats.assume_init().f_type == libc::CGROUP2_SUPER_MAGIC
        };
        if !unified || !Path::new("/run/systemd/system").is_dir() || !Path::new(SLICE).is_dir() {
            return Err(io::Error::other("XFCE requires systemd and cgroup v2"));
        }
        let controllers = fs::read_to_string(Path::new(ROOT).join("cgroup.controllers"))?;
        if !controllers_available(&controllers) {
            return Err(io::Error::other("missing memory or pids controller"));
        }
        let (available, swap) = memory()?;
        let budget = Budget::new(available, swap).ok_or_else(|| {
            *notice = Notice::LowMemory;
            io::Error::other("insufficient memory for XFCE and Launcher recovery")
        })?;
        *notice = Notice::Limits;
        let anchor = Anchor::open(budget)?;
        let mut scope = Self {
            ino: fs::metadata(dir)?.ino(),
            killer: writable(dir.join("cgroup.kill"))?,
            budget,
            start: Instant::now(),
            pressure: Pressure::default(),
            published: "",
            finished: false,
        };
        verify(dir, budget)?;
        let desktop = dir.join("desktop");
        fs::create_dir(&desktop)?;
        set(&desktop, "cgroup.procs", anchor.0.id())?;
        if fs::read_to_string(format!("/proc/{}/cgroup", anchor.0.id()))? != DESKTOP {
            return Err(io::Error::other("wrong XFCE anchor membership"));
        }
        // cgroup v2's no-internal-process rule: enable only after moving the
        // anchor out of the root, and never chown the subtree to the app.
        set(dir, "cgroup.subtree_control", "+memory +pids")?;
        set(&desktop, "memory.low", RESERVE)?;
        check(&desktop, "memory.low", RESERVE)?;
        check(&desktop, "memory.oom.group", 0)?;
        groups::check_support(dir, budget)?;
        verify(dir, budget)?;
        events(dir)?;
        number(dir, "memory.current")?;
        number(dir, "memory.swap.current")?;
        if !populated(dir)? || PidFd::open(anchor.0.id()).is_none() {
            return Err(io::Error::other("XFCE process tracking unavailable"));
        }
        // The supervisor is the only delegate. Refuse a subtree writable
        // by the desktop, including group access via a hardware group.
        for path in [dir, &desktop] {
            for name in [
                ".",
                "cgroup.procs",
                "cgroup.subtree_control",
                "cgroup.kill",
                "memory.max",
                "memory.high",
                "memory.swap.max",
                "pids.max",
            ] {
                let meta = fs::metadata(path.join(name))?;
                if meta.uid() != 0 || meta.mode() & 0o022 != 0 {
                    return Err(io::Error::other(format!("unsafe cgroup permissions on {name}")));
                }
            }
        }
        if memory()?.0 < budget.max + budget.swap + 96 * super::xfce_policy::MIB {
            *notice = Notice::LowMemory;
            return Err(io::Error::other("XFCE host headroom fell during setup"));
        }
        scope.publish("normal")?;
        gizlet_packages::permissions::write_private(
            Path::new(OWNER),
            format!("{} {}", std::process::id(), scope.ino).as_bytes(),
        )?;
        let procs = writable(desktop.join("cgroup.procs"))?;
        cmd.env("GIZLET_XFCE_GUARD", "1").env("GIZLET_XFCE_CGROUP", SCOPE);
        // SAFETY: only async-signal-safe syscalls with fixed buffers below.
        // The pre-opened cgroup fd is CLOEXEC, including on the original CLI
        // wrapper, which still performs the normal namespace + UID drop.
        unsafe {
            cmd.pre_exec(move || enter_desktop(&procs));
        }
        eprintln!("gizlet: verified XFCE {budget:?}, tasks={TASKS}, available={available}");
        *notice = Notice::Failed;
        let child = spawn(cmd)?;
        drop(anchor);
        Ok((scope, child))
    }

    fn publish(&mut self, token: &'static str) -> io::Result<()> {
        if self.published != token {
            gizlet_base::write_readable(Path::new(XFCE_PRESSURE), token.as_bytes())?;
            self.published = token;
        }
        Ok(())
    }

    fn tick(&mut self, session: &mut groups::Session) -> io::Result<Option<Notice>> {
        let dir = Path::new(SCOPE);
        if fs::metadata(dir)?.ino() != self.ino {
            return Err(io::Error::other("XFCE scope disappeared"));
        }
        verify(dir, self.budget)?;
        let current = number(dir, "memory.current")?;
        let events = events(dir)?;
        let (available, _) = memory()?;
        if !session.update(dir)? {
            return Ok(Some(Notice::Critical));
        }
        // Ranking all worker RSS values on an idle desktop would add a
        // second /proc walk every 200 ms. Only rank when reclaim is due.
        let elapsed = self.start.elapsed();
        let victim = if self.pressure.may_reclaim(elapsed) {
            session.largest()?
        } else {
            None
        };
        let action = self
            .pressure
            .sample(elapsed, self.budget, current, available, events, victim.is_some());
        let token = match action {
            Action::Normal => "normal",
            Action::Warn => "high",
            Action::Reclaim => {
                if let Some(group) = victim {
                    group.kill()?;
                }
                "reclaimed"
            }
            Action::Reclaimed => "reclaimed",
            Action::Exit => return Ok(Some(Notice::Pressure)),
        };
        if self.published != token {
            eprintln!("gizlet: XFCE {token} current={current} available={available} events={events:?}");
            self.publish(token)?;
        }
        Ok(None)
    }

    fn finish(&mut self, app: &mut Child) -> io::Result<(ExitStatus, bool)> {
        let started = Instant::now();
        let _ = self.publish("exiting");
        // setsid(), daemonisation, PID namespaces and D-Bus activation are
        // immaterial here. Signal every leaf, then kill the whole hierarchy
        // atomically, including forks after the snapshot. One shared deadline.
        signal_all(self.ino);
        let mut forced = false;
        loop {
            if let Some(status) = app.try_wait()? {
                if drained(self.ino)? {
                    self.finished = true;
                    eprintln!("gizlet: XFCE empty after {:?}, forced={forced}", started.elapsed());
                    return Ok((status, forced));
                }
            }
            if !forced && started.elapsed() >= KILL_AFTER {
                forced = true;
                if !drained(self.ino)? {
                    self.killer.write_all(b"1")?;
                }
            }
            if started.elapsed() >= KILL_AFTER + DRAIN {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "XFCE scope has not drained"));
            }
            std::thread::sleep(INPUT_WAIT);
        }
    }
}

fn enter_desktop(procs: &File) -> io::Result<()> {
    // Writing zero always moves the caller. Verify what the kernel reports
    // about THIS process before executing even the privilege-drop wrapper.
    let mut buf = [0u8; 256];
    unsafe {
        if libc::write(procs.as_raw_fd(), b"0".as_ptr().cast(), 1) != 1 {
            return Err(io::Error::last_os_error());
        }
        let fd = libc::open(c"/proc/self/cgroup".as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let n = libc::read(fd, buf.as_mut_ptr().cast(), buf.len());
        libc::close(fd);
        if n != DESKTOP.len() as isize || &buf[..DESKTOP.len()] != DESKTOP.as_bytes() {
            return Err(io::Error::from_raw_os_error(libc::EPERM));
        }
    }
    Ok(())
}

fn drained(ino: u64) -> io::Result<bool> {
    let dir = Path::new(SCOPE);
    match fs::metadata(dir) {
        Ok(meta) if meta.ino() == ino => match populated(dir) {
            Ok(value) => Ok(!value),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(!dir.try_exists()?),
            Err(e) => Err(e),
        },
        Ok(_) => Ok(true), // the old cgroup can be removed only when empty
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e),
    }
}

fn signal_all(ino: u64) {
    if drained(ino).unwrap_or(false) {
        return;
    }
    let Ok(entries) = fs::read_dir(SCOPE) else { return };
    for entry in entries.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())) {
        let dir = entry.path();
        let Ok(pids) = fs::read_to_string(dir.join("cgroup.procs")) else {
            continue;
        };
        let expected = format!("0::/system.slice/{UNIT}/{}\n", entry.file_name().to_string_lossy());
        for pid in pids.lines().filter_map(|line| line.parse::<u32>().ok()) {
            let Some(fd) = PidFd::open(pid) else { continue };
            if !fs::read_to_string(format!("/proc/{pid}/cgroup")).is_ok_and(|s| s == expected) {
                continue;
            }
            for signal in [libc::SIGTERM, libc::SIGCONT] {
                // A PID reused between the snapshot and the signal cannot
                // redirect a pidfd signal to another task.
                unsafe {
                    libc::syscall(
                        libc::SYS_pidfd_send_signal,
                        fd.0,
                        signal,
                        std::ptr::null::<libc::siginfo_t>(),
                        0u32,
                    );
                }
            }
        }
    }
}

fn clear_state() {
    let _ = fs::remove_file(XFCE_PRESSURE);
    let _ = fs::remove_file(OWNER);
}

impl Drop for Scope {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.killer.write_all(b"1");
            let until = Instant::now() + DRAIN;
            while Instant::now() < until && !drained(self.ino).unwrap_or(false) {
                std::thread::sleep(INPUT_WAIT);
            }
        }
        if self.finished || drained(self.ino).unwrap_or(false) {
            clear_state();
        }
    }
}

/// Invoked from the boot session only after reaping this exact supervisor.
/// A new or stale unit with the same public name is never a cleanup target.
pub(crate) fn recover(supervisor: u32) {
    let Ok(owner) = fs::read_to_string(OWNER) else { return };
    let Some((pid, ino)) = owner.split_once(' ') else {
        return;
    };
    let Ok(ino) = ino.parse::<u64>() else { return };
    if pid.parse::<u32>().ok() != Some(supervisor) {
        return;
    }
    if !drained(ino).unwrap_or(false) {
        if let Ok(mut killer) = writable(Path::new(SCOPE).join("cgroup.kill")) {
            if fs::metadata(SCOPE).is_ok_and(|meta| meta.ino() == ino) {
                let _ = killer.write_all(b"1");
            }
        }
        let deadline = Instant::now() + DRAIN;
        while Instant::now() < deadline && !drained(ino).unwrap_or(false) {
            std::thread::sleep(INPUT_WAIT);
        }
    }
    let notice = if drained(ino).unwrap_or(false) {
        clear_state();
        Notice::Forced
    } else {
        Notice::Cleanup
    };
    Paths::system().record_xfce_notice(notice);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_an_actual_ordinary_cli_privilege_drop_before_contacting_systemd() {
        let executable = std::env::current_exe().unwrap();
        let mut entry = Command::new("/bin/false");
        entry.env("GIZLET_APP_ID", XFCE_ID);
        assert!(!is_wrapped_app(&entry).unwrap());
        let user = gizlet_base::users::Credentials {
            uid: 20100,
            gid: 20100,
            groups: vec![1000],
            umask: Some(gizlet_base::users::APP_UMASK),
            capabilities: None,
        };
        let mut genuine = user.wrap(&entry, &executable);
        assert!(is_wrapped_app(&genuine).unwrap());
        genuine.env("GIZLET_APP_ID", "io.other.app");
        assert!(!is_wrapped_app(&genuine).unwrap());
        assert!(!is_wrapped_app(&user.wrap(&entry, Path::new("/bin/sh"))).unwrap());
        let root = gizlet_base::users::Credentials { uid: 0, gid: 0, ..user };
        assert!(!is_wrapped_app(&root.wrap(&entry, &executable)).unwrap());
    }

    #[test]
    fn client_paths_match_the_guarded_identity() {
        assert_eq!(UNIT, format!("gizlet-app-{XFCE_ID}.scope"));
        assert_eq!(SCOPE, format!("{SLICE}/{UNIT}"));
        assert_eq!(DESKTOP, format!("0::{}/desktop\n", SCOPE.strip_prefix(ROOT).unwrap()));
    }
}
