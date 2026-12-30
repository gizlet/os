//! Subprocess isolation and bounded synchronous execution helpers.
//!
//! Graphical processes such as `gizlet-launcher` keep DRM/Mesa device file
//! descriptors (e.g. `/dev/dri/renderD128`) open without `O_CLOEXEC`. Any child
//! process spawned without clearing inherited file descriptors >= 3—or that
//! outlives a short-lived launcher exit—pins that DRM client and ~35 MiB of
//! unreclaimable GPU GEM buffers until the child exits.
//!
//! This module provides:
//! - [`isolate_fds`]: sets `FD_CLOEXEC` on all descriptors >= 3 in `pre_exec`
//!   for intentionally detached/backgrounded children.
//! - [`isolate_child`] / [`isolate_scoped_child`]: additionally bind child
//!   lifetime to the spawning parent thread via `PR_SET_PDEATHSIG(SIGKILL)` on
//!   Linux (and optionally isolate into a dedicated process group so timeouts
//!   or shutdown kill the entire descendant tree).
//! - [`run_status_for_with`] / [`run_for_with`]: single-thread `poll(2)` +
//!   Linux `pidfd_open` runner with bounded deadline, optional EOF-pipe stdin
//!   (needed by BlueZ `btmgmt` whose `epoll_ctl` rejects `/dev/null` with
//!   `EPERM`), and [`ChildTracker`] cancellation on worker shutdown.

use std::io::Read;
use std::process::{Child, Command, ExitStatus, Stdio};
#[cfg(unix)]
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Controls how a spawned child's lifetime relates to its spawning parent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChildLifecycle {
    /// Close inherited extra descriptors (>= 3) at `exec`, but do not bind
    /// lifetime to the spawning thread/process. Use for intentionally detached
    /// daemons, backgrounded apps, and `--no-block` service requests.
    Detached,
    /// Close extra descriptors (>= 3) and terminate the child (`SIGKILL`) on
    /// parent thread/process exit (`PR_SET_PDEATHSIG` on Linux). Only use when
    /// the spawning thread synchronously waits for the child.
    BoundToParent,
    /// Like [`ChildLifecycle::BoundToParent`], and additionally moves the child
    /// into its own process group (`setpgid(0, 0)`) so timeouts and shutdowns
    /// terminate the entire child process tree via [`kill_process_group`].
    ScopedToParent,
}

/// Standard input mode for [`run_status_for_with`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StdinMode {
    /// Redirect standard input to `/dev/null` (`Stdio::null()`).
    Null,
    /// Provide a pipe whose write end is closed immediately after `spawn()`,
    /// giving tools that attach `epoll` to fd 0 (such as BlueZ `btmgmt`) a
    /// pollable fd at immediate EOF instead of `/dev/null` (`EPERM`).
    EofPipe,
}

/// Tracks active scoped child process groups so worker shutdown (e.g. when
/// `gizlet-launcher` exits to hand the display to an app) can cancel and kill
/// in-flight probes immediately.
#[derive(Default)]
pub struct ChildTracker {
    #[cfg(unix)]
    state: Mutex<TrackerState>,
    #[cfg(not(unix))]
    shutting_down: std::sync::atomic::AtomicBool,
}

#[cfg(unix)]
#[derive(Default)]
struct TrackerState {
    shutting_down: bool,
    active_pgids: Vec<u32>,
}

impl ChildTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_shutting_down(&self) -> bool {
        #[cfg(unix)]
        {
            self.state.lock().unwrap_or_else(|e| e.into_inner()).shutting_down
        }
        #[cfg(not(unix))]
        {
            self.shutting_down.load(std::sync::atomic::Ordering::Acquire)
        }
    }

    /// Marks the tracker as shutting down and kills every active tracked child
    /// process group immediately while holding the tracker lock so no tracked
    /// PID can be reaped and recycled concurrently.
    pub fn cancel_all(&self) {
        #[cfg(unix)]
        {
            let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
            g.shutting_down = true;
            for &pid in &g.active_pgids {
                kill_process_group(pid);
            }
        }
        #[cfg(not(unix))]
        {
            self.shutting_down.store(true, std::sync::atomic::Ordering::Release);
        }
    }

    #[cfg(unix)]
    fn register(&self, child: &mut Child, program: &str) -> Result<(), String> {
        let pid = child.id();
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if g.shutting_down {
            drop(g);
            kill_process_group(pid);
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{program} cancelled"));
        }
        g.active_pgids.push(pid);
        Ok(())
    }

    #[cfg(unix)]
    fn try_wait_and_untrack(&self, child: &mut Child) -> std::io::Result<Option<ExitStatus>> {
        let pid = child.id();
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let res = child.try_wait();
        if matches!(res, Ok(Some(_)) | Err(_)) {
            g.active_pgids.retain(|&p| p != pid);
        }
        res
    }

    #[cfg(unix)]
    fn kill_and_wait(&self, child: &mut Child, already_reaped: bool) {
        let pid = child.id();
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        kill_process_group(pid);
        g.active_pgids.retain(|&p| p != pid);
        drop(g);
        if !already_reaped {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(unix)]
thread_local! {
    static WORKER_TRACKER: std::cell::RefCell<Option<std::sync::Arc<ChildTracker>>> =
        const { std::cell::RefCell::new(None) };
}

/// Restores the thread-local [`ChildTracker`] when a worker scope exits.
pub struct TrackerScope {
    #[cfg(unix)]
    prev: Option<std::sync::Arc<ChildTracker>>,
}

impl Drop for TrackerScope {
    fn drop(&mut self) {
        #[cfg(unix)]
        WORKER_TRACKER.with(|slot| {
            *slot.borrow_mut() = self.prev.take();
        });
    }
}

/// Installs `tracker` as the current thread's [`ChildTracker`] for the
/// lifetime of the returned guard.
pub fn enter_tracker(tracker: std::sync::Arc<ChildTracker>) -> TrackerScope {
    #[cfg(unix)]
    {
        let prev = WORKER_TRACKER.with(|slot| slot.borrow_mut().replace(tracker));
        TrackerScope { prev }
    }
    #[cfg(not(unix))]
    {
        let _ = tracker;
        TrackerScope {}
    }
}

/// Returns the [`ChildTracker`] bound to the current worker thread, if any.
pub fn current_tracker() -> Option<std::sync::Arc<ChildTracker>> {
    #[cfg(unix)]
    {
        WORKER_TRACKER.with(|slot| slot.borrow().clone())
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Sets `FD_CLOEXEC` on all file descriptors >= `first_fd` so `execve` closes
/// them automatically in the child while keeping `std::process::Command`'s
/// internal `exec`-error pipe working until `execve` succeeds.
///
/// SAFETY: Must be async-signal-safe when called inside `CommandExt::pre_exec`
/// (performs only raw syscalls and stack-buffered I/O; zero heap allocations).
#[cfg(unix)]
pub fn close_extra_fds_from(first_fd: libc::c_int) {
    #[cfg(target_os = "linux")]
    {
        // Linux 5.11+ sets FD_CLOEXEC across [first_fd, UINT_MAX] in O(open fds).
        let rc = unsafe {
            libc::syscall(
                libc::SYS_close_range,
                first_fd as libc::c_uint,
                libc::c_uint::MAX,
                libc::CLOSE_RANGE_CLOEXEC,
            )
        };
        if rc == 0 {
            return;
        }
        // Fallback for older kernels / restricted seccomp without CLOSE_RANGE_CLOEXEC.
        if set_cloexec_via_proc_fd(first_fd) {
            return;
        }
    }
    set_cloexec_rlimit_loop(first_fd);
}

#[cfg(target_os = "linux")]
fn parse_decimal_fd(name: &[u8]) -> Option<libc::c_int> {
    if name.is_empty() {
        return None;
    }
    let mut val: libc::c_int = 0;
    for &b in name {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val.checked_mul(10)?.checked_add(libc::c_int::from(b - b'0'))?;
    }
    Some(val)
}

#[cfg(target_os = "linux")]
fn set_cloexec_via_proc_fd(first_fd: libc::c_int) -> bool {
    let dir_fd = unsafe {
        libc::open(
            c"/proc/self/fd".as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if dir_fd < 0 {
        return false;
    }
    // 8-byte aligned stack buffer for linux_dirent64 entries (zero malloc).
    let mut buf = [0u64; 512];
    loop {
        let n = unsafe {
            libc::syscall(
                libc::SYS_getdents64,
                dir_fd,
                buf.as_mut_ptr(),
                std::mem::size_of_val(&buf),
            )
        };
        if n < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            unsafe { libc::close(dir_fd) };
            return false;
        }
        if n == 0 {
            break;
        }
        let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), n as usize) };
        let mut pos = 0usize;
        // struct linux_dirent64: d_ino (8) + d_off (8) + d_reclen (2) + d_type (1) + d_name[]
        while pos + 19 <= bytes.len() {
            let reclen = u16::from_ne_bytes([bytes[pos + 16], bytes[pos + 17]]) as usize;
            if reclen < 19 || pos + reclen > bytes.len() {
                break;
            }
            let name_field = &bytes[pos + 19..pos + reclen];
            let name_len = name_field.iter().position(|&b| b == 0).unwrap_or(name_field.len());
            if let Some(fd) = parse_decimal_fd(&name_field[..name_len]) {
                if fd >= first_fd && fd != dir_fd {
                    unsafe {
                        let flags = libc::fcntl(fd, libc::F_GETFD);
                        if flags >= 0 && (flags & libc::FD_CLOEXEC) == 0 {
                            let _ = libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
                        }
                    }
                }
            }
            pos += reclen;
        }
    }
    unsafe { libc::close(dir_fd) };
    true
}

#[cfg(unix)]
fn set_cloexec_rlimit_loop(first_fd: libc::c_int) {
    let mut rl = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    let limit = if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut rl) } == 0
        && rl.rlim_cur != libc::RLIM_INFINITY
    {
        (rl.rlim_cur as usize).min(65_536) as libc::c_int
    } else {
        10_240
    };
    for fd in first_fd..limit {
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags >= 0 && (flags & libc::FD_CLOEXEC) == 0 {
                let _ = libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
            }
        }
    }
}

/// Configures `cmd` with Unix FD isolation (`close_extra_fds_from(3)`) and
/// the requested [`ChildLifecycle`].
pub fn isolate(cmd: &mut Command, lifecycle: ChildLifecycle) -> &mut Command {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let parent_pid = unsafe { libc::getpid() };
        // SAFETY: closure runs between fork() and execve() and performs only
        // async-signal-safe syscalls without heap allocation.
        unsafe {
            cmd.pre_exec(move || {
                close_extra_fds_from(3);
                if lifecycle == ChildLifecycle::ScopedToParent && libc::setpgid(0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                #[cfg(target_os = "linux")]
                if matches!(
                    lifecycle,
                    ChildLifecycle::BoundToParent | ChildLifecycle::ScopedToParent
                ) {
                    if libc::prctl(
                        libc::PR_SET_PDEATHSIG,
                        libc::SIGKILL as libc::c_ulong,
                        0 as libc::c_ulong,
                        0 as libc::c_ulong,
                        0 as libc::c_ulong,
                    ) != 0
                    {
                        return Err(std::io::Error::last_os_error());
                    }
                    // Close the race window if the spawning parent died between fork() and prctl().
                    if libc::getppid() != parent_pid {
                        libc::raise(libc::SIGKILL);
                        libc::_exit(128 + libc::SIGKILL);
                    }
                }
                #[cfg(not(target_os = "linux"))]
                let _ = parent_pid;
                Ok(())
            });
        }
    }
    #[cfg(not(unix))]
    let _ = lifecycle;
    cmd
}

#[cfg(unix)]
thread_local! {
    static NO_FORK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// From now on, bounded children this thread runs (via [`run_status_for_with`],
/// [`isolate_child`], or [`isolate_scoped_child`]) are spawned with
/// [`spawn_without_fork`]. For worker threads that run short helpers inside the
/// drawing Launcher, such as its device snapshot and volume workers.
pub fn spawn_without_fork_on_this_thread() {
    #[cfg(unix)]
    NO_FORK.with(|f| f.set(true));
}

/// Whether [`spawn_without_fork_on_this_thread`] was called on this thread.
pub fn spawns_without_fork() -> bool {
    #[cfg(unix)]
    return NO_FORK.with(std::cell::Cell::get);
    #[cfg(not(unix))]
    false
}

/// Prepares `cmd` for a short child that the caller waits for and kills on its
/// deadline, spawned without `fork()`.
///
/// A `pre_exec` hook (as [`isolate`] sets) makes `std` fork the whole process,
/// copying its page tables while every other thread waits on the memory map:
/// the Launcher's frame stalled 10–20 ms each time its 4 s device poll ran
/// `amixer`, `pw-dump` or `gizlet-usb-mode`. Without a hook `std` uses
/// `posix_spawn`, which shares memory until `execve` (vfork). Descriptors >= 3
/// get `FD_CLOEXEC` in this process instead, so the child still inherits none of
/// them (DRM/Mesa opens its device without it); with `scoped` the child leads
/// its own process group, as [`isolate_scoped_child`] does. There is no
/// `PR_SET_PDEATHSIG`: the waiting caller kills the child at its deadline and
/// [`ChildTracker`] at shutdown, so use this only for such bounded children.
/// Marking this process's descriptors is fine in the Launcher, which never
/// hands one to a child on purpose; a process that clears `FD_CLOEXEC` to pass
/// a descriptor on (`gizlet run`, `service exec`) must not use it.
pub fn spawn_without_fork(cmd: &mut Command, scoped: bool) -> &mut Command {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        close_extra_fds_from(3);
        if scoped {
            cmd.process_group(0);
        }
    }
    #[cfg(not(unix))]
    let _ = scoped;
    cmd
}

/// Isolates inherited descriptors (>= 3) for intentionally detached children.
pub fn isolate_fds(cmd: &mut Command) -> &mut Command {
    isolate(cmd, ChildLifecycle::Detached)
}

/// Isolates inherited descriptors (>= 3) and binds child lifetime to the
/// spawning parent thread via `PR_SET_PDEATHSIG(SIGKILL)` (on Linux).
///
/// On threads that opted into [`spawn_without_fork_on_this_thread`], delegates
/// to [`spawn_without_fork`] so short helpers (such as `amixer`, `pw-dump`, or
/// `systemctl`) do not fork the Launcher's page tables and stall audio/UI.
pub fn isolate_child(cmd: &mut Command) -> &mut Command {
    if spawns_without_fork() {
        return spawn_without_fork(cmd, false);
    }
    isolate(cmd, ChildLifecycle::BoundToParent)
}

/// Isolates descriptors (>= 3), binds lifetime to the spawning parent, and
/// moves the child into its own process group (`setpgid(0, 0)`).
///
/// Delegates to [`spawn_without_fork`] with `scoped = true` on threads that
/// opted into [`spawn_without_fork_on_this_thread`].
pub fn isolate_scoped_child(cmd: &mut Command) -> &mut Command {
    if spawns_without_fork() {
        return spawn_without_fork(cmd, true);
    }
    isolate(cmd, ChildLifecycle::ScopedToParent)
}

/// Sends `SIGKILL` to the entire process group led by `pid`.
pub fn kill_process_group(pid: u32) {
    #[cfg(unix)]
    if pid > 0 && pid <= i32::MAX as u32 {
        unsafe {
            libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    let _ = pid;
}

#[cfg(unix)]
fn set_nonblocking(fd: libc::c_int) {
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags >= 0 {
            let _ = libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
}

#[cfg(unix)]
fn drain_nonblocking(file: &mut impl Read, buf: &mut Vec<u8>) -> bool {
    let mut chunk = [0u8; 16 * 1024];
    loop {
        match file.read(&mut chunk) {
            Ok(0) => return false,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return true,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return false,
        }
    }
}

/// Removes terminal escape sequences.
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// Runs `program args` and returns `(status, stdout, stderr)` when it finishes
/// within `limit`, isolating descriptors, parent lifetime, and process group.
#[cfg(unix)]
pub fn run_status_for_with(
    limit: Duration,
    program: &str,
    args: &[&str],
    stdin: StdinMode,
    tracker: Option<&ChildTracker>,
) -> Result<(ExitStatus, String, String), String> {
    use std::os::fd::AsRawFd;

    if tracker.is_some_and(ChildTracker::is_shutting_down) {
        return Err(format!("{program} cancelled"));
    }

    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(match stdin {
            StdinMode::Null => Stdio::null(),
            StdinMode::EofPipe => Stdio::piped(),
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if spawns_without_fork() {
        spawn_without_fork(&mut cmd, true);
    } else {
        isolate_scoped_child(&mut cmd);
    }

    let mut child = cmd.spawn().map_err(|e| format!("{program}: {e}"))?;
    // Closing the write end immediately gives EofPipe callers a pollable fd at EOF.
    drop(child.stdin.take());

    if let Some(t) = tracker {
        t.register(&mut child, program)?;
    }

    struct ActiveGuard<'a> {
        child: Child,
        tracker: Option<&'a ChildTracker>,
        reaped: bool,
    }
    impl Drop for ActiveGuard<'_> {
        fn drop(&mut self) {
            if !self.reaped {
                if let Some(t) = self.tracker {
                    t.kill_and_wait(&mut self.child, false);
                } else {
                    kill_process_group(self.child.id());
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                }
                self.reaped = true;
            }
        }
    }

    let mut guard = ActiveGuard { child, tracker, reaped: false };
    let mut stdout = guard.child.stdout.take();
    let mut stderr = guard.child.stderr.take();
    if let Some(ref f) = stdout {
        set_nonblocking(f.as_raw_fd());
    }
    if let Some(ref f) = stderr {
        set_nonblocking(f.as_raw_fd());
    }

    #[cfg(target_os = "linux")]
    struct PidFd(libc::c_int);
    #[cfg(target_os = "linux")]
    impl Drop for PidFd {
        fn drop(&mut self) {
            if self.0 >= 0 {
                unsafe { libc::close(self.0) };
            }
        }
    }
    #[cfg(target_os = "linux")]
    let mut pidfd = {
        let fd = unsafe {
            libc::syscall(libc::SYS_pidfd_open, guard.child.id() as libc::pid_t, 0 as libc::c_uint)
        };
        (fd >= 0).then(|| PidFd(fd as libc::c_int))
    };

    let mut out_bytes = Vec::new();
    let mut err_bytes = Vec::new();
    let mut exit_status = None;
    let deadline = Instant::now() + limit;

    while stdout.is_some() || stderr.is_some() || exit_status.is_none() {
        let now = Instant::now();
        if now >= deadline {
            if let Some(t) = guard.tracker {
                t.kill_and_wait(&mut guard.child, guard.reaped);
            } else {
                kill_process_group(guard.child.id());
                if !guard.reaped {
                    let _ = guard.child.kill();
                    let _ = guard.child.wait();
                }
            }
            guard.reaped = true;
            if tracker.is_some_and(ChildTracker::is_shutting_down) {
                return Err(format!("{program} cancelled"));
            }
            return Err(format!("{program} did not finish in {} s", limit.as_secs()));
        }
        let rem_ms = deadline.saturating_duration_since(now).as_millis().min(i32::MAX as u128) as i32;

        let mut fds = [libc::pollfd { fd: -1, events: 0, revents: 0 }; 3];
        let mut nfds: usize = 0;
        let out_idx = stdout.as_ref().map(|f| {
            let i = nfds;
            fds[i] = libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            nfds += 1;
            i
        });
        let err_idx = stderr.as_ref().map(|f| {
            let i = nfds;
            fds[i] = libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            nfds += 1;
            i
        });
        // Defer polling/reaping the leader until stdout and stderr both hit EOF:
        // keeping the leader as an unreaped zombie keeps its PGID pinned against
        // PID reuse and keeps `tracker` aware of descendants still holding pipes.
        #[cfg(target_os = "linux")]
        if exit_status.is_none() && stdout.is_none() && stderr.is_none() {
            if let Some(ref p) = pidfd {
                fds[nfds] = libc::pollfd { fd: p.0, events: libc::POLLIN, revents: 0 };
                nfds += 1;
            }
        }

        let timeout = if nfds == 0 { rem_ms.min(5).max(1) } else { rem_ms.max(1) };

        if nfds > 0 {
            let rc = unsafe { libc::poll(fds.as_mut_ptr(), nfds as libc::nfds_t, timeout) };
            if rc < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
        } else {
            std::thread::sleep(Duration::from_millis(timeout as u64));
        }

        if let Some(i) = out_idx {
            if fds[i].revents != 0 {
                if let Some(ref mut f) = stdout {
                    if !drain_nonblocking(f, &mut out_bytes) {
                        stdout = None;
                    }
                }
            }
        }
        if let Some(i) = err_idx {
            if fds[i].revents != 0 {
                if let Some(ref mut f) = stderr {
                    if !drain_nonblocking(f, &mut err_bytes) {
                        stderr = None;
                    }
                }
            }
        }
        let check_exit = exit_status.is_none() && stdout.is_none() && stderr.is_none();
        if check_exit {
            let waited = if let Some(t) = guard.tracker {
                t.try_wait_and_untrack(&mut guard.child)
            } else {
                guard.child.try_wait()
            };
            match waited {
                Ok(Some(status)) => {
                    guard.reaped = true;
                    exit_status = Some(status);
                    #[cfg(target_os = "linux")]
                    {
                        pidfd = None;
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    guard.reaped = true;
                    return Err(format!("{program}: {e}"));
                }
            }
        }
    }

    if tracker.is_some_and(ChildTracker::is_shutting_down) {
        return Err(format!("{program} cancelled"));
    }
    let status = exit_status.unwrap();
    let out = String::from_utf8_lossy(&out_bytes).into_owned();
    let err = String::from_utf8_lossy(&err_bytes).into_owned();
    Ok((status, out, err))
}

#[cfg(not(unix))]
pub fn run_status_for_with(
    limit: Duration,
    program: &str,
    args: &[&str],
    stdin: StdinMode,
    tracker: Option<&ChildTracker>,
) -> Result<(ExitStatus, String, String), String> {
    if tracker.is_some_and(ChildTracker::is_shutting_down) {
        return Err(format!("{program} cancelled"));
    }
    let mut child = Command::new(program)
        .args(args)
        .stdin(match stdin {
            StdinMode::Null => Stdio::null(),
            StdinMode::EofPipe => Stdio::piped(),
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{program}: {e}"))?;
    drop(child.stdin.take());
    let drain = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut text = String::new();
            if let Some(mut p) = pipe {
                let mut bytes = Vec::new();
                let _ = p.read_to_end(&mut bytes);
                text = String::from_utf8_lossy(&bytes).into_owned();
            }
            text
        })
    };
    let out = drain(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let err = drain(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let start = Instant::now();
    let status = loop {
        if tracker.is_some_and(ChildTracker::is_shutting_down) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{program} cancelled"));
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() < limit => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{program} did not finish in {} s", limit.as_secs()));
            }
            Err(e) => return Err(format!("{program}: {e}")),
        }
    };
    let out = out.join().unwrap_or_default();
    let err = err.join().unwrap_or_default();
    Ok((status, out, err))
}

pub fn run_status_for(
    limit: Duration,
    program: &str,
    args: &[&str],
) -> Result<(ExitStatus, String, String), String> {
    run_status_for_with(limit, program, args, StdinMode::Null, current_tracker().as_deref())
}

/// Runs `program args` and returns its stdout when it exits successfully
/// within `limit`, using the given [`StdinMode`] and optional [`ChildTracker`].
pub fn run_for_with(
    limit: Duration,
    program: &str,
    args: &[&str],
    stdin: StdinMode,
    tracker: Option<&ChildTracker>,
) -> Result<String, String> {
    let (status, out, err) = run_status_for_with(limit, program, args, stdin, tracker)?;
    if status.success() {
        return Ok(out);
    }
    let msg = strip_ansi(if err.trim().is_empty() { out.trim() } else { err.trim() });
    Err(if msg.is_empty() { format!("{program} failed ({status})") } else { msg })
}

/// Whether the process `pid` runs, whoever it belongs to.
pub fn alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        if pid == 0 {
            return false;
        }
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM) }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn make_inheritable_pipe() -> (libc::c_int, libc::c_int) {
        let mut fds = [-1 as libc::c_int; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        // Explicitly clear FD_CLOEXEC to mimic Mesa/Panfrost opening /dev/dri/renderD128 without O_CLOEXEC.
        for fd in fds {
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
            assert!(flags >= 0);
            assert_eq!(unsafe { libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) }, 0);
        }
        (fds[0], fds[1])
    }

    #[cfg(unix)]
    #[test]
    fn children_do_not_inherit_non_cloexec_fds() {
        use std::os::fd::{FromRawFd, OwnedFd};

        for lifecycle in [
            ChildLifecycle::Detached,
            ChildLifecycle::BoundToParent,
            ChildLifecycle::ScopedToParent,
        ] {
            let (read_fd, write_fd) = make_inheritable_pipe();
            let mut cmd = Command::new("sh");
            cmd.args(["-c", "sleep 0.35"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            isolate(&mut cmd, lifecycle);
            let mut child = cmd.spawn().unwrap();
            // Drop both pipe ends in parent while child is still sleeping.
            unsafe {
                drop(OwnedFd::from_raw_fd(write_fd));
            }
            let read_owned = unsafe { OwnedFd::from_raw_fd(read_fd) };
            let mut pfd = libc::pollfd { fd: read_fd, events: libc::POLLIN, revents: 0 };
            let start = Instant::now();
            let rc = unsafe { libc::poll(&mut pfd, 1, 200) };
            assert!(
                rc > 0 && start.elapsed() < Duration::from_millis(150),
                "child ({lifecycle:?}) held inherited non-CLOEXEC fd open: poll={rc}, elapsed={:?}",
                start.elapsed()
            );
            assert!(
                child.try_wait().unwrap().is_none(),
                "child should still be sleeping when EOF arrived"
            );
            drop(read_owned);
            assert!(child.wait().unwrap().success());
        }
    }

    #[cfg(unix)]
    #[test]
    fn run_status_for_closes_non_cloexec_fds_and_kills_grandchild_group_on_timeout() {
        check_run_status_isolation(false);
    }

    #[cfg(unix)]
    #[test]
    fn isolate_child_without_fork_closes_non_cloexec_fds() {
        use std::os::fd::{FromRawFd, OwnedFd};

        std::thread::spawn(|| {
            spawn_without_fork_on_this_thread();
            assert!(spawns_without_fork());
            let (read_fd, write_fd) = make_inheritable_pipe();
            let mut cmd = Command::new("sh");
            cmd.args(["-c", "sleep 0.25"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            isolate_child(&mut cmd);
            // Unlike pre_exec-based fork(), spawn_without_fork marks descriptors
            // FD_CLOEXEC in the parent before spawning.
            let parent_flags = unsafe { libc::fcntl(write_fd, libc::F_GETFD) };
            assert!(
                parent_flags >= 0 && (parent_flags & libc::FD_CLOEXEC) != 0,
                "no-fork isolate_child should set FD_CLOEXEC in parent instead of using pre_exec"
            );
            let mut child = cmd.spawn().unwrap();
            unsafe {
                drop(OwnedFd::from_raw_fd(write_fd));
            }
            let read_owned = unsafe { OwnedFd::from_raw_fd(read_fd) };
            let mut pfd = libc::pollfd { fd: read_fd, events: libc::POLLIN, revents: 0 };
            let start = Instant::now();
            let rc = unsafe { libc::poll(&mut pfd, 1, 200) };
            assert!(
                rc > 0 && start.elapsed() < Duration::from_millis(150),
                "no-fork isolate_child leaked non-CLOEXEC fd: poll={rc}, elapsed={:?}",
                start.elapsed()
            );
            drop(read_owned);
            assert!(child.wait().unwrap().success());

            // Scoped variant must also create a dedicated process group without pre_exec.
            let mut scoped_cmd = Command::new("sh");
            scoped_cmd
                .args(["-c", "sleep 0.25"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            isolate_scoped_child(&mut scoped_cmd);
            let mut scoped_child = scoped_cmd.spawn().unwrap();
            let pid = scoped_child.id() as libc::pid_t;
            let pgid = unsafe { libc::getpgid(pid) };
            assert_eq!(pgid, pid, "no-fork isolate_scoped_child must place child in its own pgid");
            assert!(scoped_child.wait().unwrap().success());
        })
        .join()
        .unwrap();
        assert!(!spawns_without_fork());
    }

    #[cfg(unix)]
    #[test]
    fn run_status_for_without_fork_closes_fds_and_kills_group_on_timeout() {
        std::thread::spawn(|| {
            spawn_without_fork_on_this_thread();
            assert!(spawns_without_fork());
            check_run_status_isolation(true);
        })
        .join()
        .unwrap();
        assert!(!spawns_without_fork(), "the choice belongs to the thread that made it");
    }

    #[cfg(unix)]
    fn check_run_status_isolation(no_fork: bool) {
        use std::os::fd::{FromRawFd, OwnedFd};

        // 1) Verify run_status_for_with does not leak non-CLOEXEC FDs into the child.
        let (read_fd, write_fd) = make_inheritable_pipe();
        let read_owned = unsafe { OwnedFd::from_raw_fd(read_fd) };
        let write_owned = unsafe { OwnedFd::from_raw_fd(write_fd) };
        let tracker = std::sync::Arc::new(ChildTracker::new());
        let bg_tracker = std::sync::Arc::clone(&tracker);
        let handle = std::thread::spawn(move || {
            if no_fork {
                spawn_without_fork_on_this_thread();
            }
            run_status_for_with(
                Duration::from_secs(2),
                "sh",
                &["-c", "sleep 0.35"],
                StdinMode::Null,
                Some(&bg_tracker),
            )
        });
        std::thread::sleep(Duration::from_millis(60));
        drop(write_owned);
        let mut pfd = libc::pollfd { fd: read_fd, events: libc::POLLIN, revents: 0 };
        let start = Instant::now();
        let rc = unsafe { libc::poll(&mut pfd, 1, 200) };
        assert!(rc > 0 && start.elapsed() < Duration::from_millis(150));
        drop(read_owned);
        assert!(handle.join().unwrap().unwrap().0.success());

        // 2) Verify timeout kills the entire process group even when outer sh exited
        //    early while a backgrounded grandchild kept stdout open.
        let dir = crate::testing::temp(if no_fork { "process-pgid-timeout-nofork" } else { "process-pgid-timeout" });
        let pid_file = dir.join("grandchild.pid");
        let script = format!("sleep 30 & echo $! > \"{}\"", pid_file.display());
        let started = Instant::now();
        let err = run_status_for_with(
            Duration::from_millis(180),
            "sh",
            &["-c", &script],
            StdinMode::Null,
            None,
        )
        .unwrap_err();
        assert!(err.contains("did not finish"), "unexpected err: {err}");
        assert!(started.elapsed() < Duration::from_secs(2));
        let grandchild_pid: libc::pid_t = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let mut dead = false;
        for _ in 0..40 {
            if unsafe { libc::kill(grandchild_pid, 0) } != 0 {
                dead = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        if !dead {
            unsafe { libc::kill(grandchild_pid, libc::SIGKILL) };
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert!(dead, "timeout must kill background grandchild in process group");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn proc_fd_and_rlimit_fallbacks_set_cloexec() {
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

        let (r1, w1) = make_inheritable_pipe();
        let o_r1 = unsafe { OwnedFd::from_raw_fd(r1) };
        let o_w1 = unsafe { OwnedFd::from_raw_fd(w1) };
        assert!(set_cloexec_via_proc_fd(o_r1.as_raw_fd().min(o_w1.as_raw_fd())));
        assert_ne!(unsafe { libc::fcntl(o_r1.as_raw_fd(), libc::F_GETFD) } & libc::FD_CLOEXEC, 0);
        assert_ne!(unsafe { libc::fcntl(o_w1.as_raw_fd(), libc::F_GETFD) } & libc::FD_CLOEXEC, 0);

        let (r2, w2) = make_inheritable_pipe();
        let o_r2 = unsafe { OwnedFd::from_raw_fd(r2) };
        let o_w2 = unsafe { OwnedFd::from_raw_fd(w2) };
        set_cloexec_rlimit_loop(o_r2.as_raw_fd().min(o_w2.as_raw_fd()));
        assert_ne!(unsafe { libc::fcntl(o_r2.as_raw_fd(), libc::F_GETFD) } & libc::FD_CLOEXEC, 0);
        assert_ne!(unsafe { libc::fcntl(o_w2.as_raw_fd(), libc::F_GETFD) } & libc::FD_CLOEXEC, 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn bound_child_dies_on_parent_thread_exit_while_detached_survives() {
        use std::os::unix::process::ExitStatusExt;

        // BoundToParent / ScopedToParent must receive SIGKILL when spawning thread exits.
        for lifecycle in [ChildLifecycle::BoundToParent, ChildLifecycle::ScopedToParent] {
            let (tx, rx) = std::sync::mpsc::channel();
            let t = std::thread::spawn(move || {
                let mut cmd = Command::new("sleep");
                cmd.arg("30")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                isolate(&mut cmd, lifecycle);
                let child = cmd.spawn().unwrap();
                tx.send(child).unwrap();
            });
            let mut child = rx.recv().unwrap();
            t.join().unwrap();
            let deadline = Instant::now() + Duration::from_secs(2);
            let status = loop {
                if let Some(st) = child.try_wait().unwrap() {
                    break Some(st);
                }
                if Instant::now() >= deadline {
                    break None;
                }
                std::thread::sleep(Duration::from_millis(10));
            };
            if status.is_none() {
                let _ = child.kill();
                let _ = child.wait();
            }
            let st = status.expect("bound child must die when parent thread exits");
            assert_eq!(st.signal(), Some(libc::SIGKILL));
        }

        // Detached must NOT be killed when the spawning thread exits.
        let (tx, rx) = std::sync::mpsc::channel();
        let t = std::thread::spawn(move || {
            let mut cmd = Command::new("sleep");
            cmd.arg("30")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            isolate_fds(&mut cmd);
            let child = cmd.spawn().unwrap();
            tx.send(child).unwrap();
        });
        let mut child = rx.recv().unwrap();
        t.join().unwrap();
        std::thread::sleep(Duration::from_millis(100));
        let still_running = child.try_wait().unwrap().is_none();
        let _ = child.kill();
        let _ = child.wait();
        assert!(still_running, "detached child must survive spawning thread exit");
    }

    #[cfg(unix)]
    #[test]
    fn tracker_cancel_all_kills_in_flight_child_and_blocks_new_spawns() {
        let dir = crate::testing::temp("process-tracker-cancel");
        let pid_file = dir.join("child.pid");
        let script = format!("echo $$ > \"{}\"; exec sleep 30", pid_file.display());
        let tracker = std::sync::Arc::new(ChildTracker::new());
        let worker_tracker = std::sync::Arc::clone(&tracker);
        let handle = std::thread::spawn(move || {
            run_status_for_with(
                Duration::from_secs(10),
                "sh",
                &["-c", &script],
                StdinMode::Null,
                Some(&worker_tracker),
            )
        });
        let pid: libc::pid_t = loop {
            if let Ok(raw) = std::fs::read_to_string(&pid_file) {
                if let Ok(p) = raw.trim().parse() {
                    break p;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let cancel_started = Instant::now();
        tracker.cancel_all();
        let res = handle.join().unwrap();
        assert!(res.is_err());
        assert!(cancel_started.elapsed() < Duration::from_secs(2));
        assert_ne!(unsafe { libc::kill(pid, 0) }, 0, "cancelled child must be dead and reaped");

        let blocked = run_status_for_with(
            Duration::from_secs(2),
            "true",
            &[],
            StdinMode::Null,
            Some(&tracker),
        );
        assert!(blocked.is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn tracker_cancel_all_kills_descendants_after_group_leader_exits() {
        let dir = crate::testing::temp("process-tracker-cancel-descendant");
        let leader_file = dir.join("leader.pid");
        let child_file = dir.join("child.pid");
        // Write leader/child PIDs after spawning `sleep 30 &` so the shell leader
        // exits immediately while the backgrounded grandchild still holds stdout.
        let script = format!(
            "sleep 30 & echo $! > \"{}\"; echo $$ > \"{}\"",
            child_file.display(),
            leader_file.display()
        );
        let tracker = std::sync::Arc::new(ChildTracker::new());
        let worker_tracker = std::sync::Arc::clone(&tracker);
        let handle = std::thread::spawn(move || {
            run_status_for_with(
                Duration::from_secs(10),
                "sh",
                &["-c", &script],
                StdinMode::Null,
                Some(&worker_tracker),
            )
        });

        let read_pid = |path: &std::path::Path| -> libc::pid_t {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Ok(raw) = std::fs::read_to_string(path) {
                    if let Ok(p) = raw.trim().parse() {
                        return p;
                    }
                }
                assert!(Instant::now() < deadline, "timed out waiting for {}", path.display());
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let child_pid = read_pid(&child_file);
        let leader_pid = read_pid(&leader_file);

        // Wait via `waitid(..., WEXITED | WNOWAIT | WNOHANG)` so the test runs
        // in the process's own PID namespace without `/proc` or premature reaping.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            let rc = unsafe {
                libc::waitid(
                    libc::P_PID,
                    leader_pid as libc::id_t,
                    &mut info,
                    libc::WEXITED | libc::WNOWAIT | libc::WNOHANG,
                )
            };
            if rc == 0 {
                if unsafe { info.si_pid() } == leader_pid {
                    break;
                }
            } else {
                let err = std::io::Error::last_os_error();
                if err.kind() != std::io::ErrorKind::Interrupted {
                    panic!("waitid(WNOWAIT) for leader {leader_pid} failed: {err}");
                }
            }
            assert!(Instant::now() < deadline, "leader {leader_pid} did not become zombie");
            std::thread::sleep(Duration::from_millis(10));
        }

        let cancel_started = Instant::now();
        tracker.cancel_all();
        let res = handle.join().unwrap();
        assert!(res.is_err());
        assert!(cancel_started.elapsed() < Duration::from_secs(2));

        let mut dead = false;
        for _ in 0..40 {
            if unsafe { libc::kill(child_pid, 0) } != 0 {
                dead = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        if !dead {
            unsafe { libc::kill(child_pid, libc::SIGKILL) };
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert!(dead, "descendant {child_pid} survived cancel_all after leader {leader_pid} exited");
        assert_ne!(unsafe { libc::kill(leader_pid, 0) }, 0, "leader zombie must be reaped");
    }

    #[cfg(unix)]
    #[test]
    fn eof_pipe_stdin_provides_immediate_eof_and_supports_epoll() {
        let (status, out, _err) = run_status_for_with(
            Duration::from_secs(2),
            "cat",
            &[],
            StdinMode::EofPipe,
            None,
        )
        .unwrap();
        assert!(status.success());
        assert!(out.is_empty());

        #[cfg(target_os = "linux")]
        {
            // Verify the exact mechanism btmgmt relies on: epoll_ctl(EPOLL_CTL_ADD, STDIN)
            // succeeds on EofPipe whereas /dev/null returns EPERM.
            let mut pipe_fds = [-1 as libc::c_int; 2];
            assert_eq!(unsafe { libc::pipe(pipe_fds.as_mut_ptr()) }, 0);
            let epfd = unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) };
            assert!(epfd >= 0);
            let mut ev = libc::epoll_event { events: libc::EPOLLIN as u32, u64: 0 };
            let pipe_rc = unsafe { libc::epoll_ctl(epfd, libc::EPOLL_CTL_ADD, pipe_fds[0], &mut ev) };
            assert_eq!(pipe_rc, 0, "epoll_ctl on pipe stdin must succeed");
            unsafe {
                libc::close(epfd);
                libc::close(pipe_fds[0]);
                libc::close(pipe_fds[1]);
            }
        }
    }
}
