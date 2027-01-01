//! `gizlet` for programs without root. Apps call `gizlet` as they always
//! have; the CLI, finding itself without root and `GIZLET_BROKER` set,
//! hands the whole command line to the root `gizlet run` that started the
//! app, over the Unix socket named there ([`forward`]). Its standard input,
//! output and error go along (`SCM_RIGHTS`), SIGTERM, SIGINT and SIGHUP are
//! passed on, and it exits with the status the command had.
//!
//! The root side ([`Broker`]) listens while the app runs: the socket is the
//! app's user's alone (0600), and each connection's peer must be that user
//! (`SO_PEERCRED`), so it always knows which app asks. It runs only the
//! commands of [`policy`], as root, with `GIZLET_APP_ID` set to that app, and
//! in the app's process group, so ending the app ends them as before. An
//! app's `gizlet run` thus runs the other app with its own user, and the
//! inner run still takes Home (Fn) first.

use gizlet_base::names::{BROKER_ENV, FOR_ENV};
use gizlet_packages::apps;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

/// Where the sockets are: root's, 0711, so each app reaches only its own by name.
const DIR: &str = "/run/gizlet/broker";
/// The exit status of a command refused, as sysexits' EX_NOPERM.
pub const REFUSED: i32 = 77;
/// The exit status of an install that waits for the player's answer in the Launcher, as EX_TEMPFAIL.
pub const DEFERRED: i32 = 75;
const MAX_REQUEST: usize = 256 << 10;

/// The program a broker serves.
#[derive(Clone, Debug)]
pub struct Caller {
    pub id: String,
    /// A service's settings program, which may control that service.
    pub service: bool,
    pub uid: u32,
    pub lang: String,
    pub swap_ab: bool,
    /// How it runs, for `gizlet host`: the profile's launcher, one tried out, or an app.
    pub mode: gizlet_packages::permissions::Mode,
    /// CLI arguments the caller was launched with, forwarded to `gizlet host` for return-stack handoffs.
    pub args: Vec<String>,
    /// Declared desktop session mode, if any.
    pub desktop_session: Option<apps::DesktopSession>,
}

/// What [`policy`] lets a program run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Allowed {
    Command,
    /// `print cancel`, once the job is found to be the program's own.
    Cancel(u32),
}

/// Whether `caller` may run `gizlet ARGS` as root, and why not.
pub fn policy(caller: &Caller, args: &[String]) -> Result<Allowed, String> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["list"] | ["target"] | ["network", "site"] | ["network", "endpoint"] | ["network", "endpoint", "--json"] | ["ai", "status"] | ["store", "updates"] => Ok(Allowed::Command),
        ["input", "resolve"] | ["input", "resolve", "--json" | "--sh"] => Ok(Allowed::Command),
        ["store", "search", ..] | ["store", "info", _] => Ok(Allowed::Command),
        ["store", "install", rest @ ..] => {
            let links: Vec<&str> = rest.iter().copied().filter(|w| *w != "--dev").collect();
            match links.as_slice() {
                [link] if file_like(link) => Err(format!("{link} is a file: apps may only ask to install Store apps, by their link")),
                [_] if rest.len() <= 2 => Ok(Allowed::Command),
                _ => Err("usage: gizlet store install LINK [--dev]".into()),
            }
        }
        ["store", "upgrade", id] if gizlet_base::names::is_valid_id(id) => Ok(Allowed::Command),
        ["store", "upgrade", ..] => Err("an app may update one Store app at a time: gizlet store upgrade ID".into()),
        ["print", rest @ ..] => print_policy(rest),
        ["download", "capabilities" | "list" | "watch", "--json"]
        | ["download", "capabilities" | "list"]
        | ["download", "submit", "-"] | ["download", "submit", "-", "--json"]
        | ["download", "status" | "cancel", _] | ["download", "status" | "cancel", _, "--json"]
        | ["shared", "migrate", _, "--json"] | ["shared", "usage", "--json"] if !caller.service => Ok(Allowed::Command),
        ["run", id, ..] if gizlet_base::names::is_valid_id(id) => {
            if caller.mode == gizlet_packages::permissions::Mode::Preview {
                Err("`gizlet run` is not available while previewing a launcher".into())
            } else if caller.service {
                Err("`gizlet run` is not available to a service's settings program".into())
            } else if caller.desktop_session.is_some() {
                // A second foreground scope would have its own FN owner; custom
                // desktop launchers start apps through host-proxy handoff instead.
                Err("close the desktop session before starting another Gizlet".into())
            } else {
                Ok(Allowed::Command)
            }
        }
        // The host proxy's commands: root checks each against what the profile granted the app.
        ["host", "mock", ..] => Err("`gizlet host mock` is for computers".into()),
        // `gizlet host` alone prints its commands.
        ["host", ..] if !caller.service => Ok(Allowed::Command),
        ["service", action, id, rest @ ..]
            if matches!(*action, "start" | "stop" | "restart" | "status" | "enable" | "disable" | "logs")
                && (rest.is_empty() || (*action == "logs" && rest == ["-f"])) =>
        {
            if caller.service && *id == caller.id {
                Ok(Allowed::Command)
            } else {
                Err(format!("`gizlet service {action}` is only for a service's own settings program, about that service"))
            }
        }
        _ => Err(refusal(&words)),
    }
}

fn print_policy(rest: &[&str]) -> Result<Allowed, String> {
    let plain: Vec<&str> = rest.iter().copied().filter(|w| !matches!(*w, "--json" | "--wait")).collect();
    match plain.as_slice() {
        [] | ["printers"] | ["discover"] | ["jobs"] | ["jobs", "--all"] | ["status", _] | ["default"] | ["paper"] => Ok(Allowed::Command),
        // The client opens the file as the app and sends it as standard input.
        ["submit", "-", ..] => Ok(Allowed::Command),
        ["submit", ..] => Err("gizlet print submit takes the PDF as standard input here (-)".into()),
        ["cancel", job] => job.parse().map(Allowed::Cancel).map_err(|_| format!("{job} is not a print job ID")),
        ["default" | "paper", _] => Err("apps may read this profile's default printer and paper, not change them".into()),
        _ => {
            let mut words = vec!["print"];
            words.extend(plain.first());
            Err(refusal(&words))
        }
    }
}

/// Whether an install link names a file rather than a Store gizlet.
fn file_like(link: &str) -> bool {
    link.starts_with('/') || link.starts_with("./") || link.starts_with("../") || link.starts_with('~') || link.ends_with(".gzl")
}

/// The message for a command apps may not run, naming it.
fn refusal(words: &[&str]) -> String {
    let named = match words {
        [] => "gizlet".to_string(),
        [first, second, ..] if matches!(*first, "store" | "print" | "service" | "services" | "ai" | "profile" | "remote" | "system" | "inbox" | "network" | "input") => {
            format!("gizlet {first} {second}")
        }
        [first, ..] => format!("gizlet {first}"),
    };
    let hint = match words.first() {
        Some(&"install") => "; apps may ask to install Store apps with `gizlet store install LINK`",
        Some(&"start") => "; use `gizlet run ID`",
        _ => "",
    };
    format!("`{named}` is not available to apps, which run without root{hint}")
}

#[derive(Serialize, Deserialize)]
struct Request {
    args: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct Signal {
    signal: i32,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Reply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exit: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    signal: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

const RELAYED: [i32; 3] = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP];

/// The root side, listening while the app runs; its socket goes when it is dropped.
pub struct Broker {
    path: PathBuf,
    shared: Arc<Shared>,
    listener: UnixListener,
    /// The socket file's inode: only this broker's file is removed when it goes.
    ino: Option<u64>,
}

/// The name of app `id`'s broker socket: the start of a SHA-256 of the ID, so the path stays far
/// below the 107 bytes a Unix socket address holds whatever the ID's length (up to 128 bytes), and
/// the run that brings the app back from the background finds the same one.
pub fn socket_name(id: &str) -> String {
    gizlet_packages::store::sha256_hex(id.as_bytes())[..16].to_string()
}

fn socket_ino(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    fs::symlink_metadata(path).ok().map(|m| m.ino())
}

/// Root-owned 0600 file holding the caller's launch arguments for `gizlet host`, removed on drop.
struct ArgsFile(PathBuf);

impl Drop for ArgsFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

struct Shared {
    caller: Caller,
    prefix: PathBuf,
    /// This CLI, which runs each command.
    exe: PathBuf,
    /// Private JSON file of `caller.args` (present only when non-empty), avoiding Linux `MAX_ARG_STRLEN`.
    args_file: Option<ArgsFile>,
    /// The app's process group, once it runs.
    pgrp: AtomicI32,
    /// The supervising run's foreground lock, which a nested run takes.
    foreground: Mutex<Option<PathBuf>>,
}

impl Broker {
    /// Listens for `caller` in `/run/gizlet/broker`.
    pub fn start(caller: Caller, prefix: &Path) -> io::Result<Broker> {
        Self::start_in(Path::new(DIR), caller, prefix, std::env::current_exe()?)
    }

    pub(crate) fn start_in(dir: &Path, caller: Caller, prefix: &Path, exe: PathBuf) -> io::Result<Broker> {
        static SEQUENCE: AtomicU32 = AtomicU32::new(0);
        fs::create_dir_all(dir)?;
        if gizlet_base::users::is_root() {
            gizlet_base::ownership::fix_dir(dir, 0, 0, 0o711)?;
        }
        // A path of the app's own, so an app that went to the background reaches its broker again
        // when it comes forward, through the GIZLET_BROKER it started with; one another run of
        // the same app still listens on gets a name of its own.
        let name = socket_name(&caller.id);
        let own = dir.join(format!("{name}.sock"));
        let path = if UnixStream::connect(&own).is_ok() {
            dir.join(format!("{name}.{}-{}.sock", std::process::id(), SEQUENCE.fetch_add(1, Ordering::Relaxed)))
        } else {
            own
        };
        let _ = fs::remove_file(&path);
        let listener = UnixListener::bind(&path)?;
        if gizlet_base::users::is_root() {
            std::os::unix::fs::lchown(&path, Some(caller.uid), Some(caller.uid))?;
        }
        gizlet_base::users::set_mode(&path, 0o600)?;
        let args_file = if caller.args.is_empty() {
            None
        } else {
            let args_path = dir.join(format!(
                "{name}.{}-{}.args",
                std::process::id(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            let bytes = serde_json::to_vec(&caller.args).map_err(io::Error::other)?;
            gizlet_packages::permissions::write_private(&args_path, &bytes)?;
            Some(ArgsFile(args_path))
        };
        let shared = Arc::new(Shared {
            caller,
            prefix: prefix.to_owned(),
            exe,
            args_file,
            pgrp: AtomicI32::new(0),
            foreground: Mutex::new(None),
        });
        let accepting = listener.try_clone()?;
        let serving = shared.clone();
        std::thread::spawn(move || {
            for stream in accepting.incoming() {
                match stream {
                    Ok(stream) => {
                        let shared = serving.clone();
                        std::thread::spawn(move || serve(&shared, stream));
                    }
                    // Shut down once the broker is dropped.
                    Err(e) if matches!(e.raw_os_error(), Some(libc::EINVAL) | Some(libc::EBADF)) => break,
                    Err(_) => std::thread::sleep(std::time::Duration::from_millis(50)),
                }
            }
        });
        let ino = socket_ino(&path);
        Ok(Broker { path, shared, listener, ino })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The app runs as the leader of `pgrp`; a nested run takes `foreground`.
    pub fn started(&self, pgrp: u32, foreground: Option<&Path>) {
        self.shared.pgrp.store(pgrp as i32, Ordering::SeqCst);
        *self.shared.foreground.lock().unwrap() = foreground.map(Path::to_owned);
    }
}

impl Drop for Broker {
    fn drop(&mut self) {
        if self.ino.is_some() && socket_ino(&self.path) == self.ino {
            let _ = fs::remove_file(&self.path);
        }
        if let Some(args_file) = &self.shared.args_file {
            let _ = fs::remove_file(&args_file.0);
        }
        // SAFETY: the listener's own descriptor; accept then fails and its thread ends.
        unsafe { libc::shutdown(self.listener.as_raw_fd(), libc::SHUT_RDWR) };
    }
}

fn reply(mut stream: &UnixStream, reply: &Reply) {
    if let Ok(mut line) = serde_json::to_vec(reply) {
        line.push(b'\n');
        let _ = stream.write_all(&line);
    }
    let _ = stream.shutdown(std::net::Shutdown::Both);
}

fn refuse(stream: &UnixStream, error: String) {
    reply(stream, &Reply { exit: Some(REFUSED), error: Some(error), ..Reply::default() });
}

fn serve(shared: &Shared, stream: UnixStream) {
    let caller = &shared.caller;
    match gizlet_base::users::peer_uid(&stream) {
        Ok(uid) if uid == caller.uid => {}
        Ok(uid) => return refuse(&stream, format!("user {uid} is not {}", caller.id)),
        Err(e) => return refuse(&stream, format!("cannot tell who asks: {e}")),
    }
    let (request, fds) = match receive(&stream) {
        Ok(received) => received,
        Err(e) => return refuse(&stream, format!("cannot read the request: {e}")),
    };
    match policy(caller, &request.args) {
        Ok(Allowed::Command) => {}
        Ok(Allowed::Cancel(job)) => match gizlet_print::spool::Spool::new(&shared.prefix).job(job) {
            Ok(found) if found.app.as_deref() == Some(caller.id.as_str()) => {}
            Ok(_) => return refuse(&stream, format!("print job {job} is another program's")),
            Err(e) => return refuse(&stream, e),
        },
        Err(e) => return refuse(&stream, e),
    }
    if let [cmd, id, ..] = request.args.as_slice() {
        if cmd == "run" {
            let lib = apps::Library::new(shared.prefix.clone());
            let is_service = lib.lookup(id).is_ok_and(|p| p.manifest.kind() == apps::Kind::Service)
                || lib.services_dir().join(id).is_dir();
            if is_service {
                return refuse(&stream, format!("{id} is a service; apps may not open a service's settings program"));
            }
        }
    }
    let [stdin, stdout, stderr] = fds;
    let mut cmd = Command::new(&shared.exe);
    cmd.args(&request.args)
        .current_dir("/")
        .env_remove(BROKER_ENV)
        .env_remove(gizlet_base::names::UINPUT_SOCK_ENV)
        .env_remove(crate::host_broker::ARGS_FILE_ENV)
        .env(FOR_ENV, &caller.id)
        .env(crate::host_broker::MODE_ENV, caller.mode.as_str())
        .env("GIZLET_APP_ID", &caller.id)
        .env("GIZLET_LANG", &caller.lang)
        .env("GIZLET_SWAP_AB", if caller.swap_ab { "1" } else { "0" })
        .stdin(Stdio::from(stdin))
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr));
    if request.args.first().map(String::as_str) == Some("host") {
        if let Some(args_file) = &shared.args_file {
            cmd.env(crate::host_broker::ARGS_FILE_ENV, &args_file.0);
        }
    }
    if let Some(foreground) = shared.foreground.lock().unwrap().as_ref() {
        cmd.env("GIZLET_SUPERVISOR_LOCK", foreground);
    }
    gizlet_base::process::isolate_fds(&mut cmd);
    let pgrp = shared.pgrp.load(Ordering::SeqCst);
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: only setpgid, async-signal-safe. In the app's group, the
        // command ends with the app, and a nested run gives the terminal back to it.
        unsafe {
            cmd.pre_exec(move || {
                if pgrp > 0 {
                    libc::setpgid(0, pgrp);
                }
                Ok(())
            });
        }
    }
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => return refuse(&stream, format!("cannot run gizlet: {e}")),
    };
    let pid = child.id() as libc::pid_t;
    let done = Arc::new(Mutex::new(false));
    if let Ok(reader) = stream.try_clone() {
        let done = done.clone();
        std::thread::spawn(move || {
            for line in io::BufReader::new(reader).lines() {
                let Ok(line) = line else { break };
                if let Ok(Signal { signal }) = serde_json::from_str(&line) {
                    if RELAYED.contains(&signal) && !*done.lock().unwrap() {
                        unsafe { libc::kill(pid, signal) };
                    }
                }
            }
            // The app's gizlet is gone without waiting for the answer.
            if !*done.lock().unwrap() {
                unsafe { libc::kill(pid, libc::SIGTERM) };
            }
        });
    }
    wait_exited(pid);
    *done.lock().unwrap() = true;
    let answer = match child.wait() {
        Ok(status) => {
            use std::os::unix::process::ExitStatusExt;
            match (status.code(), status.signal()) {
                (Some(code), _) => Reply { exit: Some(code), ..Reply::default() },
                (None, signal) => Reply { signal: Some(signal.unwrap_or(libc::SIGKILL)), ..Reply::default() },
            }
        }
        Err(e) => Reply { exit: Some(1), error: Some(e.to_string()), ..Reply::default() },
    };
    reply(&stream, &answer);
}

/// Waits until `pid` has exited without reaping it, so no signal relayed
/// meanwhile reaches another process that took its number.
fn wait_exited(pid: libc::pid_t) {
    #[cfg(target_os = "linux")]
    loop {
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        if unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, libc::WEXITED | libc::WNOWAIT) } == 0 {
            return;
        }
        if io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            return;
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = pid;
}

/// Reads the request and the three descriptors that came with it.
fn receive(stream: &UnixStream) -> io::Result<(Request, [OwnedFd; 3])> {
    let mut data = vec![0u8; 64 << 10];
    let space = unsafe { libc::CMSG_SPACE((4 * std::mem::size_of::<RawFd>()) as u32) } as usize;
    let mut control = vec![0u8; space];
    let mut iov = libc::iovec { iov_base: data.as_mut_ptr().cast(), iov_len: data.len() };
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr().cast();
    msg.msg_controllen = space as _;
    #[cfg(target_os = "linux")]
    let flags = libc::MSG_CMSG_CLOEXEC;
    #[cfg(not(target_os = "linux"))]
    let flags = 0;
    let n = loop {
        let n = unsafe { libc::recvmsg(stream.as_raw_fd(), &mut msg, flags) };
        if n >= 0 {
            break n as usize;
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    };
    let mut fds = Vec::new();
    // SAFETY: the control buffer as recvmsg filled it.
    unsafe {
        let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
        while !cmsg.is_null() {
            if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                let bytes = (*cmsg).cmsg_len as usize - libc::CMSG_LEN(0) as usize;
                let data = libc::CMSG_DATA(cmsg) as *const RawFd;
                for i in 0..bytes / std::mem::size_of::<RawFd>() {
                    fds.push(OwnedFd::from_raw_fd(std::ptr::read_unaligned(data.add(i))));
                }
            }
            cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
        }
    }
    if msg.msg_flags & libc::MSG_CTRUNC != 0 {
        return Err(io::Error::other("too many descriptors"));
    }
    let fds: [OwnedFd; 3] = fds.try_into().map_err(|_| io::Error::other("expected standard input, output and error"))?;
    if n < 4 {
        return Err(io::Error::other("a short request"));
    }
    let len = u32::from_be_bytes(data[..4].try_into().unwrap()) as usize;
    if len > MAX_REQUEST {
        return Err(io::Error::other("a request too large"));
    }
    let mut body = data[4..n.min(4 + len)].to_vec();
    let mut rest = (&*stream).take((len - body.len()) as u64);
    rest.read_to_end(&mut body)?;
    if body.len() != len {
        return Err(io::Error::other("a request cut short"));
    }
    Ok((serde_json::from_slice(&body).map_err(io::Error::other)?, fds))
}

/// Sends the request with `fds`: standard input, output and error.
fn send(stream: &UnixStream, request: &Request, fds: &[RawFd; 3]) -> io::Result<()> {
    let body = serde_json::to_vec(request).map_err(io::Error::other)?;
    let mut data = (body.len() as u32).to_be_bytes().to_vec();
    data.extend_from_slice(&body);
    let space = unsafe { libc::CMSG_SPACE(std::mem::size_of_val(fds) as u32) } as usize;
    let mut control = vec![0u8; space];
    let mut iov = libc::iovec { iov_base: data.as_mut_ptr().cast(), iov_len: data.len() };
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr().cast();
    msg.msg_controllen = space as _;
    // SAFETY: one header in a buffer of CMSG_SPACE for three descriptors.
    unsafe {
        let cmsg = libc::CMSG_FIRSTHDR(&msg);
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len = libc::CMSG_LEN(std::mem::size_of_val(fds) as u32) as _;
        std::ptr::copy_nonoverlapping(fds.as_ptr(), libc::CMSG_DATA(cmsg) as *mut RawFd, fds.len());
    }
    let sent = loop {
        let n = unsafe { libc::sendmsg(stream.as_raw_fd(), &msg, 0) };
        if n >= 0 {
            break n as usize;
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    };
    (&*stream).write_all(&data[sent..])
}

static RELAY_PIPE: AtomicI32 = AtomicI32::new(-1);

extern "C" fn relay(signal: libc::c_int) {
    let byte = signal as u8;
    // SAFETY: write is async-signal-safe; the pipe outlives the handler.
    unsafe { libc::write(RELAY_PIPE.load(Ordering::Relaxed), (&byte as *const u8).cast(), 1) };
}

/// Runs `gizlet ARGS` through the broker at `socket` and returns its exit status.
pub fn forward(socket: &Path, args: &[String]) -> i32 {
    match forward_to(socket, args) {
        Ok(status) => status,
        Err(e) => {
            eprintln!("gizlet: {e}");
            1
        }
    }
}

fn forward_to(socket: &Path, args: &[String]) -> Result<i32, String> {
    let mut args = args.to_vec();
    // A PDF to print is read here, as the app, and goes to root as standard input.
    let file = match args.as_slice() {
        [print, submit, file, ..] if print == "print" && submit == "submit" && file != "-" => {
            let opened = fs::File::open(file).map_err(|e| format!("{file}: {e}"))?;
            args[2] = "-".into();
            Some(OwnedFd::from(opened))
        }
        _ => None,
    };
    let null = fs::File::open("/dev/null").map_err(|e| format!("/dev/null: {e}"))?;
    let open = |fd: RawFd| unsafe { libc::fcntl(fd, libc::F_GETFD) } != -1;
    let fds = [
        file.as_ref().map_or(if open(0) { 0 } else { null.as_raw_fd() }, |f| f.as_raw_fd()),
        if open(1) { 1 } else { null.as_raw_fd() },
        if open(2) { 2 } else { null.as_raw_fd() },
    ];
    let stream = UnixStream::connect(socket).map_err(|e| format!("cannot reach the Launcher's gizlet ({}): {e}", socket.display()))?;
    send(&stream, &Request { args }, &fds).map_err(|e| format!("cannot ask the Launcher's gizlet: {e}"))?;
    drop((file, null));
    let mut pipe = [0; 2];
    if unsafe { libc::pipe(pipe.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    RELAY_PIPE.store(pipe[1], Ordering::Relaxed);
    for signal in RELAYED {
        unsafe { libc::signal(signal, relay as extern "C" fn(libc::c_int) as libc::sighandler_t) };
    }
    let mut received = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let mut polls = [
            libc::pollfd { fd: stream.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: pipe[0], events: libc::POLLIN, revents: 0 },
        ];
        if unsafe { libc::poll(polls.as_mut_ptr(), 2, -1) } < 0 {
            continue;
        }
        if polls[1].revents & libc::POLLIN != 0 {
            let mut signals = [0u8; 16];
            let n = unsafe { libc::read(pipe[0], signals.as_mut_ptr().cast(), signals.len()) };
            for &signal in signals.iter().take(n.max(0) as usize) {
                let _ = (&stream).write_all(format!("{{\"signal\":{signal}}}\n").as_bytes());
            }
        }
        if polls[0].revents != 0 {
            let n = match (&stream).read(&mut buf) {
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(format!("the Launcher's gizlet: {e}")),
            };
            received.extend_from_slice(&buf[..n]);
            if let Some(end) = received.iter().position(|&b| b == b'\n') {
                let answer: Reply = serde_json::from_slice(&received[..end]).map_err(|e| format!("the Launcher's gizlet: {e}"))?;
                if let Some(error) = &answer.error {
                    eprintln!("gizlet: {error}");
                }
                return Ok(match (answer.exit, answer.signal) {
                    (Some(code), _) => code,
                    (None, Some(signal)) => 128 + signal,
                    (None, None) => 1,
                });
            }
            if n == 0 {
                return Err("the Launcher's gizlet ended without an answer".into());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caller(service: bool) -> Caller {
        Caller {
            id: "dev.example.app".into(),
            service,
            uid: unsafe { libc::getuid() },
            lang: "en".into(),
            swap_ab: false,
            mode: gizlet_packages::permissions::Mode::App,
            args: Vec::new(),
            desktop_session: None,
        }
    }

    fn check(caller: &Caller, line: &str) -> Result<Allowed, String> {
        policy(caller, &line.split_whitespace().map(String::from).collect::<Vec<_>>())
    }

    #[test]
    fn desktop_session_cannot_open_a_second_foreground_scope_through_its_broker() {
        let mut desktop = caller(false);
        desktop.id = "dev.example.desktop".into();
        desktop.desktop_session = Some(apps::DesktopSession::Container);
        assert!(check(&desktop, "run io.gizlet.live --fullscreen").is_err());
        assert!(check(&desktop, "run dev.example.desktop").is_err());
        assert_eq!(check(&desktop, "input resolve"), Ok(Allowed::Command));
        desktop.desktop_session = Some(apps::DesktopSession::Guarded);
        desktop.mode = gizlet_packages::permissions::Mode::Launcher;
        assert!(check(&desktop, "run io.gizlet.live").is_err());
        assert_eq!(check(&desktop, "host launch io.gizlet.live"), Ok(Allowed::Command));
        assert_eq!(check(&caller(false), "run dev.example.desktop"), Ok(Allowed::Command));
        desktop.mode = gizlet_packages::permissions::Mode::App;
        desktop.service = true;
        assert!(check(&desktop, "run io.gizlet.live").unwrap_err().contains("service's settings"));
        desktop.service = false;
        desktop.mode = gizlet_packages::permissions::Mode::Preview;
        assert!(check(&desktop, "run io.gizlet.live").unwrap_err().contains("previewing"));
    }

    #[test]
    fn apps_run_only_the_commands_allowed() {
        let app = caller(false);
        for allowed in [
            "list", "target", "network site", "network endpoint", "network endpoint --json", "input resolve", "input resolve --sh", "ai status",
            "store search", "store search tux kart", "store info rocket", "store updates",
            "store install rocket", "store install gizlet/ppsspp --dev", "store install --dev gizlet.io/idy/rocket", "store upgrade io.gizlet.ppsspp",
            "print", "print printers --json", "print jobs --all", "print status 4", "print discover", "print default", "print paper",
            "print submit - --media A4 --json", "print submit - --wait",
            "download submit - --json", "download capabilities --json", "download watch --json", "shared migrate library --json",
            "run io.gizlet.ppsspp", "run io.gizlet.ppsspp --games /media/tf2",
            // Root checks each against what the profile granted; alone it prints the commands.
            "host", "host apps --json", "host launch io.gizlet.ppsspp -- --games", "host fs ls tf2 roms",
        ] {
            assert_eq!(check(&app, allowed), Ok(Allowed::Command), "{allowed}");
        }
        assert!(check(&app, "host mock --socket /tmp/x").unwrap_err().contains("for computers"));
        assert!(check(&caller(true), "host apps").is_err(), "services have no host proxy");
        assert_eq!(check(&app, "print cancel 7"), Ok(Allowed::Cancel(7)));
        for (refused, says) in [
            ("install /home/x.gzl", "`gizlet install` is not available to apps"),
            ("uninstall io.gizlet.ppsspp", "`gizlet uninstall`"),
            ("start io.gizlet.ppsspp", "use `gizlet run ID`"),
            ("store install /home/x.gzl", "is a file"),
            ("store install ./x", "is a file"),
            ("store install a b", "usage"),
            ("store upgrade", "one Store app at a time"),
            ("store channel io.gizlet.ppsspp dev", "`gizlet store channel`"),
            ("store login", "`gizlet store login`"),
            ("ai enable", "`gizlet ai enable`"),
            ("download worker", "is not available"), ("download list --all", "is not available"),
            ("download submit - --app dev.other", "is not available"), ("shared clear dev.other --yes", "is not available"),
            ("print add ipp://x", "`gizlet print add`"),
            ("print remove p", "`gizlet print remove`"),
            ("print default other", "not change them"),
            ("print submit /etc/shadow", "standard input"),
            ("print test-page", "`gizlet print test-page`"),
            ("print cancel x", "not a print job ID"),
            ("service start dev.example.app", "own settings program"),
            ("profile switch kid", "`gizlet profile switch`"),
            ("remote on", "`gizlet remote on`"),
            ("system ota install v1", "`gizlet system ota`"),
            ("update /tmp/x.gizlet", "`gizlet update`"),
            ("run ../x", "`gizlet run`"),
            ("", "`gizlet`"),
        ] {
            let err = check(&app, refused).unwrap_err();
            assert!(err.contains(says), "{refused}: {err}");
        }
    }

    #[test]
    fn a_settings_program_controls_its_own_service_only() {
        let settings = caller(true);
        for allowed in ["service start dev.example.app", "service restart dev.example.app", "service status dev.example.app",
                        "service logs dev.example.app", "service logs dev.example.app -f", "service enable dev.example.app"] {
            assert_eq!(check(&settings, allowed), Ok(Allowed::Command), "{allowed}");
        }
        for refused in ["service stop dev.example.other", "service list", "service settings dev.example.app", "service exec dev.example.app",
                        "service start dev.example.app now", "uninstall dev.example.app", "run io.gizlet.ppsspp"] {
            assert!(check(&settings, refused).is_err(), "{refused}");
        }
        // Previewing a launcher cannot run other apps through the broker either.
        let preview = Caller { mode: gizlet_packages::permissions::Mode::Preview, ..caller(false) };
        assert!(check(&preview, "run io.gizlet.ppsspp").unwrap_err().contains("preview"));
        let launcher = Caller { mode: gizlet_packages::permissions::Mode::Launcher, ..caller(false) };
        assert_eq!(check(&launcher, "run io.gizlet.ppsspp"), Ok(Allowed::Command));
    }

    #[test]
    fn broker_refuses_running_a_service_from_an_app() {
        let dir = std::env::temp_dir().join(format!("gizlet-broker-svc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("device/packages/services/dev.example.daemon")).unwrap();
        fs::write(
            dir.join("device/packages/services/dev.example.daemon/manifest.json"),
            r#"{"schema":2,"kind":"service","id":"dev.example.daemon","name":"Daemon","version":"1.0.0","runtime":1,"target":"aarch64-unknown-linux-gnu","tier":"lite","entry":"bin/d","settings":"bin/ui"}"#,
        )
        .unwrap();
        let exe = dir.join("cli");
        fs::write(&exe, "#!/bin/sh\necho ran\n").unwrap();
        gizlet_base::users::set_mode(&exe, 0o755).unwrap();
        let broker = Broker::start_in(&dir, caller(false), &dir, exe).unwrap();
        let out = dir.join("out");
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "broker::tests::client", "--nocapture", "--test-threads=1"])
            .env("GIZLET_TEST_BROKER", broker.path())
            .env("GIZLET_TEST_ARGS", "run dev.example.daemon")
            .stdout(fs::File::create(&out).unwrap())
            .status()
            .unwrap();
        assert!(status.success());
        let text = fs::read_to_string(&out).unwrap();
        assert!(text.contains(&format!("status {REFUSED}")) && !text.contains("ran"), "{text}");
        drop(broker);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn forwards_a_command_with_its_output_and_exit_status() {
        let dir = std::env::temp_dir().join(format!("gizlet-broker-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        // Stands in for the CLI: prints its arguments and GIZLET_APP_ID, its input, and exits 3.
        let exe = dir.join("cli");
        fs::write(&exe, "#!/bin/sh\necho \"args $* app $GIZLET_APP_ID for $GIZLET_BROKERED_FOR\"; cat; exit 3\n").unwrap();
        gizlet_base::users::set_mode(&exe, 0o755).unwrap();
        let broker = Broker::start_in(&dir, caller(false), &dir, exe).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(broker.path()).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let pdf = dir.join("page.pdf");
        fs::write(&pdf, "%PDF-1.4 test").unwrap();
        // A client in a process of its own, with its output in a file.
        let out = dir.join("out");
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "broker::tests::client", "--nocapture", "--test-threads=1"])
            .env("GIZLET_TEST_BROKER", broker.path())
            .env("GIZLET_TEST_ARGS", format!("print submit {} --json", pdf.display()))
            .stdout(fs::File::create(&out).unwrap())
            .status()
            .unwrap();
        assert!(status.success());
        let text = fs::read_to_string(&out).unwrap();
        assert!(text.contains("args print submit - --json app dev.example.app for dev.example.app"), "{text}");
        assert!(text.contains("%PDF-1.4 test"), "the file went as standard input: {text}");
        assert!(text.contains("status 3"), "{text}");
        // Refused commands never run.
        let refused = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "broker::tests::client", "--nocapture", "--test-threads=1"])
            .env("GIZLET_TEST_BROKER", broker.path())
            .env("GIZLET_TEST_ARGS", "install /tmp/x.gzl")
            .stdout(fs::File::create(&out).unwrap())
            .status()
            .unwrap();
        assert!(refused.success());
        let text = fs::read_to_string(&out).unwrap();
        assert!(text.contains(&format!("status {REFUSED}")) && !text.contains("args"), "{text}");
        let path = broker.path().to_owned();
        drop(broker);
        assert!(!path.exists(), "the socket goes with the broker");
        let _ = fs::remove_dir_all(&dir);
    }

    /// The client half of `forwards_a_command_with_its_output_and_exit_status`, in a process of its own.
    #[test]
    fn client() {
        let Some(socket) = std::env::var_os("GIZLET_TEST_BROKER") else { return };
        let args: Vec<String> = std::env::var("GIZLET_TEST_ARGS").unwrap().split(' ').map(String::from).collect();
        let status = forward(Path::new(&socket), &args);
        println!("status {status}");
    }

    #[test]
    fn a_broker_socket_fits_its_address_whatever_the_id() {
        let long = format!("dev.example.{}", "a".repeat(128 - "dev.example.".len()));
        assert_eq!(long.len(), 128);
        assert!(gizlet_base::names::is_valid_id(&long), "a valid ID of the longest kind");
        let name = socket_name(&long);
        assert_eq!(name, socket_name(&long), "the same for the run that brings it back");
        assert_ne!(name, socket_name("dev.example.app"));
        // On Gizlet OS, with the run suffix another run at once adds: far below sun_path's 107 bytes.
        let path = format!("{DIR}/{name}.{}-{}.sock", u32::MAX, u32::MAX);
        assert!(path.len() <= 64, "{path} is {} bytes", path.len());
        // And it listens, and is reached, under that name.
        let dir = std::env::temp_dir().join(format!("gizlet-broker-long-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let broker = Broker::start_in(&dir, Caller { id: long.clone(), ..caller(false) }, &dir, PathBuf::from("/bin/true")).unwrap();
        assert_eq!(broker.path(), dir.join(format!("{name}.sock")));
        assert!(UnixStream::connect(broker.path()).is_ok());
        drop(broker);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_app_finds_its_broker_at_the_same_path_when_it_comes_back() {
        let dir = std::env::temp_dir().join(format!("gizlet-broker-path-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let exe = PathBuf::from("/bin/true");
        let first = Broker::start_in(&dir, caller(false), &dir, exe.clone()).unwrap();
        assert_eq!(first.path(), dir.join(format!("{}.sock", socket_name("dev.example.app"))));
        // Another run of the same app at once gets a name of its own, and leaves the first's alone.
        let second = Broker::start_in(&dir, caller(false), &dir, exe.clone()).unwrap();
        assert_ne!(second.path(), first.path());
        drop(second);
        assert!(first.path().exists());
        // The app went to the background, its run ended without removing the socket; the run that
        // brings it forward listens at the same path again.
        let path = first.path().to_owned();
        drop(first);
        // A socket nobody listens on any more, as an exited run leaves it.
        drop(UnixListener::bind(&path).unwrap());
        assert!(path.exists() && UnixStream::connect(&path).is_err());
        let again = Broker::start_in(&dir, caller(false), &dir, exe).unwrap();
        assert_eq!(again.path(), path);
        assert!(UnixStream::connect(&path).is_ok());
        drop(again);
        assert!(!path.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn large_launch_args_use_a_private_file_for_host_only_without_e2big() {
        let dir = std::env::temp_dir().join(format!("gizlet-broker-args-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        // 64 × 4096 bytes = 256 KiB, exceeding Linux's 128 KiB MAX_ARG_STRLEN per env var.
        let big_args: Vec<String> = (0..64).map(|i| format!("{i:02}{}", "x".repeat(4094))).collect();
        let exe = dir.join("cli");
        fs::write(&exe, "#!/bin/sh\necho \"file=$GIZLET_HOST_ARGS_FILE\"\n").unwrap();
        gizlet_base::users::set_mode(&exe, 0o755).unwrap();
        let caller = Caller { args: big_args.clone(), ..caller(false) };
        let broker = Broker::start_in(&dir, caller, &dir, exe).unwrap();
        let args_path = broker.shared.args_file.as_ref().expect("args file created").0.clone();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&args_path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let decoded: Vec<String> = serde_json::from_slice(&fs::read(&args_path).unwrap()).unwrap();
        assert_eq!(decoded, big_args);

        let out = dir.join("out");
        // Non-host commands succeed (no E2BIG) and do not receive the args file env var.
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "broker::tests::client", "--nocapture", "--test-threads=1"])
            .env("GIZLET_TEST_BROKER", broker.path())
            .env("GIZLET_TEST_ARGS", "list")
            .stdout(fs::File::create(&out).unwrap())
            .status()
            .unwrap();
        assert!(status.success());
        let text = fs::read_to_string(&out).unwrap();
        assert!(text.contains("file=\n") && text.contains("status 0"), "{text}");

        // `gizlet host` commands receive the path to the private args file.
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "broker::tests::client", "--nocapture", "--test-threads=1"])
            .env("GIZLET_TEST_BROKER", broker.path())
            .env("GIZLET_TEST_ARGS", "host apps")
            .stdout(fs::File::create(&out).unwrap())
            .status()
            .unwrap();
        assert!(status.success());
        let text = fs::read_to_string(&out).unwrap();
        assert!(text.contains(&format!("file={}", args_path.display())) && text.contains("status 0"), "{text}");

        drop(broker);
        assert!(!args_path.exists(), "args file is removed when the broker drops");
        let _ = fs::remove_dir_all(&dir);
    }
}
