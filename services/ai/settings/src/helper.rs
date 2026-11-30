//! Runs the package's helper (`HELPER settings ...`, for Tailscale its Go
//! program that talks to tailscaled's LocalAPI) on a worker thread.

use crate::page::{Action, Page};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

/// Longer than the helper's own deadline, which ends each command first.
const TIMEOUT: Duration = Duration::from_secs(25);

/// A run's outcome: why the action failed, if it did, and the page after it.
pub struct Done {
    pub failed: Option<String>,
    pub page: Result<Page, String>,
}

/// The helper beside this program: in the package's `bin`, from
/// `GIZLET_SERVICE_DIR` (this program runs through the runtime's loader, so
/// its own path names the loader, not the package).
pub fn helper_path() -> PathBuf {
    if let Some(dir) = std::env::var_os("GIZLET_SERVICE_DIR").filter(|d| !d.is_empty()) {
        return Path::new(&dir).join(crate::HELPER);
    }
    let arg0 = std::env::args_os().next().map(PathBuf::from).unwrap_or_default();
    let name = Path::new(crate::HELPER).file_name().unwrap_or_default();
    arg0.parent().unwrap_or(Path::new(".")).join(name)
}

fn run(helper: &Path, args: &[&str]) -> Result<String, String> {
    let mut child = Command::new(helper)
        .arg("settings")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run {}: {e}", helper.display()))?;
    let mut out = child.stdout.take().expect("piped");
    let mut err = child.stderr.take().expect("piped");
    let out = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        s
    });
    let err = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err.read_to_string(&mut s);
        s
    });
    let deadline = Instant::now() + TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("the settings helper did not answer in time".into());
            }
            Err(e) => return Err(e.to_string()),
        }
    };
    let (out, err) = (out.join().unwrap_or_default(), err.join().unwrap_or_default());
    if status.success() {
        Ok(out)
    } else {
        Err(err.lines().map(str::trim).rfind(|l| !l.is_empty()).map_or_else(|| format!("it exited with {status}"), String::from))
    }
}

/// Does `action`, if any, then reads the page, on a thread of its own.
pub fn start(helper: PathBuf, action: Option<Action>) -> Receiver<Done> {
    let (send, done) = mpsc::channel();
    std::thread::spawn(move || {
        let failed = action.and_then(|a| run(&helper, &a.args()).err());
        let page = run(&helper, &["show"]).and_then(|text| Page::parse(&text));
        let _ = send.send(Done { failed, page });
    });
    done
}
