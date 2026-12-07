//! The Launcher's end: starts `gizlet files serve` and talks to it.
//!
//! On Gizlet OS the service runs as the transient unit [`super::UNIT`] with
//! `systemd-run --pipe`, so its standard input and output are this pipe: it
//! ends when the Launcher closes its end or exits. The sandbox makes the
//! system read-only, lets it write only `/home` and `/media`, covers `/data`
//! with an empty read-only folder but for the Launcher release it runs from,
//! and hides `/run/gizlet`: it cannot read the handheld's Gizlet session or
//! any profile but the home folder it serves. On a computer the service runs
//! as a child process of the Launcher.

use super::{FromServer, Hello, ToServer, UNIT};
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// What the Launcher hears from the service.
#[derive(Debug)]
pub enum LinkEvent {
    Message(FromServer),
    /// The service is gone; why.
    Exited(String),
}

#[derive(Default)]
struct Shared {
    closed: bool,
    stdin: Option<ChildStdin>,
    child: Option<Child>,
}

pub struct Link {
    shared: Arc<Mutex<Shared>>,
    events: Receiver<LinkEvent>,
}

impl Link {
    /// Starts the service in the background and sends it `hello`.
    pub fn start(hello: Hello) -> Link {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let (tx, events) = mpsc::channel();
        let thread_shared = shared.clone();
        std::thread::spawn(move || {
            let reason = run(&thread_shared, &hello, &tx).err().unwrap_or_else(|| "stopped".into());
            let _ = tx.send(LinkEvent::Exited(reason));
        });
        Link { shared, events }
    }

    pub fn send(&self, message: &ToServer) {
        let Ok(line) = serde_json::to_string(message) else { return };
        let mut shared = self.shared.lock().unwrap();
        if let Some(stdin) = shared.stdin.as_mut() {
            if writeln!(stdin, "{line}").and_then(|()| stdin.flush()).is_err() {
                shared.stdin = None;
            }
        }
    }

    /// What arrived since the last call.
    pub fn events(&self) -> Vec<LinkEvent> {
        self.events.try_iter().collect()
    }
}

impl Drop for Link {
    /// Closes the service's input, so it deletes unfinished uploads and
    /// exits; one that has not after a few seconds is stopped.
    fn drop(&mut self) {
        let child = {
            let mut shared = self.shared.lock().unwrap();
            shared.closed = true;
            shared.stdin = None;
            shared.child.take()
        };
        if let Some(child) = child {
            std::thread::spawn(move || finish(child));
        }
    }
}

fn finish(mut child: Child) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
    if cfg!(feature = "gizlet-os") {
        let _ = Command::new("systemctl").args(["stop", UNIT]).stderr(Stdio::null()).status();
    }
}

fn run(shared: &Arc<Mutex<Shared>>, hello: &Hello, tx: &mpsc::Sender<LinkEvent>) -> Result<(), String> {
    let mut command = command()?;
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn()
        .map_err(|e| format!("cannot start the service: {e}"))?;
    let mut stdin = child.stdin.take().ok_or("no input to the service")?;
    let stdout = child.stdout.take().ok_or("no output from the service")?;
    let hello = serde_json::to_string(&ToServer::Hello(hello.clone())).map_err(|e| e.to_string())?;
    let greeted = writeln!(stdin, "{hello}").and_then(|()| stdin.flush());
    {
        let mut guard = shared.lock().unwrap();
        if guard.closed || greeted.is_err() {
            drop(stdin);
            drop(guard);
            finish(child);
            return Err("closed".into());
        }
        guard.stdin = Some(stdin);
        guard.child = Some(child);
    }
    super::read_lines(BufReader::new(stdout), |message| {
        let _ = tx.send(LinkEvent::Message(message));
    });
    // The service closed its output: it exited, or is about to.
    let child = shared.lock().unwrap().child.take();
    match child {
        Some(mut child) => {
            let status = child.wait().map_err(|e| e.to_string())?;
            if status.success() { Ok(()) } else { Err(format!("the service stopped: {status}")) }
        }
        None => Ok(()),
    }
}

/// The command that runs the service.
fn command() -> Result<Command, String> {
    let exe = std::env::current_exe().map_err(|e| format!("cannot find the Launcher: {e}"))?;
    if !cfg!(feature = "gizlet-os") {
        // Only the Launcher and the CLI take `files serve`; a test program would run its tests.
        let name = exe.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if !matches!(name.trim_end_matches(".exe"), "gizlet-launcher" | "gizlet-cli") {
            return Err(format!("{name} cannot run Wi-Fi Transfer's service"));
        }
        let mut command = Command::new(exe);
        command.args(["files", "serve"]);
        return Ok(command);
    }
    sandboxed(&release_cli()?)
}

/// The CLI of the Launcher release that runs: `bin/cli` beside
/// `bin/gizlet-launcher`. The card starts the Launcher through the runtime's
/// loader, so the program's own path is its first argument, as in `ota.rs`.
fn release_cli() -> Result<PathBuf, String> {
    let launcher = std::env::args_os().next().map(PathBuf::from)
        .filter(|path| path.is_absolute() && path.file_name().is_some_and(|name| name == "gizlet-launcher"))
        .or_else(|| std::env::current_exe().ok().filter(|path| path.file_name().is_some_and(|name| name == "gizlet-launcher")))
        .ok_or("cannot find the Launcher's release")?;
    let cli = launcher.with_file_name("cli");
    std::fs::canonicalize(&cli).map_err(|e| format!("cannot find {}: {e}", cli.display()))
}

/// The service in its sandbox, run by `cli`, the CLI in a Launcher release's
/// `bin/`: as the Launcher starts it, and as `gizlet files start` does.
pub fn sandboxed(cli: &Path) -> Result<Command, String> {
    // The release itself, not a link to it: its folder is what the sandbox shows under /data.
    let cli = std::fs::canonicalize(cli).map_err(|e| format!("cannot find {}: {e}", cli.display()))?;
    let cli = cli.as_path();
    // A unit left by a Launcher that crashed: stopped, so the name is free.
    let _ = Command::new("systemctl").args(["stop", UNIT]).stderr(Stdio::null()).status();
    let _ = Command::new("systemctl").args(["reset-failed", UNIT]).stderr(Stdio::null()).status();
    let release = cli.parent().and_then(Path::parent).map(Path::to_path_buf).ok_or("cannot find the Launcher release")?;
    let mut command = Command::new("systemd-run");
    command.args(sandbox(cli, &release)?);
    Ok(command)
}

/// `systemd-run`'s arguments for the service: `cli` runs from `release`.
pub fn sandbox(cli: &Path, release: &Path) -> Result<Vec<String>, String> {
    let safe = |path: &Path| crate::services::unit_safe(path).map(str::to_string).ok_or_else(|| format!("{} cannot be passed to systemd", path.display()));
    let cli = safe(cli)?;
    let mut args: Vec<String> = [
        "--pipe",
        "--quiet",
        "--collect",
        "--service-type=exec",
        "--description=Gizlet Wi-Fi transfer",
        "--property=ProtectSystem=strict",
        "--property=ReadWritePaths=/home -/media",
        "--property=TemporaryFileSystem=/data:ro",
        "--property=InaccessiblePaths=-/run/gizlet",
        "--property=PrivateTmp=yes",
        "--property=PrivateDevices=yes",
        "--property=NoNewPrivileges=yes",
        // Port 80, and files whatever their owner; without CAP_SYS_PTRACE and the
        // rest, /proc/1/root does not lead back into the hidden /data.
        "--property=CapabilityBoundingSet=CAP_NET_BIND_SERVICE CAP_DAC_OVERRIDE CAP_FOWNER CAP_CHOWN",
        "--property=ProtectKernelTunables=yes",
        "--property=ProtectKernelModules=yes",
        "--property=ProtectControlGroups=yes",
        "--property=RestrictSUIDSGID=yes",
        "--property=RestrictAddressFamilies=AF_INET AF_INET6 AF_NETLINK AF_UNIX",
        "--property=TimeoutStopSec=5",
        "--property=SyslogIdentifier=gizlet-files",
        "--expand-environment=no",
    ]
    .map(String::from)
    .to_vec();
    // The release under /data is the one thing there the service sees.
    if release.starts_with("/data") {
        args.push(format!("--property=BindReadOnlyPaths={}", safe(release)?));
    }
    args.push(format!("--unit={UNIT}"));
    args.extend([cli, "files".into(), "serve".into()]);
    Ok(args)
}

/// Where the TF2 card is mounted on Gizlet OS unless the disk settings say otherwise.
pub const TF2: &str = "/media/tf2";

/// Where r36-mount-disk mounts the TF2 card: `tf2=/media/NAME` in
/// `<prefix>/device/settings/r36-disks.conf`, or in `r36s-disks.conf` when
/// that file is missing, else [`TF2`]. A setting the mount script refuses
/// leaves the card unmounted, so it is not looked for elsewhere.
pub fn tf2_mount(prefix: &Path) -> Option<PathBuf> {
    let settings = prefix.join("device/settings");
    let config = ["r36-disks.conf", "r36s-disks.conf"].iter().map(|name| settings.join(name)).find(|path| path.exists());
    let Some(config) = config else { return Some(PathBuf::from(TF2)) };
    let Ok(text) = std::fs::read_to_string(&config) else { return Some(PathBuf::from(TF2)) };
    let (mut tf2, mut emmc) = (TF2.to_string(), "/media/emmc".to_string());
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else { continue };
        if key != "tf2" && key != "emmc" {
            continue;
        }
        let name = value.strip_prefix("/media/")?;
        if name.is_empty() || name.starts_with('.') || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
            return None;
        }
        if key == "tf2" { tf2 = value.to_string() } else { emmc = value.to_string() }
    }
    (tf2 != emmc).then(|| PathBuf::from(tf2))
}

/// The places the Launcher offers: the current profile's home folder, and
/// on Gizlet OS the TF2 card where its disk settings mount it.
pub fn places(home: PathBuf, prefix: &Path) -> (PathBuf, Option<PathBuf>) {
    (home, if cfg!(feature = "gizlet-os") { tf2_mount(prefix) } else { None })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tf2_card_is_where_the_disk_settings_mount_it() {
        let prefix = std::env::temp_dir().join(format!("gizlet-files-tf2-{}", std::process::id()));
        let settings = prefix.join("device/settings");
        let _ = std::fs::remove_dir_all(&prefix);
        std::fs::create_dir_all(&settings).unwrap();
        assert_eq!(tf2_mount(&prefix), Some(PathBuf::from("/media/tf2")));
        std::fs::write(settings.join("r36s-disks.conf"), "tf2=/media/games\n").unwrap();
        assert_eq!(tf2_mount(&prefix), Some(PathBuf::from("/media/games")), "the older name");
        std::fs::write(settings.join("r36-disks.conf"), "# cards\nemmc=/media/inside\ntf2=/media/roms_2\n").unwrap();
        assert_eq!(tf2_mount(&prefix), Some(PathBuf::from("/media/roms_2")), "the newer name wins");
        for bad in ["tf2=/mnt/roms", "tf2=/media/.x", "tf2=/media/a/b", "tf2=/media/emmc"] {
            std::fs::write(settings.join("r36-disks.conf"), bad).unwrap();
            assert_eq!(tf2_mount(&prefix), None, "{bad}");
        }
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn the_sandbox_sees_only_its_release_under_data() {
        let args = sandbox(Path::new("/data/device/launcher-releases/0.5.0/bin/cli"), Path::new("/data/device/launcher-releases/0.5.0")).unwrap();
        assert!(args.contains(&"--property=TemporaryFileSystem=/data:ro".to_string()));
        assert!(args.contains(&"--property=BindReadOnlyPaths=/data/device/launcher-releases/0.5.0".to_string()));
        assert!(args.contains(&"--unit=gizlet-files.service".to_string()));
        let caps = args.iter().find(|a| a.starts_with("--property=CapabilityBoundingSet=")).unwrap();
        assert!(!caps.contains("CAP_SYS_PTRACE") && !caps.contains("CAP_SYS_ADMIN") && caps.contains("CAP_NET_BIND_SERVICE"));
        assert_eq!(&args[args.len() - 3..], ["/data/device/launcher-releases/0.5.0/bin/cli", "files", "serve"]);
        let factory = sandbox(Path::new("/usr/lib/gizlet/launcher/bin/cli"), Path::new("/usr/lib/gizlet/launcher")).unwrap();
        assert!(!factory.iter().any(|a| a.starts_with("--property=BindReadOnlyPaths")));
        assert!(sandbox(Path::new("/data/a b/cli"), Path::new("/data/a b")).is_err());
    }
}
