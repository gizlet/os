//! Confirming an install an app asked for.
//!
//! Apps run as their own users, so a `gizlet store install` or `gizlet store upgrade` they run
//! reaches the root side through the broker in `gizlet run`, which asks the person here before
//! the Store's queue installs anything. An app cannot answer for them: it cannot make an input
//! device (`/dev/uinput` is root's).
//!
//! - With `/dev/gizlet-osd`, [`ask_install`] draws a bar on the hardware overlay above the app:
//!   who asks, what, its version and size, A to install and B to cancel. It reads the controls
//!   from evdev, holding the gamepads while the bar shows so the app does not see the answer,
//!   and waits for one. Home cancels too.
//! - Without it (older kernels, QEMU), the request waits as `<n>.json` in [`queue_dir`]
//!   (`/run/gizlet/confirm` on Gizlet OS) and [`ask_install`] says [`ConfirmResult::Deferred`]
//!   at once. The Launcher asks when it is back on screen ([`pending`]) and queues the install
//!   if the answer is yes; it deletes the request either way ([`forget`]).
//!
//! The bar is drawn on the CPU into the overlay's premultiplied ARGB buffer, as the volume
//! capsule is ([`gizlet_device::osd`]), with text from Gizlet Sans in the Runtime's `share/fonts`
//! (`GIZLET_FONT_DIR`), rasterized here from its outlines. It follows the profile's language.

use gizlet_base::settings::{self, Language};
use gizlet_device::osd::{sd_round_rect, sd_segment, Canvas};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// What an app asks the person to agree to. Installs from the Store may wait for the Launcher;
/// the others, which the host proxy asks for (`crate::host_broker`), are answered on the overlay
/// or not at all ([`ask_host`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// Installing a gizlet from the Store.
    #[default]
    Install,
    /// Installing a `.gzl` file from the home folder or a card.
    InstallLocal,
    /// Uninstalling an app.
    Uninstall,
    /// Replacing an app's saves with a backup.
    RestoreSaves,
    /// Deleting an app's saves.
    ClearSaves,
}

impl Action {
    fn is_install(&self) -> bool {
        *self == Action::Install
    }
}

/// An install an app asks for, or another action of [`Action`]'s.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallRequest {
    /// What it asks for; an install from the Store unless it says otherwise.
    #[serde(default, skip_serializing_if = "Action::is_install")]
    pub action: Action,
    /// The app that asks: its ID, and its name in the profile's language.
    pub requester_id: String,
    pub requester_name: String,
    /// The gizlet to install: its key (`github.com/<owner>/<repo>`, `gizlet.io/<owner>/<slug>`) and name.
    pub target_key: String,
    pub target_name: String,
    /// The version the Store would install, and the size of its package.
    pub version: String,
    pub size_bytes: u64,
    /// Optional extra detail appended to the facts line (e.g. required runtimes for batch installs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfirmResult {
    /// The person pressed A: install it.
    Accepted,
    /// B, or Home: do not.
    Declined,
    /// There is no overlay here: the request waits for the Launcher, which installs it if the
    /// person agrees there.
    Deferred,
}

/// Asks the person whether to install what `req` names, on the overlay above the running app,
/// and waits for the answer; or leaves the request for the Launcher where there is no overlay.
/// A request that cannot be left there either is declined.
pub fn ask_install(req: &InstallRequest) -> ConfirmResult {
    ask_install_in(&queue_dir(&gizlet_base::paths::prefix()), req, None)
}

/// One resolved Store app in a deferred host-proxy `store.install` batch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallItem {
    pub repo: String,
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
}

enum OverlayTurn {
    Answered(HostAnswer),
    NoOverlay(fs::File),
}

/// Acquires the confirmation turn lock, rejects locked-out callers, and tries the hardware overlay
/// when `/dev/gizlet-osd` is available. Returns the held turn lock when there is no overlay so the
/// caller can defer atomically under the same lock.
fn ask_overlay_turn(dir: &Path, req: &InstallRequest) -> OverlayTurn {
    let settings = settings::current();
    let lang = settings.language.resolve();
    // One request at a time, from asking to recording the answer: requests an app sends at once
    // would otherwise each pass the check below before a wrong answer keeps it out, and give it
    // more than one guess.
    let turn = match take_turn(dir) {
        Ok(turn) => turn,
        Err(error) => {
            eprintln!("gizlet: cannot wait for the confirmation's turn: {error}");
            return OverlayTurn::Answered(HostAnswer::Declined);
        }
    };
    // An app that answered wrongly earlier this boot is not asked for again.
    if locked_out(dir, &req.requester_id) {
        return OverlayTurn::Answered(HostAnswer::LockedOut);
    }
    #[cfg(target_os = "linux")]
    if let Some(step) = overlay::ask(req, lang, settings.swap_ab) {
        return OverlayTurn::Answered(match step {
            Step::Accepted => HostAnswer::Accepted,
            Step::Wrong => {
                if let Err(error) = lock_out(dir, &req.requester_id) {
                    eprintln!("gizlet: cannot keep {} from asking again: {error}", req.requester_id);
                }
                HostAnswer::LockedOut
            }
            Step::Declined | Step::Next => HostAnswer::Declined,
        });
    }
    let _ = (lang, settings.swap_ab);
    OverlayTurn::NoOverlay(turn)
}

/// [`ask_install`], leaving a deferred request in `dir`: the broker's CLI passes
/// [`queue_dir`] of its data root, the one the Launcher reads.
pub fn ask_install_in(dir: &Path, req: &InstallRequest, channel: Option<gizlet_packages::store::Channel>) -> ConfirmResult {
    let _turn = match ask_overlay_turn(dir, req) {
        OverlayTurn::Answered(HostAnswer::Accepted) => return ConfirmResult::Accepted,
        OverlayTurn::Answered(_) => return ConfirmResult::Declined,
        OverlayTurn::NoOverlay(turn) => turn,
    };
    match defer_on(dir, req, channel) {
        Ok(_) => ConfirmResult::Deferred,
        Err(error) => {
            eprintln!("gizlet: cannot leave the install request for the Launcher: {error}");
            ConfirmResult::Declined
        }
    }
}

/// How the person answered what the host proxy asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostAnswer {
    Accepted,
    /// B or Home.
    Declined,
    /// A wrong sequence, now or earlier this boot: the app may not ask again until the next boot.
    LockedOut,
    /// There is no hardware overlay here: the install request was written to the Launcher queue
    /// and the caller should exit so the session hands the screen to `--open confirm`.
    Deferred,
    /// There is no overlay to ask on here; nothing is done.
    Unavailable,
}

/// Asks the person on the overlay whether to let `req.requester_id` do what `req` says, as
/// [`ask_install_in`] asks, for what the host proxy guards ([`Action::InstallLocal`],
/// [`Action::Uninstall`], [`Action::RestoreSaves`], [`Action::ClearSaves`]). It never waits for
/// the Launcher: without the overlay, nothing happens.
pub fn ask_host(dir: &Path, req: &InstallRequest) -> HostAnswer {
    match ask_overlay_turn(dir, req) {
        OverlayTurn::Answered(answer) => answer,
        OverlayTurn::NoOverlay(_turn) => HostAnswer::Unavailable,
    }
}

/// Asks the person whether to install the Store app batch `items` requested through the host
/// proxy (`store.install`). Uses `/dev/gizlet-osd` when available; otherwise leaves the full
/// batch in `dir` and returns [`HostAnswer::Deferred`] so the session can hand the screen to
/// the built-in Launcher's confirmation dialog.
pub fn ask_host_install(dir: &Path, req: &InstallRequest, items: &[InstallItem]) -> HostAnswer {
    let _turn = match ask_overlay_turn(dir, req) {
        OverlayTurn::Answered(answer) => return answer,
        OverlayTurn::NoOverlay(turn) => turn,
    };
    match defer_batch(dir, req, items) {
        Ok(_) => HostAnswer::Deferred,
        Err(error) => {
            eprintln!("gizlet: cannot leave the install request for the Launcher: {error}");
            HostAnswer::Unavailable
        }
    }
}

// ============================================================================
// The sequence that answers
// ============================================================================
//
// Apps stay in the `input` group with the evdev nodes as Debian makes them (0660 root:input):
// flutter-pi opens them through libinput with O_RDWR, as other SDL and udev input code may, so
// taking write access away would leave those apps without controls. An app can therefore write
// presses into a controller, and a grab does not stop that. What it cannot do is see the overlay
// or the Launcher's screen. So neither asks for A alone: each request shows three D-pad
// directions drawn for it from the kernel's CSPRNG (getrandom), and only those three, in order,
// then A, install. B (or Home) cancels. Any other press, a wrong direction or an early A
// included, declines, and the app that asked may not ask again until the next boot
// ([`locked_out`]), so it cannot simply guess again: one guess in 64. A plain B carries no penalty.

/// A direction of the D-pad, in the sequence that installs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Direction {
    Up,
    Down,
    Left,
    Right,
}

impl Direction {
    pub fn arrow(self) -> &'static str {
        match self {
            Direction::Up => "↑",
            Direction::Down => "↓",
            Direction::Left => "←",
            Direction::Right => "→",
        }
    }
}

/// How many directions a sequence has.
pub const SEQUENCE_LEN: usize = 3;

/// A press, as the sequence reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Dir(Direction),
    A,
    B,
    /// Home: leaves, as B.
    Home,
    /// Any other button.
    Other,
}

/// Where a sequence stands after a press.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Right so far.
    Next,
    /// The directions, then A: install.
    Accepted,
    /// B or Home: do not, and no penalty.
    Declined,
    /// Anything else: do not, and the app that asked may not ask again this boot.
    Wrong,
}

/// The directions shown for one request, and how many have been pressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sequence {
    keys: [Direction; SEQUENCE_LEN],
    entered: usize,
}

impl Sequence {
    /// A new sequence from the kernel's CSPRNG.
    pub fn draw() -> io::Result<Sequence> {
        let mut bytes = [0u8; SEQUENCE_LEN];
        random(&mut bytes)?;
        Ok(Sequence::of(bytes.map(|b| [Direction::Up, Direction::Down, Direction::Left, Direction::Right][usize::from(b & 3)])))
    }

    pub fn of(keys: [Direction; SEQUENCE_LEN]) -> Sequence {
        Sequence { keys, entered: 0 }
    }

    pub fn keys(&self) -> [Direction; SEQUENCE_LEN] {
        self.keys
    }

    /// How many of the directions have been pressed.
    pub fn entered(&self) -> usize {
        self.entered
    }

    /// The arrows, spaced: `↑ ← ↓`.
    pub fn arrows(&self) -> String {
        self.keys.map(Direction::arrow).join(" ")
    }

    pub fn press(&mut self, key: Key) -> Step {
        match key {
            Key::B | Key::Home => Step::Declined,
            Key::Dir(d) if self.entered < SEQUENCE_LEN && d == self.keys[self.entered] => {
                self.entered += 1;
                Step::Next
            }
            Key::A if self.entered == SEQUENCE_LEN => Step::Accepted,
            _ => Step::Wrong,
        }
    }
}

/// Fills `buf` from the kernel's CSPRNG.
fn random(buf: &mut [u8]) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        let mut filled = 0;
        while filled < buf.len() {
            // SAFETY: writes at most the rest of `buf`.
            let n = unsafe { libc::getrandom(buf[filled..].as_mut_ptr().cast(), buf.len() - filled, 0) };
            if n < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            filled += n as usize;
        }
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        // SAFETY: `buf` is at most 256 bytes, getentropy's limit.
        if unsafe { libc::getentropy(buf.as_mut_ptr().cast(), buf.len()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = buf;
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

/// Waits for the turn to ask, held until the file returned is dropped: `confirm.lock` beside the
/// queue `queue`, root's alone.
pub fn take_turn(queue: &Path) -> io::Result<fs::File> {
    let path = queue.with_file_name("confirm.lock");
    gizlet_base::users::create_traversable_parents(&path)?;
    let mut options = fs::File::options();
    options.create(true).truncate(false).write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options.open(&path)?;
    file.lock()?;
    Ok(file)
}

/// Where apps that answered a confirmation wrongly are kept out until the next boot: beside the
/// queue `queue` (`/run/gizlet/confirm-locked` on Gizlet OS), root's alone.
pub fn lockout_dir(queue: &Path) -> PathBuf {
    queue.with_file_name("confirm-locked")
}

/// Keeps `requester` from asking to install anything until the next boot.
pub fn lock_out(queue: &Path, requester: &str) -> io::Result<()> {
    if !gizlet_base::names::is_valid_id(requester) {
        return Err(io::Error::other(format!("{requester:?} is not an app ID")));
    }
    let dir = lockout_dir(queue);
    create_private_dir(&dir)?;
    write_private(&dir.join(requester), b"")
}

/// Whether `requester` answered a confirmation wrongly this boot.
pub fn locked_out(queue: &Path, requester: &str) -> bool {
    gizlet_base::names::is_valid_id(requester) && lockout_dir(queue).join(requester).exists()
}

/// What an app is told when its request is refused for a wrong sequence, now or earlier this boot.
pub fn lockout_message(requester: &str) -> String {
    format!(
        "the confirmation was not answered with the sequence it showed, so nothing was installed; \
         {requester} cannot ask to install anything again until the handheld restarts"
    )
}

/// What the host proxy tells an app refused for a wrong sequence, now or earlier this boot.
pub fn host_lockout_message(requester: &str) -> String {
    format!(
        "the confirmation was not answered with the sequence it showed, so nothing was done; \
         {requester} cannot ask for another confirmation until the handheld restarts"
    )
}

// ============================================================================
// Requests waiting for the Launcher
// ============================================================================

/// Where requests wait on Gizlet OS: emptied by every boot, readable only by root.
pub const QUEUE: &str = "/run/gizlet/confirm";
const SCHEMA: u32 = 1;

/// Where requests wait for the data root `prefix`: [`QUEUE`] on Gizlet OS, else `run/confirm` in it.
pub fn queue_dir(prefix: &Path) -> PathBuf {
    if cfg!(feature = "gizlet-os") && gizlet_base::paths::is_system_data_root(prefix) {
        PathBuf::from(QUEUE)
    } else {
        prefix.join("run/confirm")
    }
}

/// A request in the queue, and its file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    pub path: PathBuf,
    pub request: InstallRequest,
    /// The channel the app asked for (`--dev`) or the Store chose, which the install keeps.
    pub channel: Option<gizlet_packages::store::Channel>,
    /// Pre-resolved Store app batch items from `store.install`; empty for single CLI requests.
    pub items: Vec<InstallItem>,
}

#[derive(Serialize, Deserialize)]
struct Stored {
    schema: u32,
    /// `stable` or `dev`, when the request names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    channel: Option<String>,
    /// Pre-resolved Store app batch items from `store.install`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    items: Vec<InstallItem>,
    #[serde(flatten)]
    request: InstallRequest,
}

/// The number of a request's file, `<n>.json`.
fn number(name: &str) -> Option<u64> {
    let digits = name.strip_suffix(".json")?;
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())).then(|| digits.parse().ok()).flatten()
}

/// Leaves `req` in `dir` for the Launcher, as the next `<n>.json`, and returns its file. The same
/// app asking again for the same gizlet before anyone answered replaces its request.
pub fn defer(dir: &Path, req: &InstallRequest) -> io::Result<PathBuf> {
    defer_on(dir, req, None)
}

/// [`defer`], keeping the channel the install is to come from.
pub fn defer_on(dir: &Path, req: &InstallRequest, channel: Option<gizlet_packages::store::Channel>) -> io::Result<PathBuf> {
    defer_with(dir, req, channel, &[])
}

/// [`defer`], keeping a pre-resolved Store app batch from the host proxy's `store.install`.
pub fn defer_batch(dir: &Path, req: &InstallRequest, items: &[InstallItem]) -> io::Result<PathBuf> {
    defer_with(dir, req, None, items)
}

fn same_target(existing: &Pending, req: &InstallRequest, items: &[InstallItem]) -> bool {
    if existing.request.requester_id != req.requester_id {
        return false;
    }
    match (existing.items.is_empty(), items.is_empty()) {
        (true, true) => existing.request.target_key.eq_ignore_ascii_case(&req.target_key),
        (false, false) => {
            if existing.items.len() != items.len() {
                return false;
            }
            let mut a: Vec<String> = existing.items.iter().map(|i| i.repo.to_ascii_lowercase()).collect();
            let mut b: Vec<String> = items.iter().map(|i| i.repo.to_ascii_lowercase()).collect();
            a.sort();
            b.sort();
            a == b
        }
        _ => false,
    }
}

fn defer_with(
    dir: &Path,
    req: &InstallRequest,
    channel: Option<gizlet_packages::store::Channel>,
    items: &[InstallItem],
) -> io::Result<PathBuf> {
    create_private_dir(dir)?;
    let stored = Stored {
        schema: SCHEMA,
        channel: channel.map(|c| c.as_str().to_string()),
        items: items.to_vec(),
        request: req.clone(),
    };
    let bytes = serde_json::to_vec_pretty(&stored).map_err(io::Error::other)?;
    if let Some(same) = pending(dir).into_iter().find(|p| same_target(p, req, items)) {
        if same.request != *req || same.channel != channel || same.items != items {
            let part = dir.join(format!(".{}-replace.part", std::process::id()));
            write_private(&part, &bytes)?;
            fs::rename(&part, &same.path)?;
        }
        return Ok(same.path);
    }
    let names = fs::read_dir(dir)?.flatten().filter_map(|e| number(&e.file_name().to_string_lossy()));
    let mut n = names.max().map_or(1, |n| n + 1);
    // Written whole beside it, then linked to a name no other request has: the Launcher never
    // reads half a request, and two apps asking at once each get their own.
    let part = dir.join(format!(".{}-{n}.part", std::process::id()));
    write_private(&part, &bytes)?;
    let result = loop {
        let path = dir.join(format!("{n}.json"));
        match fs::hard_link(&part, &path) {
            Ok(()) => break Ok(path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => break Err(e),
        }
    };
    let _ = fs::remove_file(&part);
    result
}

/// The requests waiting in `dir`, oldest first. A request that cannot be read is deleted, as
/// nobody can answer it; one from a newer Launcher is left alone.
pub fn pending(dir: &Path) -> Vec<Pending> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    let mut found: Vec<(u64, Pending)> = Vec::new();
    for entry in entries.flatten() {
        let Some(n) = number(&entry.file_name().to_string_lossy()) else { continue };
        let path = entry.path();
        let stored = fs::read(&path).ok().and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
        match stored {
            Some(value) if value.get("schema").and_then(serde_json::Value::as_u64).is_some_and(|s| s > u64::from(SCHEMA)) => {}
            Some(value) => match serde_json::from_value::<Stored>(value) {
                Ok(stored)
                    if stored
                        .items
                        .iter()
                        .all(|item| gizlet_packages::store::is_repo(&item.repo) && gizlet_base::names::is_valid_id(&item.id)) =>
                {
                    let channel = stored.channel.as_deref().and_then(gizlet_packages::store::Channel::parse);
                    found.push((n, Pending { path, request: stored.request, channel, items: stored.items }))
                }
                Ok(_) | Err(_) => {
                    let _ = fs::remove_file(&path);
                }
            },
            None => {
                let _ = fs::remove_file(&path);
            }
        }
    }
    found.sort_by_key(|(n, _)| *n);
    found.into_iter().map(|(_, p)| p).collect()
}

/// Deletes an answered request; one already gone is fine.
pub fn forget(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Makes `dir` readable only by its owner. Its parents keep the usual modes: apps go through
/// `/run/gizlet/profile`, so `/run/gizlet` must stay traversable.
fn create_private_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        gizlet_base::users::create_traversable_parents(dir)?;
        match fs::DirBuilder::new().mode(0o700).create(dir) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && dir.is_dir() => Ok(()),
            result => result,
        }
    }
    #[cfg(not(unix))]
    fs::create_dir_all(dir)
}

fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let mut options = fs::File::options();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

// ============================================================================
// The bar's layout
// ============================================================================

/// The bar's size at scale 1, the R36S's 640×480, with room for its shadow: the overlay's largest.
const DESIGN_W: f32 = 448.0;
const DESIGN_H: f32 = 128.0;

/// A rectangle in the overlay window's pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    fn cx(&self) -> f32 {
        self.x + self.w / 2.0
    }

    fn cy(&self) -> f32 {
        self.y + self.h / 2.0
    }

    #[cfg(test)]
    fn contains(&self, other: &Rect) -> bool {
        other.x >= self.x - 0.01 && other.y >= self.y - 0.01 && other.right() <= self.right() + 0.01 && other.bottom() <= self.bottom() + 0.01
    }
}

/// Where the bar goes on a screen, aligned to the 4 pixels the overlay plane needs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geometry {
    pub crtc_w: u32,
    pub crtc_h: u32,
    pub win_x: i32,
    pub win_y: i32,
    pub win_w: u32,
    pub win_h: u32,
    pub scale: f32,
    /// The bar itself, inside the window, which leaves room for its shadow.
    pub panel: Rect,
}

impl Geometry {
    /// The bar centered at the top of a `crtc_w`×`crtc_h` screen, within the overlay's
    /// `max_w`×`max_h`; None for a screen or overlay too small for it.
    pub fn for_screen(crtc_w: u32, crtc_h: u32, max_w: u32, max_h: u32) -> Option<Geometry> {
        if crtc_w < 240 || crtc_h < 160 || max_w < 160 || max_h < 48 {
            return None;
        }
        let raw = (crtc_w as f32 / 640.0).min(crtc_h as f32 / 480.0).clamp(0.6, 2.0);
        let fit = (max_w.min(crtc_w) as f32 / DESIGN_W).min(max_h as f32 / DESIGN_H);
        let scale = raw.min(fit);
        let win_w = (((DESIGN_W * scale).floor() as u32) & !3).min(max_w & !3).min(crtc_w & !3);
        let win_h = (((DESIGN_H * scale).floor() as u32) & !3).min(max_h & !3).min(crtc_h & !3);
        if win_w < 160 || win_h < 48 {
            return None;
        }
        let win_x = ((crtc_w - win_w) / 2) & !3;
        let win_y = (((10.0 * scale) as u32) & !3).min(crtc_h.saturating_sub(win_h) & !3);
        let (pad_x, pad_top, pad_bottom) = (8.0 * scale, 6.0 * scale, 10.0 * scale);
        let panel = Rect { x: pad_x, y: pad_top, w: win_w as f32 - pad_x * 2.0, h: win_h as f32 - pad_top - pad_bottom };
        Some(Geometry { crtc_w, crtc_h, win_x: win_x as i32, win_y: win_y as i32, win_w, win_h, scale, panel })
    }

    /// The window as the volume capsule's [`gizlet_device::osd::Layout`], which the overlay device takes.
    pub fn osd_layout(&self) -> gizlet_device::osd::Layout {
        gizlet_device::osd::Layout {
            crtc_w: self.crtc_w,
            crtc_h: self.crtc_h,
            win_x: self.win_x,
            win_y: self.win_y,
            win_w: self.win_w,
            win_h: self.win_h,
            scale: self.scale,
            pill_x: self.panel.x,
            pill_y: self.panel.y,
            pill_w: self.panel.w,
            pill_h: self.panel.h,
            slide_px: 0.0,
        }
    }
}

/// How wide text is: Gizlet Sans's advances, or a stand-in in tests.
pub trait Measure {
    fn width(&self, text: &str, px: f32, bold: bool) -> f32;
}

/// One line of text: left-aligned at `x`, its capitals centered on `mid`, never wider than `max_w`.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub text: String,
    pub x: f32,
    pub mid: f32,
    pub px: f32,
    pub bold: bool,
    pub max_w: f32,
    pub color: [u8; 3],
}

/// What the bar shows, placed.
#[derive(Clone, Debug, PartialEq)]
pub struct Bar {
    pub geometry: Geometry,
    pub icon: Rect,
    /// What the icon shows.
    pub glyph: Glyph,
    /// The column the three lines share.
    pub text: Rect,
    pub lines: Vec<Line>,
    /// The A (install) and B (cancel) buttons, and their labels.
    pub accept: Rect,
    pub decline: Rect,
    pub labels: [Line; 2],
    /// The sequence to press, across the bottom of the bar: never cut, so every arrow shows.
    pub prompt: Line,
}

const WHITE: [u8; 3] = [0xf3, 0xf5, 0xf8];
const MUTED: [u8; 3] = [0x9a, 0xa3, 0xb5];
const ACCENT: [u8; 3] = [0x34, 0xb6, 0xff];
const ON_ACCENT: [u8; 3] = [0x06, 0x12, 0x1c];

struct Words {
    asks: &'static str,
    install: &'static str,
    cancel: &'static str,
    /// What to press, from the fullest to the shortest; `{}` is the arrows.
    prompts: [&'static str; 3],
}

fn words(lang: Language, action: Action) -> Words {
    match (lang.resolve(), action) {
        (Language::En, Action::Install | Action::InstallLocal) => Words {
            asks: "{} wants to install",
            install: "Install",
            cancel: "Cancel",
            prompts: ["Press {}, then A to install · B to cancel", "Press {}, then A · B cancels", "{}, then A"],
        },
        (Language::En, Action::Uninstall) => Words {
            asks: "{} wants to uninstall",
            install: "Uninstall",
            cancel: "Cancel",
            prompts: ["Press {}, then A to uninstall · B to cancel", "Press {}, then A · B cancels", "{}, then A"],
        },
        (Language::En, Action::RestoreSaves) => Words {
            asks: "{} wants to replace the saves of",
            install: "Restore",
            cancel: "Cancel",
            prompts: ["Press {}, then A to restore · B to cancel", "Press {}, then A · B cancels", "{}, then A"],
        },
        (Language::En, Action::ClearSaves) => Words {
            asks: "{} wants to delete the saves of",
            install: "Delete",
            cancel: "Cancel",
            prompts: ["Press {}, then A to delete · B to cancel", "Press {}, then A · B cancels", "{}, then A"],
        },
        (_, Action::Install | Action::InstallLocal) => {
            Words { asks: "{} 请求安装", install: "安装", cancel: "取消", prompts: ["依次按 {}，再按 A 安装 · B 取消", "依次按 {}，再按 A", "{} 再按 A"] }
        }
        (_, Action::Uninstall) => {
            Words { asks: "{} 请求卸载", install: "卸载", cancel: "取消", prompts: ["依次按 {}，再按 A 卸载 · B 取消", "依次按 {}，再按 A", "{} 再按 A"] }
        }
        (_, Action::RestoreSaves) => Words {
            asks: "{} 请求覆盖还原存档",
            install: "还原",
            cancel: "取消",
            prompts: ["依次按 {}，再按 A 还原 · B 取消", "依次按 {}，再按 A", "{} 再按 A"],
        },
        (_, Action::ClearSaves) => Words {
            asks: "{} 请求清空存档",
            install: "清空",
            cancel: "取消",
            prompts: ["依次按 {}，再按 A 清空 · B 取消", "依次按 {}，再按 A", "{} 再按 A"],
        },
    }
}

/// What the bar and the Launcher's dialog say to press for `sequence`, in `lang`: the fullest
/// wording that fits `max_w`, as the arrows must never be cut.
pub fn prompt_text(lang: Language, sequence: &Sequence, measure: &dyn Measure, max_w: f32, px: f32, bold: bool) -> String {
    prompt_text_for(lang, Action::Install, sequence, measure, max_w, px, bold)
}

/// [`prompt_text`] for what `action` asks.
fn prompt_text_for(lang: Language, action: Action, sequence: &Sequence, measure: &dyn Measure, max_w: f32, px: f32, bold: bool) -> String {
    let arrows = sequence.arrows();
    let prompts = words(lang, action).prompts.map(|p| p.replace("{}", &arrows));
    prompts.iter().find(|p| measure.width(p, px, bold) <= max_w).unwrap_or(&prompts[prompts.len() - 1]).clone()
}

/// A size as the Launcher shows one: `1.5 MB`.
fn size_text(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if unit == 0 || v >= 100.0 {
        format!("{:.0} {}", v, UNITS[unit])
    } else {
        format!("{:.1} {}", v, UNITS[unit])
    }
}

/// `text` cut with an ellipsis until it is at most `max_w` wide.
pub fn fit(measure: &dyn Measure, text: &str, max_w: f32, px: f32, bold: bool) -> String {
    let text = text.trim();
    if measure.width(text, px, bold) <= max_w {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    for keep in (0..chars.len()).rev() {
        let kept: String = chars[..keep].iter().collect();
        let cut = kept.trim_end_matches(|c: char| c.is_whitespace() || "·-–—:：,，、/".contains(c)).to_owned() + "…";
        if measure.width(&cut, px, bold) <= max_w {
            return cut;
        }
    }
    String::new()
}

/// Places what `req` says on the bar for `geometry`, in `lang`, every line fitted to its column.
pub fn compose(req: &InstallRequest, lang: Language, geometry: &Geometry, measure: &dyn Measure, sequence: &Sequence) -> Bar {
    let s = geometry.scale;
    let panel = geometry.panel;
    let words = words(lang, req.action);
    // The sequence takes a strip across the bottom; the rest is laid out above it.
    let strip = 26.0 * s;
    let upper = Rect { h: panel.h - strip, ..panel };
    let cy = upper.cy();

    let icon_size = (40.0 * s).min(upper.h - 16.0 * s);
    let icon = Rect { x: panel.x + 16.0 * s, y: cy - icon_size / 2.0, w: icon_size, h: icon_size };

    let (button_px, small_px, title_px) = (14.0 * s, 13.0 * s, 18.0 * s);
    let disc = 20.0 * s;
    let disc_gap = 8.0 * s;
    let btn_pad = 12.0 * s;
    let label_w = measure.width(words.install, button_px, true).max(measure.width(words.cancel, button_px, true));
    let button_w = (btn_pad * 2.0 + disc + disc_gap + label_w).clamp(88.0 * s, 124.0 * s);
    let button_h = (28.0 * s).min((upper.h - 20.0 * s) / 2.0);
    let gap = 6.0 * s;
    let buttons_x = panel.right() - 16.0 * s - button_w;
    let accept = Rect { x: buttons_x, y: cy - gap / 2.0 - button_h, w: button_w, h: button_h };
    let decline = Rect { x: buttons_x, y: cy + gap / 2.0, w: button_w, h: button_h };
    let label = |text: &str, button: &Rect, color: [u8; 3]| {
        let max_w = (button.w - btn_pad * 2.0 - disc - disc_gap).max(0.0);
        let fitted = fit(measure, text, max_w, button_px, true);
        let tw = measure.width(&fitted, button_px, true);
        let group_w = disc + disc_gap + tw;
        let start_x = button.x + ((button.w - group_w) * 0.5).max(btn_pad);
        let x = start_x + disc + disc_gap;
        Line { text: fitted, x, mid: button.cy(), px: button_px, bold: true, max_w, color }
    };
    let labels = [label(words.install, &accept, ON_ACCENT), label(words.cancel, &decline, WHITE)];

    let text = Rect { x: icon.right() + 14.0 * s, y: upper.y + 6.0 * s, w: 0.0, h: upper.h - 12.0 * s };
    let text = Rect { w: (buttons_x - 14.0 * s - text.x).max(0.0), ..text };
    let max_w = text.w;

    // The requester's name is what gets cut, so the sentence around it stays whole; where the
    // sentence leaves no room for it, the name alone says who asks.
    let (before, after) = words.asks.split_once("{}").unwrap_or(("", words.asks));
    let frame_w = measure.width(&format!("{before}{after}"), small_px, false);
    let room = max_w - frame_w;
    let asks = if room >= measure.width("WW…", small_px, false) {
        let name = fit(measure, &req.requester_name, room, small_px, false);
        fit(measure, &format!("{before}{name}{after}"), max_w, small_px, false)
    } else {
        fit(measure, &req.requester_name, max_w, small_px, false)
    };
    // Saves have no version: only their size, which cannot be had back.
    let version = req.version.trim();
    let mut facts = match (version.is_empty(), req.action) {
        (true, Action::ClearSaves) if lang.resolve() == Language::En => format!("{} · cannot be undone", size_text(req.size_bytes)),
        (true, Action::ClearSaves | Action::RestoreSaves) if lang.resolve() != Language::En => format!("{} · 不可撤销", size_text(req.size_bytes)),
        (true, _) => size_text(req.size_bytes),
        (false, _) => {
            let version = if version.starts_with('v') { version.to_owned() } else { format!("v{version}") };
            format!("{version} · {}", size_text(req.size_bytes))
        }
    };
    if let Some(detail) = req.detail.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        facts = format!("{facts} · {detail}");
    }
    let facts = fit(measure, &facts, max_w, small_px, false);
    let target = fit(measure, &req.target_name, max_w, title_px, true);
    let lines = vec![
        Line { text: asks, x: text.x, mid: cy - 22.0 * s, px: small_px, bold: false, max_w, color: MUTED },
        Line { text: target, x: text.x, mid: cy, px: title_px, bold: true, max_w, color: WHITE },
        Line { text: facts, x: text.x, mid: cy + 21.0 * s, px: small_px, bold: false, max_w, color: MUTED },
    ];
    let prompt_x = panel.x + 16.0 * s;
    let prompt_w = panel.w - 32.0 * s;
    let prompt = Line {
        text: prompt_text_for(lang, req.action, sequence, measure, prompt_w, small_px, true),
        x: prompt_x,
        mid: panel.bottom() - 16.5 * s,
        px: small_px,
        bold: true,
        max_w: prompt_w,
        color: ACCENT,
    };
    Bar { geometry: *geometry, icon, glyph: Glyph::of(req.action), text, lines, accept, decline, labels, prompt }
}

// ============================================================================
// Drawing
// ============================================================================

/// The answer a button gives, for showing it pressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pressed {
    Accept,
    Decline,
}

/// Draws text into a canvas: Gizlet Sans, or a stand-in in tests.
pub trait Glyphs: Measure {
    /// Draws `text` from `x`, with its baseline at `baseline`.
    #[allow(clippy::too_many_arguments)]
    fn draw(&self, canvas: &mut Canvas, text: &str, x: f32, baseline: f32, px: f32, bold: bool, color: [u8; 3]);
}

/// Where a line's baseline goes: Gizlet Sans centers its capitals and Han characters about
/// 0.375 em above it.
fn baseline(line: &Line) -> f32 {
    line.mid + 0.375 * line.px
}

/// Draws `bar` into `canvas`, which is its window's size, with `pressed` lit.
pub fn render(canvas: &mut Canvas, bar: &Bar, glyphs: &dyn Glyphs, pressed: Option<Pressed>) {
    canvas.clear();
    let s = bar.geometry.scale;
    let panel = bar.geometry.panel;
    let radius = 18.0 * s;
    let (pcx, pcy, phx, phy) = (panel.cx(), panel.cy(), panel.w / 2.0, panel.h / 2.0);
    let shadow_dy = 3.5 * s;
    let spread = 8.0 * s;
    let rim = s.max(1.0);
    for y in 0..canvas.h {
        let fy = y as f32 + 0.5;
        for x in 0..canvas.w {
            let fx = x as f32 + 0.5;
            let d = sd_round_rect(fx, fy, pcx, pcy, phx, phy, radius);
            if d > -1.0 {
                let ds = sd_round_rect(fx, fy - shadow_dy, pcx, pcy, phx, phy, radius);
                if ds < spread {
                    let t = (1.0 - ds.max(0.0) / spread).clamp(0.0, 1.0);
                    canvas.blend_over(x, y, 0, 0, 0, t * t * 0.5);
                }
            }
            if d < 1.0 {
                let cover = (0.5 - d).clamp(0.0, 1.0);
                canvas.blend_over(x, y, 0x14, 0x17, 0x1e, cover * 0.95);
                let rim_cover = cover * (d + rim + 0.5).clamp(0.0, 1.0);
                if rim_cover > 0.001 {
                    canvas.blend_over(x, y, 0xff, 0xff, 0xff, rim_cover * 0.15);
                }
            }
        }
    }

    draw_icon(canvas, &bar.icon, s, bar.glyph);
    let lit = |which| pressed == Some(which);
    draw_button(canvas, &bar.accept, if lit(Pressed::Accept) { [0x8a, 0xd8, 0xff] } else { ACCENT }, 1.0);
    draw_button(canvas, &bar.decline, [0xff, 0xff, 0xff], if lit(Pressed::Decline) { 0.32 } else { 0.12 });
    for (line, letter, button) in [(&bar.labels[0], "A", &bar.accept), (&bar.labels[1], "B", &bar.decline)] {
        let disc = 20.0 * s;
        let (dx, dy) = (line.x - 8.0 * s - disc / 2.0, button.cy());
        fill_circle(canvas, dx, dy, disc / 2.0, line.color, 1.0);
        let px = 13.0 * s;
        let fill = if line.color == ON_ACCENT { ACCENT } else { [0x14, 0x17, 0x1e] };
        let w = glyphs.width(letter, px, true);
        glyphs.draw(canvas, letter, dx - w / 2.0, dy + 0.375 * px, px, true, fill);
        glyphs.draw(canvas, &line.text, line.x, baseline(line), line.px, line.bold, line.color);
    }
    for line in bar.lines.iter().chain([&bar.prompt]) {
        glyphs.draw(canvas, &line.text, line.x, baseline(line), line.px, line.bold, line.color);
    }
}

fn pixels(canvas: &Canvas, r: &Rect, margin: f32) -> (std::ops::Range<u32>, std::ops::Range<u32>) {
    let x0 = (r.x - margin).max(0.0) as u32;
    let y0 = (r.y - margin).max(0.0) as u32;
    let x1 = ((r.right() + margin).ceil().max(0.0) as u32).min(canvas.w);
    let y1 = ((r.bottom() + margin).ceil().max(0.0) as u32).min(canvas.h);
    (x0..x1, y0..y1)
}

fn draw_button(canvas: &mut Canvas, r: &Rect, color: [u8; 3], opacity: f32) {
    let (xs, ys) = pixels(canvas, r, 2.0);
    for y in ys {
        for x in xs.clone() {
            let d = sd_round_rect(x as f32 + 0.5, y as f32 + 0.5, r.cx(), r.cy(), r.w / 2.0, r.h / 2.0, r.h / 2.0);
            let cover = (0.5 - d).clamp(0.0, 1.0);
            if cover > 0.001 {
                canvas.blend_over(x, y, color[0], color[1], color[2], cover * opacity);
            }
        }
    }
}

fn fill_circle(canvas: &mut Canvas, cx: f32, cy: f32, radius: f32, color: [u8; 3], opacity: f32) {
    let r = Rect { x: cx - radius, y: cy - radius, w: radius * 2.0, h: radius * 2.0 };
    let (xs, ys) = pixels(canvas, &r, 2.0);
    for y in ys {
        for x in xs.clone() {
            let d = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt() - radius;
            let cover = (0.5 - d).clamp(0.0, 1.0);
            if cover > 0.001 {
                canvas.blend_over(x, y, color[0], color[1], color[2], cover * opacity);
            }
        }
    }
}

/// What the bar's icon shows: what agreeing does, at a glance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Glyph {
    /// Installing: a download arrow on the Store's blue.
    Install,
    /// A backup put over the saves there: an arrow turning back around a clock, on amber.
    Restore,
    /// Saves or an app deleted: a bin on red.
    Delete,
}

impl Glyph {
    pub fn of(action: Action) -> Glyph {
        match action {
            Action::Install | Action::InstallLocal => Glyph::Install,
            Action::RestoreSaves => Glyph::Restore,
            Action::Uninstall | Action::ClearSaves => Glyph::Delete,
        }
    }

    /// The tile's color at its top and at its bottom.
    fn tile(self) -> ([u8; 3], [u8; 3]) {
        match self {
            Glyph::Install => ([0x34, 0xb6, 0xff], [0x27, 0x9f, 0xf0]),
            Glyph::Restore => ([0xff, 0xb3, 0x40], [0xf0, 0x8c, 0x1a]),
            Glyph::Delete => ([0xff, 0x6b, 0x6b], [0xe0, 0x40, 0x48]),
        }
    }

    /// How far `(fx, fy)` is from the strokes, drawn on a tile 44 `unit`s wide centered at `(cx, cy)`.
    fn distance(self, fx: f32, fy: f32, cx: f32, cy: f32, unit: f32) -> f32 {
        let seg = |ax: f32, ay: f32, bx: f32, by: f32| sd_segment(fx, fy, cx + ax * unit, cy + ay * unit, cx + bx * unit, cy + by * unit);
        match self {
            Glyph::Install => seg(0.0, -11.0, 0.0, 4.0).min(seg(-7.0, -3.0, 0.0, 4.0)).min(seg(7.0, -3.0, 0.0, 4.0)).min(seg(-11.0, 11.0, 11.0, 11.0)),
            Glyph::Delete => {
                let lid = seg(-11.0, -7.0, 11.0, -7.0).min(seg(-4.0, -7.0, -4.0, -11.0)).min(seg(-4.0, -11.0, 4.0, -11.0)).min(seg(4.0, -11.0, 4.0, -7.0));
                let body = seg(-8.0, -3.0, -7.0, 11.0).min(seg(-7.0, 11.0, 7.0, 11.0)).min(seg(7.0, 11.0, 8.0, -3.0));
                lid.min(body).min(seg(-2.5, 0.0, -2.5, 7.0)).min(seg(2.5, 0.0, 2.5, 7.0))
            }
            Glyph::Restore => {
                // A ring open at nine o'clock, running anticlockwise from eight round to ten, where
                // its head points on into the gap; the hands of a clock inside.
                let r = 11.0 * unit;
                let (vx, vy) = (fx - cx, fy - cy);
                let open = 150f32.to_radians();
                let end = |a: f32| (cx + r * a.cos(), cy + r * a.sin());
                let ring = if vy.atan2(vx).abs() > open {
                    let ((x0, y0), (x1, y1)) = (end(open), end(-open));
                    ((fx - x0).hypot(fy - y0)).min((fx - x1).hypot(fy - y1))
                } else {
                    (vx.hypot(vy) - r).abs()
                };
                // The head, at ten o'clock, along the way the ring runs there.
                let (tx, ty) = end(-open);
                let (dx, dy) = ((-open).sin(), -(-open).cos());
                let (nx, ny) = (-dy, dx);
                let size = 5.0 * unit;
                let head = sd_segment(fx, fy, tx, ty, tx - (dx - nx) * size, ty - (dy - ny) * size)
                    .min(sd_segment(fx, fy, tx, ty, tx - (dx + nx) * size, ty - (dy + ny) * size));
                ring.min(head).min(seg(0.0, -6.0, 0.0, 0.0)).min(seg(0.0, 0.0, 4.5, 3.0))
            }
        }
    }
}

/// A rounded square in `glyph`'s color with its strokes in white.
fn draw_icon(canvas: &mut Canvas, r: &Rect, s: f32, glyph: Glyph) {
    let (cx, cy) = (r.cx(), r.cy());
    let unit = r.w / 44.0;
    let stroke = 1.5 * unit;
    let (top, bottom) = glyph.tile();
    let (xs, ys) = pixels(canvas, r, 2.0);
    for y in ys {
        for x in xs.clone() {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let d = sd_round_rect(fx, fy, cx, cy, r.w / 2.0, r.h / 2.0, 12.0 * s);
            let cover = (0.5 - d).clamp(0.0, 1.0);
            if cover > 0.001 {
                let t = ((fy - r.y) / r.h).clamp(0.0, 1.0);
                let mix = |i: usize| (top[i] as f32 + (bottom[i] as f32 - top[i] as f32) * t).round() as u8;
                canvas.blend_over(x, y, mix(0), mix(1), mix(2), cover);
            }
            let cover = (0.5 - (glyph.distance(fx, fy, cx, cy, unit) - stroke)).clamp(0.0, 1.0);
            if cover > 0.001 {
                canvas.blend_over(x, y, 0xff, 0xff, 0xff, cover);
            }
        }
    }
}

// ============================================================================
// Gizlet Sans, rasterized on the CPU
// ============================================================================

/// A font file, memory-mapped where it can be, so only the glyphs drawn are read.
struct FontFile {
    #[cfg(unix)]
    map: (*const u8, usize),
    #[cfg(not(unix))]
    bytes: Vec<u8>,
}

impl FontFile {
    fn open(path: &Path) -> Option<FontFile> {
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let file = fs::File::open(path).ok()?;
            let len = usize::try_from(file.metadata().ok()?.len()).ok()?;
            if len < 12 {
                return None;
            }
            let ptr = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_PRIVATE, file.as_raw_fd(), 0) };
            if ptr == libc::MAP_FAILED || ptr.is_null() {
                return None;
            }
            let font = FontFile { map: (ptr.cast::<u8>().cast_const(), len) };
            font.face().filter(|face| face.units_per_em() > 0)?;
            Some(font)
        }
        #[cfg(not(unix))]
        {
            let font = FontFile { bytes: fs::read(path).ok()? };
            font.face().filter(|face| face.units_per_em() > 0)?;
            Some(font)
        }
    }

    fn bytes(&self) -> &[u8] {
        #[cfg(unix)]
        {
            unsafe { std::slice::from_raw_parts(self.map.0, self.map.1) }
        }
        #[cfg(not(unix))]
        {
            &self.bytes
        }
    }

    fn face(&self) -> Option<ttf_parser::Face<'_>> {
        ttf_parser::Face::parse(self.bytes(), 0).ok()
    }
}

#[cfg(unix)]
impl Drop for FontFile {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.map.0.cast_mut().cast(), self.map.1) };
    }
}

/// Gizlet Sans, regular and bold.
pub struct Fonts {
    regular: FontFile,
    bold: FontFile,
}

impl Fonts {
    /// The Runtime's Gizlet Sans: from `GIZLET_FONT_DIR`, else the Runtime this boot runs.
    pub fn discover() -> Option<Fonts> {
        let prefix = gizlet_base::paths::prefix();
        let dirs = std::env::var_os("GIZLET_FONT_DIR")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .into_iter()
            .chain(
                [PathBuf::from("/run/gizlet-ota-runtime"), prefix.join("device/runtime/1-current"), prefix.join("device/runtime/1")]
                    .map(|root| root.join("share/fonts")),
            );
        dirs.into_iter().find_map(|dir| Fonts::load(&dir))
    }

    pub fn load(dir: &Path) -> Option<Fonts> {
        Some(Fonts { regular: FontFile::open(&dir.join("GizletSans-Regular.ttf"))?, bold: FontFile::open(&dir.join("GizletSans-Bold.ttf"))? })
    }

    fn file(&self, bold: bool) -> &FontFile {
        if bold {
            &self.bold
        } else {
            &self.regular
        }
    }
}

fn glyph_of(face: &ttf_parser::Face<'_>, c: char) -> ttf_parser::GlyphId {
    face.glyph_index(c).or_else(|| face.glyph_index('?')).unwrap_or(ttf_parser::GlyphId(0))
}

impl Measure for Fonts {
    fn width(&self, text: &str, px: f32, bold: bool) -> f32 {
        let Some(face) = self.file(bold).face() else { return 0.0 };
        let scale = px / face.units_per_em() as f32;
        text.chars().map(|c| face.glyph_hor_advance(glyph_of(&face, c)).unwrap_or(0) as f32 * scale).sum()
    }
}

impl Glyphs for Fonts {
    fn draw(&self, canvas: &mut Canvas, text: &str, x: f32, baseline: f32, px: f32, bold: bool, color: [u8; 3]) {
        let Some(face) = self.file(bold).face() else { return };
        let scale = px / face.units_per_em() as f32;
        let mut pen = x;
        for c in text.chars() {
            let id = glyph_of(&face, c);
            let mut outline = Outline { scale, x: pen, y: baseline, segments: Vec::new(), start: (0.0, 0.0), at: (0.0, 0.0) };
            if face.outline_glyph(id, &mut outline).is_some() {
                fill(canvas, &outline.segments, color);
            }
            pen += face.glyph_hor_advance(id).unwrap_or(0) as f32 * scale;
        }
    }
}

/// A glyph's outline in the canvas's pixels, as line segments.
struct Outline {
    scale: f32,
    x: f32,
    y: f32,
    segments: Vec<((f32, f32), (f32, f32))>,
    start: (f32, f32),
    at: (f32, f32),
}

impl Outline {
    fn point(&self, x: f32, y: f32) -> (f32, f32) {
        (self.x + x * self.scale, self.y - y * self.scale)
    }

    fn line(&mut self, to: (f32, f32)) {
        self.segments.push((self.at, to));
        self.at = to;
    }
}

impl ttf_parser::OutlineBuilder for Outline {
    fn move_to(&mut self, x: f32, y: f32) {
        self.at = self.point(x, y);
        self.start = self.at;
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let to = self.point(x, y);
        self.line(to);
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let (from, control, to) = (self.at, self.point(x1, y1), self.point(x, y));
        const STEPS: usize = 6;
        for i in 1..=STEPS {
            let t = i as f32 / STEPS as f32;
            let u = 1.0 - t;
            self.line((u * u * from.0 + 2.0 * u * t * control.0 + t * t * to.0, u * u * from.1 + 2.0 * u * t * control.1 + t * t * to.1));
        }
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let (p0, p1, p2, p3) = (self.at, self.point(x1, y1), self.point(x2, y2), self.point(x, y));
        const STEPS: usize = 8;
        for i in 1..=STEPS {
            let t = i as f32 / STEPS as f32;
            let u = 1.0 - t;
            let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
            self.line((a * p0.0 + b * p1.0 + c * p2.0 + d * p3.0, a * p0.1 + b * p1.1 + c * p2.1 + d * p3.1));
        }
    }

    fn close(&mut self) {
        if self.at != self.start {
            let start = self.start;
            self.line(start);
        }
    }
}

/// Fills the closed outline `segments` into `canvas` with anti-aliased coverage: each segment
/// adds the signed area it covers to an accumulation buffer, whose running sum along a row is
/// the coverage of each pixel.
fn fill(canvas: &mut Canvas, segments: &[((f32, f32), (f32, f32))], color: [u8; 3]) {
    if segments.is_empty() {
        return;
    }
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for &((ax, ay), (bx, by)) in segments {
        x0 = x0.min(ax).min(bx);
        y0 = y0.min(ay).min(by);
        x1 = x1.max(ax).max(bx);
        y1 = y1.max(ay).max(by);
    }
    let (left, top) = (x0.floor(), y0.floor());
    let w = (x1.ceil() - left) as usize + 2;
    let h = (y1.ceil() - top) as usize + 1;
    if w > 4096 || h > 4096 {
        return;
    }
    let coverage = accumulate(segments, left, top, w, h);
    for row in 0..h {
        let y = top as i64 + row as i64;
        if y < 0 || y >= i64::from(canvas.h) {
            continue;
        }
        let mut sum = 0.0f32;
        for col in 0..w {
            sum += coverage[row * w + col];
            let x = left as i64 + col as i64;
            let cover = sum.abs().min(1.0);
            if cover > 0.002 && x >= 0 && x < i64::from(canvas.w) {
                canvas.blend_over(x as u32, y as u32, color[0], color[1], color[2], cover);
            }
        }
    }
}

/// The signed-area accumulation buffer of `segments`, offset by (`left`, `top`), `w`×`h`.
fn accumulate(segments: &[((f32, f32), (f32, f32))], left: f32, top: f32, w: usize, h: usize) -> Vec<f32> {
    let mut acc = vec![0.0f32; w * h + 2];
    for &((ax, ay), (bx, by)) in segments {
        let (p0, p1) = ((ax - left, ay - top), (bx - left, by - top));
        if (p0.1 - p1.1).abs() <= f32::EPSILON {
            continue;
        }
        let (dir, p0, p1) = if p0.1 < p1.1 { (1.0, p0, p1) } else { (-1.0, p1, p0) };
        let dxdy = (p1.0 - p0.0) / (p1.1 - p0.1);
        let mut x = p0.0;
        let first = p0.1.max(0.0) as usize;
        if p0.1 < 0.0 {
            x -= p0.1 * dxdy;
        }
        let last = (p1.1.ceil().max(0.0) as usize).min(h);
        for y in first..last {
            let start = y * w;
            let dy = ((y + 1) as f32).min(p1.1) - (y as f32).max(p0.1);
            let next = x + dxdy * dy;
            let d = dy * dir;
            let (xa, xb) = if x < next { (x, next) } else { (next, x) };
            let (xa, xb) = (xa.max(0.0), xb.max(0.0).min(w as f32 - 1.0));
            let floor = xa.floor();
            let i0 = floor as usize;
            let ceil = xb.ceil();
            let i1 = ceil as usize;
            if i1 <= i0 + 1 {
                let mid = 0.5 * (xa + xb) - floor;
                acc[start + i0] += d - d * mid;
                acc[start + i0 + 1] += d * mid;
            } else {
                let inv = (xb - xa).recip();
                let f0 = xa - floor;
                let a0 = 0.5 * inv * (1.0 - f0) * (1.0 - f0);
                let f1 = xb - ceil + 1.0;
                let am = 0.5 * inv * f1 * f1;
                acc[start + i0] += d * a0;
                if i1 == i0 + 2 {
                    acc[start + i0 + 1] += d * (1.0 - a0 - am);
                } else {
                    let a1 = inv * (1.5 - f0);
                    acc[start + i0 + 1] += d * (a1 - a0);
                    for i in i0 + 2..i1 - 1 {
                        acc[start + i] += d * inv;
                    }
                    let a2 = a1 + (i1 - i0 - 3) as f32 * inv;
                    acc[start + i1 - 1] += d * (1.0 - a2 - am);
                }
                acc[start + i1] += d * am;
            }
            x = next;
        }
    }
    acc
}

// ============================================================================
// The controls
// ============================================================================

/// The evdev keys of a gamepad's digital positions, by their names in gizlet-device-input's
/// `POSITIONS`, so A and B are found wherever the device's mapping puts them.
pub(crate) const KEYS: [(u16, &str); 17] = [
    (0x130, "south"),
    (0x131, "east"),
    (0x133, "north"),
    (0x134, "west"),
    (0x136, "left_shoulder"),
    (0x137, "right_shoulder"),
    (0x138, "left_trigger"),
    (0x139, "right_trigger"),
    (0x13a, "back"),
    (0x13b, "start"),
    (0x13c, "guide"),
    (0x13d, "left_stick"),
    (0x13e, "right_stick"),
    (0x220, "dpad_up"),
    (0x221, "dpad_down"),
    (0x222, "dpad_left"),
    (0x223, "dpad_right"),
];

/// The positions of [`KEYS`] that are pressed, as gizlet-device-input's `Pad`: a digital
/// trigger counts as fully pulled.
pub(crate) fn pad_of(pressed: &[bool; KEYS.len()]) -> gizlet_device_input::Pad {
    let mut pad = gizlet_device_input::Pad::default();
    for ((_, name), _) in KEYS.iter().zip(pressed).filter(|(_, down)| **down) {
        match *name {
            "left_trigger" => pad.axes[4] = 1.0,
            "right_trigger" => pad.axes[5] = 1.0,
            name => {
                if let Some(i) = gizlet_device_input::POSITIONS.iter().position(|p| *p == name) {
                    pad.buttons[i] = true;
                }
            }
        }
    }
    pad
}

/// `ABS_X`/`ABS_Y` (left stick, including stickless D-Pad-as-Left-Stick emulation),
/// `ABS_Z`/`ABS_RZ` (analog triggers, e.g. canonical virtual Xbox 360 L2/R2),
/// and `ABS_HAT0X`/`ABS_HAT0Y` (a D-pad reported as a hat axis).
pub(crate) const ABS_X: u16 = 0x00;
pub(crate) const ABS_Y: u16 = 0x01;
pub(crate) const ABS_Z: u16 = 0x02;
pub(crate) const ABS_RZ: u16 = 0x05;
pub(crate) const ABS_HAT0X: u16 = 0x10;
pub(crate) const ABS_HAT0Y: u16 = 0x11;

/// The trigger position of [`KEYS`] an analog trigger axis `code` at `value` within `[min, max]`
/// holds down past 50% travel (so custom mappings assigning confirm buttons to `left_trigger` or
/// `right_trigger` keep working with canonical virtual gamepads).
pub(crate) fn trigger_key(code: u16, value: i32, min: i32, max: i32) -> Option<(usize, bool)> {
    let name = match code {
        ABS_Z => "left_trigger",
        ABS_RZ => "right_trigger",
        _ => return None,
    };
    let span = (max as i64) - (min as i64);
    if span <= 0 {
        return None;
    }
    let idx = KEYS.iter().position(|(_, n)| *n == name)?;
    let pulled = ((value as i64) - (min as i64)) * 2 >= span;
    Some((idx, pulled))
}

/// The D-pad positions of [`KEYS`] a hat axis `code` at `value` holds down: the two it moves
/// between, each with whether it is down. None for any other axis.
pub(crate) fn hat_keys(code: u16, value: i32) -> Option<[(usize, bool); 2]> {
    let index = |name: &str| KEYS.iter().position(|(_, n)| *n == name);
    let (low, high) = match code {
        ABS_HAT0X => (index("dpad_left")?, index("dpad_right")?),
        ABS_HAT0Y => (index("dpad_up")?, index("dpad_down")?),
        _ => return None,
    };
    Some([(low, value < 0), (high, value > 0)])
}

/// The D-pad positions of [`KEYS`] a left-stick axis `code` at `value` within `[min, max]` holds
/// down past 50% deflection (so `gizlet-inputd`'s D-Pad-as-Left-Stick emulation works in install
/// confirmations). None for any other axis or degenerate range.
pub(crate) fn stick_keys(code: u16, value: i32, min: i32, max: i32) -> Option<[(usize, bool); 2]> {
    let index = |name: &str| KEYS.iter().position(|(_, n)| *n == name);
    let (low, high) = match code {
        ABS_X => (index("dpad_left")?, index("dpad_right")?),
        ABS_Y => (index("dpad_up")?, index("dpad_down")?),
        _ => return None,
    };
    let span = (max as i64) - (min as i64);
    if span <= 0 {
        return None;
    }
    let mid = (min as f64) + (span as f64) * 0.5;
    let threshold = (span as f64) * 0.25; // 50% of half-span
    let delta = (value as f64) - mid;
    Some([(low, delta <= -threshold), (high, delta >= threshold)])
}

/// Which of [`KEYS`] a controller holds, and which may count as a press: one seen up since the bar
/// showed, so a button held when it appeared, or still held from an earlier press, answers nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Presses {
    /// Down at the last look at the controller's state.
    down: [bool; KEYS.len()],
    /// Per-source held bits so analog stick centering never cancels a held physical D-pad button/hat.
    key_down: [bool; KEYS.len()],
    hat_down: [bool; KEYS.len()],
    stick_down: [bool; KEYS.len()],
    /// Left-stick `[ABS_X, ABS_Y]` `(min, max)` bounds used by [`stick_keys`].
    stick_bounds: [Option<(i32, i32)>; 2],
    /// Analog trigger `[ABS_Z, ABS_RZ]` `(min, max)` bounds used by [`trigger_key`].
    trigger_bounds: [Option<(i32, i32)>; 2],
    /// Seen up since the bar showed.
    armed: [bool; KEYS.len()],
    /// Held by an event already counted: a hat axis repeats its value, and a key its press.
    held: [bool; KEYS.len()],
}

/// An evdev `EV_KEY` and `EV_ABS`.
const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;

impl Presses {
    /// As the bar shows, with `down` held now: nothing held counts until it is let go.
    fn arm(down: [bool; KEYS.len()]) -> Presses {
        Self::arm_with_axes(
            down,
            [Some((-32768, 32767)), Some((-32768, 32767))],
            [Some((0, 255)), Some((0, 255))],
        )
    }

    fn arm_with_axes(
        down: [bool; KEYS.len()],
        stick_bounds: [Option<(i32, i32)>; 2],
        trigger_bounds: [Option<(i32, i32)>; 2],
    ) -> Presses {
        Presses {
            down,
            key_down: down,
            hat_down: [false; KEYS.len()],
            stick_down: [false; KEYS.len()],
            stick_bounds,
            trigger_bounds,
            armed: down.map(|d| !d),
            held: down,
        }
    }

    /// One evdev event; adds what it presses, by index in [`KEYS`], to `pressed`.
    fn event(&mut self, kind: u16, code: u16, value: i32, pressed: &mut Vec<usize>) {
        let touched: Vec<usize> = match kind {
            EV_KEY if value != 2 => {
                if let Some(i) = KEYS.iter().position(|(c, _)| *c == code) {
                    self.key_down[i] = value == 1;
                    vec![i]
                } else {
                    Vec::new()
                }
            }
            EV_ABS => {
                if let Some(pairs) = hat_keys(code, value) {
                    let mut out = Vec::with_capacity(2);
                    for (i, d) in pairs {
                        self.hat_down[i] = d;
                        out.push(i);
                    }
                    out
                } else if matches!(code, ABS_X | ABS_Y) {
                    let slot = usize::from(code == ABS_Y);
                    if let Some((min, max)) = self.stick_bounds[slot] {
                        if let Some(pairs) = stick_keys(code, value, min, max) {
                            let mut out = Vec::with_capacity(2);
                            for (i, d) in pairs {
                                self.stick_down[i] = d;
                                out.push(i);
                            }
                            out
                        } else {
                            Vec::new()
                        }
                    } else {
                        Vec::new()
                    }
                } else if matches!(code, ABS_Z | ABS_RZ) {
                    let slot = usize::from(code == ABS_RZ);
                    if let Some((min, max)) = self.trigger_bounds[slot] {
                        if let Some((i, d)) = trigger_key(code, value, min, max) {
                            self.stick_down[i] = d;
                            vec![i]
                        } else {
                            Vec::new()
                        }
                    } else {
                        Vec::new()
                    }
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        };
        for i in touched {
            let down = self.key_down[i] || self.hat_down[i] || self.stick_down[i];
            if down && self.armed[i] && !self.held[i] {
                pressed.push(i);
                self.held[i] = true;
            } else if !down {
                self.armed[i] = true;
                self.held[i] = false;
            }
        }
    }

    /// The controller's state read after its events (`now`): a press its events missed, as on a
    /// device the app grabbed first, counts once, when it goes down.
    fn state(&mut self, now: [bool; KEYS.len()], pressed: &mut Vec<usize>) {
        let before = self.down;
        self.down = now;
        for i in 0..KEYS.len() {
            if !now[i] {
                self.key_down[i] = false;
                self.hat_down[i] = false;
                self.stick_down[i] = false;
                self.armed[i] = true;
                self.held[i] = false;
            } else if !before[i] && self.armed[i] && !self.held[i] {
                pressed.push(i);
                self.held[i] = true;
            }
        }
    }
}

/// What `key` does to `sequence`, where `directions` says whether any controller the bar reads
/// can press a direction (D-pad keys or a hat axis). Without one nobody could enter the sequence,
/// so a press that would be wrong only declines: no lockout for what the person could not do.
fn step_for(sequence: &mut Sequence, key: Key, directions: bool) -> Step {
    match sequence.press(key) {
        Step::Wrong if !directions => Step::Declined,
        step => step,
    }
}

/// The key the press of [`KEYS`]`[index]` is under `config`, with Swap A/B applied.
fn key_of(config: &gizlet_device_input::InputConfig, index: usize) -> Key {
    use gizlet_device_input::Button;
    let mut pressed = [false; KEYS.len()];
    pressed[index] = true;
    let presses = pad_of(&pressed);
    if presses.buttons[gizlet_device_input::GUIDE] {
        return Key::Home;
    }
    let buttons = config.resolve_presses(&presses);
    for (button, key) in [
        (Button::Up, Key::Dir(Direction::Up)),
        (Button::Down, Key::Dir(Direction::Down)),
        (Button::Left, Key::Dir(Direction::Left)),
        (Button::Right, Key::Dir(Direction::Right)),
        (Button::A, Key::A),
        (Button::B, Key::B),
    ] {
        if buttons[button as usize] {
            return key;
        }
    }
    Key::Other
}

// ============================================================================
// The overlay and the controls (Gizlet OS)
// ============================================================================

#[cfg(target_os = "linux")]
mod overlay {
    use super::*;
    use gizlet_device::osd::linux::HardwareOsd;
    use gizlet_device_input::InputConfig;
    use std::time::{Duration, Instant};

    /// How long to wait for the volume capsule to give the overlay back.
    const BUSY_WAIT: Duration = Duration::from_secs(3);
    const FRAME: Duration = Duration::from_millis(16);

    /// Asks on the overlay; None when it cannot here: no overlay, no fonts, no controls, or a
    /// failure before the bar showed.
    pub(super) fn ask(req: &InstallRequest, lang: Language, swap_ab: bool) -> Option<Step> {
        if !Path::new("/dev/gizlet-osd").exists() {
            return None;
        }
        let fonts = Fonts::discover().or_else(|| {
            eprintln!("gizlet: no Gizlet Sans for the confirmation bar; the Launcher asks instead");
            None
        })?;
        let mut pads = pad::Pads::open();
        if pads.is_empty() {
            eprintln!("gizlet: no controls to answer the confirmation bar; the Launcher asks instead");
            return None;
        }
        // Suspend only per-app remapping while grabbed so the hardware confirm bar
        // follows Profile defaults cleanly. Declared after `pads` so Rust drops the
        // lease (with synchronous State ACK) before `pads` releases EVIOCGRAB.
        #[cfg(target_os = "linux")]
        let _inputd_suspend = gizlet_controllers::inputd::InputdSuspendLease::acquire(
            gizlet_controllers::inputd::OverrideSuspendMode::AppOnly,
        );
        let mut osd = open_osd()?;
        let info = osd.refresh_info().ok()?;
        let geometry = Geometry::for_screen(info.crtc_w, info.crtc_h, info.max_w, info.max_h)?;
        let layout = geometry.osd_layout();
        // Drawn for this request alone; without it the Launcher asks instead.
        let mut sequence = match Sequence::draw() {
            Ok(sequence) => sequence,
            Err(error) => {
                eprintln!("gizlet: no random sequence for the confirmation bar ({error}); the Launcher asks instead");
                return None;
            }
        };
        let bar = compose(req, lang, &geometry, &fonts, &sequence);
        let mut canvas = Canvas::new(geometry.win_w, geometry.win_h);
        render(&mut canvas, &bar, &fonts, None);
        for alpha in [64u8, 128, 192, 255] {
            if let Err(error) = osd.present(&layout, &canvas, alpha, 0) {
                eprintln!("gizlet: the confirmation bar cannot show: {error}");
                return None;
            }
            std::thread::sleep(FRAME);
        }
        let mut config = InputConfig::load_mapping();
        // When `gizlet-inputd` is active, it already applies Profile defaults on the
        // virtual gamepad; avoid applying `swap_ab` a second time.
        #[cfg(target_os = "linux")]
        let apply_local_swap = !gizlet_controllers::inputd::is_active() && swap_ab;
        #[cfg(not(target_os = "linux"))]
        let apply_local_swap = swap_ab;
        config.swap_ab(apply_local_swap);
        pads.arm();
        let answer = 'answered: loop {
            for index in pads.wait(Duration::from_millis(100)) {
                match step_for(&mut sequence, key_of(&config, index), pads.directions()) {
                    Step::Next => {}
                    step => break 'answered step,
                }
            }
        };
        let pressed = if answer == Step::Accepted { Pressed::Accept } else { Pressed::Decline };
        render(&mut canvas, &bar, &fonts, Some(pressed));
        let _ = osd.present(&layout, &canvas, 255, 0);
        std::thread::sleep(Duration::from_millis(140));
        for alpha in [170u8, 85] {
            let _ = osd.present(&layout, &canvas, alpha, 0);
            std::thread::sleep(FRAME);
        }
        let _ = osd.hide();
        Some(answer)
    }

    /// The overlay, once the volume capsule, which holds it while it shows, lets it go.
    fn open_osd() -> Option<HardwareOsd> {
        let started = Instant::now();
        loop {
            match HardwareOsd::open_if_present() {
                Ok(Some(osd)) => return Some(osd),
                Ok(None) => return None,
                Err(error) if error.raw_os_error() == Some(libc::EBUSY) && started.elapsed() < BUSY_WAIT => {
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(error) => {
                    eprintln!("gizlet: the overlay for the confirmation bar is not available: {error}");
                    return None;
                }
            }
        }
    }

    mod pad {
        //! The gamepads, read straight from evdev and grabbed while the bar shows when they can
        //! be, so the app does not take the answer as its own input. A device the app grabbed
        //! first still says which buttons are down (`EVIOCGKEY`), which is read too.
        use super::super::{
            hat_keys, stick_keys, trigger_key, Presses, ABS_HAT0X, ABS_HAT0Y, ABS_RZ, ABS_X,
            ABS_Y, ABS_Z, KEYS,
        };
        const ABS_RX: u16 = 0x03;
        const ABS_RY: u16 = 0x04;
        use std::fs::{File, OpenOptions};
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::OpenOptionsExt;
        use std::path::PathBuf;
        use std::time::{Duration, Instant};

        /// `EVIOCGBIT(EV_ABS, 8)`: the axes a device has.
        const EVIOCGBIT_ABS: libc::c_ulong = (2 << 30) | (8 << 16) | (0x45 << 8) | 0x23;
        /// `BTN_DPAD_UP` to `BTN_DPAD_RIGHT`.
        const DPAD: [u16; 4] = [0x220, 0x221, 0x222, 0x223];
        const KEY_BYTES: usize = 0x300 / 8;
        /// `EVIOCGKEY(len)`: `_IOC(_IOC_READ, 'E', 0x18, len)`.
        const EVIOCGKEY: libc::c_ulong = (2 << 30) | ((KEY_BYTES as libc::c_ulong) << 16) | (0x45 << 8) | 0x18;
        /// `EVIOCGBIT(EV_KEY, len)`: `_IOC(_IOC_READ, 'E', 0x20 + EV_KEY, len)`.
        const EVIOCGBIT_KEY: libc::c_ulong = (2 << 30) | ((KEY_BYTES as libc::c_ulong) << 16) | (0x45 << 8) | 0x21;
        /// `EVIOCGABS(abs)`: `_IOR('E', 0x40 + abs, struct input_absinfo)`, 24 bytes.
        const fn eviocgabs(abs: u16) -> libc::c_ulong {
            (2 << 30) | (24 << 16) | (0x45 << 8) | (0x40 + abs as libc::c_ulong)
        }
        /// `EVIOCGRAB`: `_IOW('E', 0x90, int)`.
        const EVIOCGRAB: libc::c_ulong = (1 << 30) | (4 << 16) | (0x45 << 8) | 0x90;
        /// The face buttons: a device with one is a gamepad.
        const FACE: [u16; 4] = [0x130, 0x131, 0x133, 0x134];
        const N: usize = KEYS.len();

        struct Device {
            path: PathBuf,
            file: File,
            grabbed: bool,
            /// It has D-pad keys or a hat axis: it can enter the sequence.
            directions: bool,
            presses: Presses,
        }

        impl Drop for Device {
            fn drop(&mut self) {
                if self.grabbed {
                    unsafe { libc::ioctl(self.file.as_raw_fd(), EVIOCGRAB as _, 0) };
                }
            }
        }

        fn bit(bits: &[u8], code: u16) -> bool {
            bits.get(code as usize / 8).is_some_and(|b| b & (1 << (code % 8)) != 0)
        }

        fn keys(file: &File, request: libc::c_ulong) -> Option<[u8; KEY_BYTES]> {
            let mut bits = [0u8; KEY_BYTES];
            (unsafe { libc::ioctl(file.as_raw_fd(), request as _, bits.as_mut_ptr()) } >= 0).then_some(bits)
        }

        #[derive(Default)]
        pub struct Pads {
            devices: Vec<Device>,
            scanned: Option<Instant>,
        }

        impl Pads {
            pub fn open() -> Pads {
                let mut pads = Pads::default();
                pads.scan();
                pads
            }

            pub fn is_empty(&self) -> bool {
                self.devices.is_empty()
            }

            /// Every device with A and B's positions, grabbed; one already open stays.
            fn scan(&mut self) {
                self.scanned = Some(Instant::now());
                let Ok(dir) = std::fs::read_dir("/dev/input") else { return };
                for entry in dir.flatten() {
                    let path = entry.path();
                    if !entry.file_name().to_string_lossy().starts_with("event") || self.devices.iter().any(|d| d.path == path) {
                        continue;
                    }
                    let Ok(file) = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC).open(&path) else { continue };
                    // Ignore app-controlled virtual devices from GIZLET_UINPUT_SOCK so an app
                    // can never spoof an install confirmation press, and skip raw physical
                    // gamepads whenever gizlet-inputd exposes canonical virtual pads.
                    if gizlet_device::virtual_input::is_broker_device_fd(file.as_raw_fd())
                        || gizlet_controllers::inputd::should_skip_physical_gamepad(file.as_raw_fd())
                    {
                        continue;
                    }
                    let Some(caps) = keys(&file, EVIOCGBIT_KEY) else { continue };
                    if !FACE.iter().any(|&code| bit(&caps, code)) {
                        continue;
                    }
                    let mut axes = [0u8; 8];
                    let has_axes = unsafe { libc::ioctl(file.as_raw_fd(), EVIOCGBIT_ABS as _, axes.as_mut_ptr()) } >= 0;
                    let mut stick_bounds = [None, None];
                    let mut trigger_bounds = [None, None];
                    if has_axes {
                        for (slot, axis) in [(0, ABS_X), (1, ABS_Y)] {
                            if bit(&axes, axis) {
                                let mut info = [0i32; 6];
                                if unsafe { libc::ioctl(file.as_raw_fd(), eviocgabs(axis) as _, info.as_mut_ptr()) } >= 0
                                    && info[2] > info[1]
                                {
                                    stick_bounds[slot] = Some((info[1], info[2]));
                                }
                            }
                        }
                        if bit(&axes, ABS_RX) && bit(&axes, ABS_RY) {
                            for (slot, axis) in [(0, ABS_Z), (1, ABS_RZ)] {
                                if bit(&axes, axis) {
                                    let mut info = [0i32; 6];
                                    if unsafe { libc::ioctl(file.as_raw_fd(), eviocgabs(axis) as _, info.as_mut_ptr()) } >= 0
                                        && info[2] > info[1]
                                    {
                                        trigger_bounds[slot] = Some((info[1], info[2]));
                                    }
                                }
                            }
                        }
                    }
                    let directions = DPAD.iter().any(|&code| bit(&caps, code))
                        || (has_axes && [ABS_HAT0X, ABS_HAT0Y].iter().any(|&axis| bit(&axes, axis)))
                        || (stick_bounds[0].is_some() && stick_bounds[1].is_some());
                    let grabbed = unsafe { libc::ioctl(file.as_raw_fd(), EVIOCGRAB as _, 1) } == 0;
                    let mut device = Device {
                        path,
                        file,
                        grabbed,
                        directions,
                        presses: Presses::arm_with_axes([false; N], stick_bounds, trigger_bounds),
                    };
                    device.drain();
                    let Some(down) = device.look() else { continue };
                    device.presses = Presses::arm_with_axes(down, stick_bounds, trigger_bounds);
                    self.devices.push(device);
                }
            }

            /// From now on, a button counts once it has been seen up.
            pub fn arm(&mut self) {
                for device in &mut self.devices {
                    device.drain();
                    if let Some(down) = device.look() {
                        device.presses = Presses::arm_with_axes(
                            down,
                            device.presses.stick_bounds,
                            device.presses.trigger_bounds,
                        );
                    }
                }
            }

            /// Whether any controller read can press a direction.
            pub fn directions(&self) -> bool {
                self.devices.iter().any(|d| d.directions)
            }

            /// Waits up to `timeout` for input; the indexes in [`KEYS`] of the presses since the last
            /// look, in the order they came.
            pub fn wait(&mut self, timeout: Duration) -> Vec<usize> {
                let mut fds: Vec<libc::pollfd> =
                    self.devices.iter().map(|d| libc::pollfd { fd: d.file.as_raw_fd(), events: libc::POLLIN, revents: 0 }).collect();
                if fds.is_empty() {
                    std::thread::sleep(timeout);
                } else {
                    unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout.as_millis() as libc::c_int) };
                }
                if self.scanned.is_none_or(|t| t.elapsed() >= Duration::from_secs(2)) {
                    self.scan();
                }
                let mut presses = Vec::new();
                self.devices.retain_mut(|device| {
                    let Some(pressed) = device.read() else { return false };
                    presses.extend(pressed);
                    true
                });
                presses
            }
        }

        impl Device {
            /// Drops what waited before the bar showed.
            fn drain(&mut self) {
                let mut events: [libc::input_event; 64] = unsafe { std::mem::zeroed() };
                while unsafe { libc::read(self.file.as_raw_fd(), events.as_mut_ptr().cast(), std::mem::size_of_val(&events)) } > 0 {}
            }

            /// Which of [`KEYS`] are down now, a hat axis's positions included; None when the device is gone.
            fn look(&self) -> Option<[bool; N]> {
                let bits = keys(&self.file, EVIOCGKEY)?;
                let mut down = KEYS.map(|(code, _)| bit(&bits, code));
                for axis in [ABS_HAT0X, ABS_HAT0Y] {
                    let mut info = [0i32; 6];
                    if unsafe { libc::ioctl(self.file.as_raw_fd(), eviocgabs(axis) as _, info.as_mut_ptr()) } >= 0 {
                        for (i, held) in hat_keys(axis, info[0]).into_iter().flatten() {
                            down[i] |= held;
                        }
                    }
                }
                for (slot, axis) in [(0, ABS_X), (1, ABS_Y)] {
                    if self.presses.stick_bounds[slot].is_none() {
                        continue;
                    }
                    let mut info = [0i32; 6];
                    if unsafe { libc::ioctl(self.file.as_raw_fd(), eviocgabs(axis) as _, info.as_mut_ptr()) } >= 0 {
                        for (i, held) in stick_keys(axis, info[0], info[1], info[2]).into_iter().flatten() {
                            down[i] |= held;
                        }
                    }
                }
                for (slot, axis) in [(0, ABS_Z), (1, ABS_RZ)] {
                    if self.presses.trigger_bounds[slot].is_none() {
                        continue;
                    }
                    let mut info = [0i32; 6];
                    if unsafe { libc::ioctl(self.file.as_raw_fd(), eviocgabs(axis) as _, info.as_mut_ptr()) } >= 0 {
                        if let Some((i, held)) = trigger_key(axis, info[0], info[1], info[2]) {
                            down[i] |= held;
                        }
                    }
                }
                Some(down)
            }

            /// The presses since the last look, from events and from the state; None once it is gone.
            fn read(&mut self) -> Option<Vec<usize>> {
                let mut pressed = Vec::new();
                let size = std::mem::size_of::<libc::input_event>();
                let mut events: [libc::input_event; 64] = unsafe { std::mem::zeroed() };
                loop {
                    let bytes = unsafe { libc::read(self.file.as_raw_fd(), events.as_mut_ptr().cast(), size * events.len()) };
                    if bytes < 0 {
                        let err = std::io::Error::last_os_error().raw_os_error();
                        if err == Some(libc::EAGAIN) || err == Some(libc::EINTR) {
                            break;
                        }
                        return None;
                    }
                    let count = bytes as usize / size;
                    for event in &events[..count] {
                        self.presses.event(event.type_, event.code, event.value, &mut pressed);
                    }
                    if count < events.len() {
                        break;
                    }
                }
                let now = self.look()?;
                self.presses.state(now, &mut pressed);
                Some(pressed)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Wider than Gizlet Sans: ASCII 0.62 em (its Latin averages about 0.55), anything else, Han
    /// characters included, a full em.
    struct Wide;

    impl Wide {
        fn advance(c: char, px: f32) -> f32 {
            if c.is_ascii() { 0.62 * px } else { px }
        }
    }

    impl Measure for Wide {
        fn width(&self, text: &str, px: f32, _bold: bool) -> f32 {
            text.chars().map(|c| Wide::advance(c, px)).sum()
        }
    }

    impl Glyphs for Wide {
        /// Each character a filled box as wide as its advance, standing on the baseline.
        fn draw(&self, canvas: &mut Canvas, text: &str, x: f32, baseline: f32, px: f32, _bold: bool, color: [u8; 3]) {
            let mut left = x;
            for c in text.chars() {
                let right = left + Wide::advance(c, px);
                let box_ = [((left, baseline - 0.75 * px), (left, baseline)), ((right, baseline), (right, baseline - 0.75 * px))];
                fill(canvas, &box_, color);
                left = right;
            }
        }
    }

    fn request(requester: &str, target: &str, version: &str, size: u64) -> InstallRequest {
        InstallRequest {
            action: Action::Install,
            requester_id: "io.gizlet.emulation-center".into(),
            requester_name: requester.into(),
            target_key: "github.com/gizlet/retroarch".into(),
            target_name: target.into(),
            version: version.into(),
            size_bytes: size,
            detail: None,
        }
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("gizlet-confirm-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn the_bar_fits_the_overlay_with_long_names_in_both_languages() {
        let long = request(
            "Emulation Center 模拟器中心：一个名字特别特别长的应用，用来试试会不会超出确认条",
            "RetroArch 全能模拟器 with an extraordinarily long name that keeps on going and going",
            "1.20.4-dev.123456789+build.42",
            1 << 40,
        );
        let short = request("E", "R", "1", 0);
        for (crtc_w, crtc_h) in [(640, 480), (1024, 768), (480, 320), (720, 720), (1920, 1080)] {
            let geometry = Geometry::for_screen(crtc_w, crtc_h, 448, 128).unwrap();
            assert!(geometry.win_w <= 448 && geometry.win_h <= 128, "{geometry:?}");
            assert_eq!((geometry.win_w % 4, geometry.win_h % 4, geometry.win_x % 4, geometry.win_y % 4), (0, 0, 0, 0), "{geometry:?}");
            assert!(geometry.win_x as u32 + geometry.win_w <= crtc_w && geometry.win_y as u32 + geometry.win_h <= crtc_h);
            let window = Rect { x: 0.0, y: 0.0, w: geometry.win_w as f32, h: geometry.win_h as f32 };
            assert!(window.contains(&geometry.panel), "{geometry:?}");
            for lang in [Language::ZhCn, Language::En] {
                for req in [&long, &short] {
                    let bar = compose(req, lang, &geometry, &Wide, &SEQ);
                    for part in [&bar.icon, &bar.text, &bar.accept, &bar.decline] {
                        assert!(geometry.panel.contains(part), "{crtc_w}×{crtc_h} {lang:?}: {part:?} outside {:?}", geometry.panel);
                    }
                    assert!(bar.icon.right() <= bar.text.x && bar.text.right() <= bar.accept.x, "{bar:?}");
                    // The sequence is shown whole, below the buttons.
                    assert!(bar.prompt.text.contains(&SEQ.arrows()), "{lang:?} {crtc_w}×{crtc_h}: {:?}", bar.prompt.text);
                    assert!(bar.prompt.mid - 0.5 * bar.prompt.px >= bar.decline.bottom(), "{bar:?}");
                    assert!(bar.prompt.x >= geometry.panel.x && bar.prompt.x + bar.prompt.max_w <= geometry.panel.right(), "{bar:?}");
                    for line in bar.lines.iter().chain(&bar.labels).chain([&bar.prompt]) {
                        let w = Wide.width(&line.text, line.px, line.bold);
                        assert!(w <= line.max_w + 0.01, "{lang:?} {crtc_w}×{crtc_h}: {:?} is {w} wide, past {}", line.text, line.max_w);
                        assert!(!line.text.is_empty(), "{lang:?} {crtc_w}×{crtc_h}: a line left nothing");
                        // Capitals and Han characters stay inside the bar, above and below.
                        assert!(line.mid - 0.5 * line.px >= geometry.panel.y && line.mid + 0.5 * line.px <= geometry.panel.bottom(), "{line:?}");
                    }
                    for line in &bar.lines {
                        assert!(line.x >= bar.text.x && line.x + line.max_w <= bar.text.right() + 0.01, "{line:?}");
                    }
                }
            }
        }
        // The sentence stays whole; the name in it is what gets cut.
        let geometry = Geometry::for_screen(640, 480, 448, 128).unwrap();
        let bar = compose(&long, Language::ZhCn, &geometry, &Wide, &SEQ);
        assert!(bar.lines[0].text.ends_with("… 请求安装"), "{:?}", bar.lines[0].text);
        assert!(bar.lines[1].text.ends_with('…'));
        let bar = compose(&short, Language::En, &geometry, &Wide, &SEQ);
        assert_eq!(bar.lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["E wants to install", "R", "v1 · 0 B"]);
        let bar = compose(&short, Language::ZhCn, &geometry, &Wide, &SEQ);
        assert_eq!(bar.lines[0].text, "E 请求安装");
        assert_eq!(bar.labels.each_ref().map(|l| l.text.as_str()), ["安装", "取消"]);
        // Screens and overlays too small for it have none.
        assert!(Geometry::for_screen(0, 0, 448, 128).is_none());
        assert!(Geometry::for_screen(640, 480, 64, 32).is_none());
    }

    #[test]
    fn the_bar_draws_inside_its_window_with_premultiplied_pixels() {
        let geometry = Geometry::for_screen(640, 480, 448, 128).unwrap();
        let bar = compose(&request("Emulation Center", "RetroArch", "1.20.0", 52 << 20), Language::En, &geometry, &Wide, &SEQ);
        let mut canvas = Canvas::new(geometry.win_w, geometry.win_h);
        render(&mut canvas, &bar, &Wide, None);
        assert_eq!(canvas.px[0], 0, "the corner outside the rounded bar stays clear");
        for &px in &canvas.px {
            let (a, r, g, b) = (px >> 24, (px >> 16) & 0xff, (px >> 8) & 0xff, px & 0xff);
            assert!(r <= a && g <= a && b <= a, "not premultiplied: {px:#010x}");
        }
        let at = |canvas: &Canvas, x: f32, y: f32| canvas.px[y as usize * canvas.w as usize + x as usize];
        let panel = geometry.panel;
        assert!(at(&canvas, panel.x + 6.0, panel.y + panel.h / 2.0) >> 24 > 200, "the bar is opaque");
        // The A button is the accent blue, B is not; pressing B lights it.
        let (ax, ay) = (bar.accept.right() - 6.0, bar.accept.y + bar.accept.h / 2.0);
        assert!((at(&canvas, ax, ay) & 0xff) > 0xc0 && ((at(&canvas, ax, ay) >> 16) & 0xff) < 0x80);
        let (bx, by) = (bar.decline.right() - 6.0, bar.decline.y + bar.decline.h / 2.0);
        let before = at(&canvas, bx, by);
        render(&mut canvas, &bar, &Wide, Some(Pressed::Decline));
        assert!((at(&canvas, bx, by) & 0xff) > (before & 0xff), "a pressed B lights up");
    }

    #[test]
    fn the_icon_says_what_agreeing_does() {
        let geometry = Geometry::for_screen(640, 480, 448, 128).unwrap();
        let mut seen = Vec::new();
        for (action, glyph, hue) in [
            (Action::Install, Glyph::Install, 2usize),
            (Action::InstallLocal, Glyph::Install, 2),
            (Action::RestoreSaves, Glyph::Restore, 0),
            (Action::Uninstall, Glyph::Delete, 0),
            (Action::ClearSaves, Glyph::Delete, 0),
        ] {
            let req = InstallRequest { action, ..request("Host Check", "Crash Test", "0.1.0", 4 << 10) };
            let bar = compose(&req, Language::ZhCn, &geometry, &Wide, &SEQ);
            assert_eq!(bar.glyph, glyph, "{action:?}");
            let mut canvas = Canvas::new(geometry.win_w, geometry.win_h);
            render(&mut canvas, &bar, &Wide, None);
            // A corner of the tile, clear of every glyph's strokes, has the tile's color.
            let (x, y) = ((bar.icon.x + bar.icon.w * 0.14) as usize, (bar.icon.y + bar.icon.h * 0.5) as usize);
            let px = canvas.px[y * canvas.w as usize + x];
            let rgb = [(px >> 16) & 0xff, (px >> 8) & 0xff, px & 0xff];
            assert!(rgb[hue] == *rgb.iter().max().unwrap() && rgb[hue] > 0xd0, "{action:?}: {px:#010x}");
            // White strokes: more of the tile is white than none, less than half.
            let tile = (bar.icon.y as usize..bar.icon.bottom() as usize)
                .flat_map(|y| (bar.icon.x as usize..bar.icon.right() as usize).map(move |x| (x, y)))
                .map(|(x, y)| canvas.px[y * canvas.w as usize + x])
                .collect::<Vec<_>>();
            let white = tile.iter().filter(|&&p| (p >> 16) & 0xff > 0xf0 && (p >> 8) & 0xff > 0xf0 && p & 0xff > 0xf0).count();
            assert!(white * 20 > tile.len() && white * 2 < tile.len(), "{action:?}: {white} of {}", tile.len());
            seen.push((glyph, tile));
        }
        // Each glyph draws differently.
        for (i, (a, pa)) in seen.iter().enumerate() {
            for (b, pb) in &seen[i + 1..] {
                assert_eq!(a == b, pa == pb, "{a:?} and {b:?}");
            }
        }
    }

    #[test]
    fn outlines_fill_with_their_coverage() {
        let mut canvas = Canvas::new(16, 16);
        // A square from (2.5, 2.5) to (10.5, 10.5), clockwise in screen coordinates.
        let square = [((2.5, 2.5), (10.5, 2.5)), ((10.5, 2.5), (10.5, 10.5)), ((10.5, 10.5), (2.5, 10.5)), ((2.5, 10.5), (2.5, 2.5))];
        fill(&mut canvas, &square, [0xff, 0xff, 0xff]);
        let alpha = |x: usize, y: usize| canvas.px[y * 16 + x] >> 24;
        assert_eq!(alpha(5, 5), 255, "inside");
        assert_eq!(alpha(0, 0), 0, "outside");
        assert_eq!(alpha(12, 5), 0, "right of it");
        assert!((120..=135).contains(&alpha(2, 5)), "half a pixel on the left edge: {}", alpha(2, 5));
        assert!((55..=70).contains(&alpha(2, 2)), "a quarter at the corner: {}", alpha(2, 2));
        // The same square counter-clockwise fills the same.
        let mut back = Canvas::new(16, 16);
        let reversed: Vec<_> = square.iter().rev().map(|&(a, b)| (b, a)).collect();
        fill(&mut back, &reversed, [0xff, 0xff, 0xff]);
        assert_eq!(canvas.px, back.px);
    }

    #[test]
    fn requests_wait_for_the_launcher_in_order_and_go_once_answered() {
        let dir = temp("queue");
        assert!(pending(&dir).is_empty(), "no folder yet: nothing waits");
        let first = request("Emulation Center", "RetroArch", "1.20.0", 52 << 20);
        let second = InstallRequest { target_key: "github.com/gizlet/ppsspp".into(), target_name: "PPSSPP".into(), ..first.clone() };
        let a = defer(&dir, &first).unwrap();
        let b = defer(&dir, &second).unwrap();
        assert_eq!((a.file_name().unwrap(), b.file_name().unwrap()), ("1.json".as_ref(), "2.json".as_ref()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
            // Only the queue itself is private, not the folders made above it.
            let nested = temp("parents");
            defer(&nested.join("run/confirm"), &first).unwrap();
            assert_eq!(fs::metadata(nested.join("run/confirm")).unwrap().permissions().mode() & 0o777, 0o700);
            assert_ne!(fs::metadata(nested.join("run")).unwrap().permissions().mode() & 0o055, 0);
            let _ = fs::remove_dir_all(&nested);
            assert_eq!(fs::metadata(&a).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let waiting = pending(&dir);
        assert_eq!(waiting, [Pending { path: a.clone(), request: first.clone(), channel: None, items: Vec::new() }, Pending { path: b.clone(), request: second.clone(), channel: None, items: Vec::new() }]);
        let stored: serde_json::Value = serde_json::from_slice(&fs::read(&a).unwrap()).unwrap();
        assert_eq!(stored["schema"], 1);
        assert_eq!(stored["target_key"], "github.com/gizlet/retroarch");
        assert_eq!(stored["size_bytes"], 52u64 << 20);

        // Asking again for the same gizlet replaces the request instead of adding one.
        let newer = InstallRequest { version: "1.21.0".into(), ..first.clone() };
        assert_eq!(defer(&dir, &newer).unwrap(), a);
        assert_eq!(pending(&dir)[0].request.version, "1.21.0");
        assert_eq!(pending(&dir).len(), 2);

        // Answered ones go; numbers keep counting up past them, so the order holds.
        forget(&a).unwrap();
        forget(&a).unwrap();
        let c = defer(&dir, &first).unwrap();
        assert_eq!(c.file_name().unwrap(), "3.json");
        assert_eq!(pending(&dir).iter().map(|p| p.path.clone()).collect::<Vec<_>>(), [b.clone(), c.clone()]);

        // What cannot be read is dropped, one from a newer Launcher kept, other files ignored.
        fs::write(dir.join("7.json"), "{").unwrap();
        fs::write(dir.join("8.json"), r#"{"schema": 2, "anything": true}"#).unwrap();
        fs::write(dir.join(".42-9.part"), "partial").unwrap();
        assert_eq!(pending(&dir).len(), 2);
        assert!(!dir.join("7.json").exists() && dir.join("8.json").exists() && dir.join(".42-9.part").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn batch_requests_round_trip_dedup_by_item_set_and_respect_lockout() {
        let dir = temp("batch-queue");
        let items_ab = vec![
            InstallItem {
                repo: "gizlet.io/idy/port-a".into(),
                id: "io.gizlet.port.a".into(),
                name: "Port A".into(),
                version: "1.0.0".into(),
                channel: Some("stable".into()),
            },
            InstallItem {
                repo: "gizlet.io/idy/port-b".into(),
                id: "io.gizlet.port.b".into(),
                name: "Port B".into(),
                version: "2.0.0".into(),
                channel: Some("dev".into()),
            },
        ];
        let req_batch = InstallRequest {
            requester_id: "io.gizlet.installer-port".into(),
            requester_name: "Port Installer".into(),
            target_key: "gizlet.io/idy/port-a".into(),
            target_name: "2 apps".into(),
            version: String::new(),
            size_bytes: 12 << 20,
            detail: Some("Requires: io.gizlet.runtime-portmaster".into()),
            action: Action::Install,
        };
        let req_single = InstallRequest {
            target_name: "Port A".into(),
            version: "1.0.0".into(),
            ..req_batch.clone()
        };

        let p_batch = defer_batch(&dir, &req_batch, &items_ab).unwrap();
        // Asking again with the same item set in another order replaces in place.
        let reversed = vec![items_ab[1].clone(), items_ab[0].clone()];
        assert_eq!(defer_batch(&dir, &req_batch, &reversed).unwrap(), p_batch);
        // A different item set sharing the first target_key gets its own queue file.
        let p_single = defer_batch(&dir, &req_single, &items_ab[..1]).unwrap();
        assert_ne!(p_batch, p_single);
        let waiting = pending(&dir);
        assert_eq!(waiting.len(), 2);
        assert_eq!(waiting[0].items, reversed);
        assert_eq!(waiting[1].items, &items_ab[..1]);

        // Corrupt item metadata (invalid repo/id) is dropped on read.
        let mut bad = serde_json::to_value(Stored {
            schema: SCHEMA,
            channel: None,
            items: vec![InstallItem {
                repo: "not-a-repo".into(),
                id: "../bad".into(),
                name: "Bad".into(),
                version: "1.0.0".into(),
                channel: None,
            }],
            request: req_single.clone(),
        })
        .unwrap();
        bad["schema"] = serde_json::json!(1);
        fs::write(dir.join("9.json"), serde_json::to_vec(&bad).unwrap()).unwrap();
        assert_eq!(pending(&dir).len(), 2);
        assert!(!dir.join("9.json").exists());

        // Without /dev/gizlet-osd, ask_host_install defers unless locked out.
        let dir2 = temp("batch-host-install");
        let queue2 = dir2.join("confirm");
        assert_eq!(ask_host_install(&queue2, &req_batch, &items_ab), HostAnswer::Deferred);
        assert_eq!(pending(&queue2).len(), 1);
        lock_out(&queue2, &req_batch.requester_id).unwrap();
        assert_eq!(ask_host_install(&queue2, &req_single, &items_ab[..1]), HostAnswer::LockedOut);
        assert_eq!(pending(&queue2).len(), 1, "locked-out caller must not defer new requests");

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&dir2);
    }

    #[test]
    fn requests_wait_in_run_on_gizlet_os_and_beside_the_data_elsewhere() {
        assert_eq!(queue_dir(Path::new("/tmp/gizlet-test")), Path::new("/tmp/gizlet-test/run/confirm"));
        let data = queue_dir(Path::new(gizlet_base::paths::DATA_ROOT));
        if cfg!(feature = "gizlet-os") {
            assert_eq!(data, Path::new(QUEUE));
        } else {
            assert_eq!(data, Path::new(gizlet_base::paths::DATA_ROOT).join("run/confirm"));
        }
    }

    /// The sequence the layout tests show.
    const SEQ: Sequence = Sequence { keys: [Direction::Up, Direction::Left, Direction::Down], entered: 0 };

    #[test]
    fn keys_are_read_wherever_the_mapping_puts_them() {
        let index = |name: &str| KEYS.iter().position(|(_, n)| *n == name).unwrap();
        let config = |json: &str| gizlet_device_input::InputConfig::parse(json).unwrap();
        // The default mapping, east A and south B, and the same with Swap A/B; a mapping from a
        // file already decides A and B, so the setting leaves it alone.
        let default = gizlet_device_input::InputConfig::default();
        assert_eq!(key_of(&default, index("east")), Key::A);
        assert_eq!(key_of(&default, index("south")), Key::B);
        for (name, direction) in [("dpad_up", Direction::Up), ("dpad_down", Direction::Down), ("dpad_left", Direction::Left), ("dpad_right", Direction::Right)] {
            assert_eq!(key_of(&default, index(name)), Key::Dir(direction));
        }
        let mut swapped = default.clone();
        swapped.swap_ab(true);
        assert_eq!(key_of(&swapped, index("south")), Key::A);
        assert_eq!(key_of(&swapped, index("east")), Key::B);
        let shoulders = config(r#"{"version":1,"gamepad":{"a":["right_shoulder"],"b":["left_trigger"]}}"#);
        assert_eq!(key_of(&shoulders, index("right_shoulder")), Key::A);
        assert_eq!(key_of(&shoulders, index("left_trigger")), Key::B);
        assert_eq!(key_of(&default, index("start")), Key::Other);
        assert_eq!(key_of(&default, index("guide")), Key::Home);
    }

    #[test]
    fn a_d_pad_that_is_a_hat_axis_reads_as_the_d_pad() {
        let at = |name: &str| KEYS.iter().position(|(_, n)| *n == name).unwrap();
        assert_eq!(hat_keys(ABS_HAT0X, -1), Some([(at("dpad_left"), true), (at("dpad_right"), false)]));
        assert_eq!(hat_keys(ABS_HAT0X, 1), Some([(at("dpad_left"), false), (at("dpad_right"), true)]));
        assert_eq!(hat_keys(ABS_HAT0Y, -1), Some([(at("dpad_up"), true), (at("dpad_down"), false)]));
        assert_eq!(hat_keys(ABS_HAT0Y, 0), Some([(at("dpad_up"), false), (at("dpad_down"), false)]));
        assert_eq!(hat_keys(0x00, 1), None, "a stick is not a D-pad");
        let default = gizlet_device_input::InputConfig::default();
        assert_eq!(key_of(&default, at("dpad_left")), Key::Dir(Direction::Left));
    }

    /// The sequence entered on a controller whose D-pad is a hat axis, as Xbox pads have, in
    /// `presses`, from its events or, when the app grabbed it first, from its state alone.
    fn enter_with_hat(sequence: &mut Sequence, from_events: bool) -> Vec<Step> {
        use Direction::*;
        let at = |name: &str| KEYS.iter().position(|(_, n)| *n == name).unwrap();
        let default = gizlet_device_input::InputConfig::default();
        let mut presses = Presses::arm([false; KEYS.len()]);
        let mut steps = Vec::new();
        let keys = sequence.keys();
        let mut answer = |pressed: Vec<usize>, steps: &mut Vec<Step>| {
            for i in pressed {
                steps.push(step_for(sequence, key_of(&default, i), true));
            }
        };
        for direction in keys {
            let (axis, value) = match direction {
                Up => (ABS_HAT0Y, -1),
                Down => (ABS_HAT0Y, 1),
                Left => (ABS_HAT0X, -1),
                Right => (ABS_HAT0X, 1),
            };
            let mut pressed = Vec::new();
            if from_events {
                presses.event(EV_ABS, axis, value, &mut pressed);
                // The axis says its value again while held: no second press.
                presses.event(EV_ABS, axis, value, &mut pressed);
                presses.event(EV_ABS, axis, 0, &mut pressed);
            } else {
                let mut now = [false; KEYS.len()];
                for (i, down) in hat_keys(axis, value).unwrap() {
                    now[i] = down;
                }
                presses.state(now, &mut pressed);
                presses.state(now, &mut pressed);
                presses.state([false; KEYS.len()], &mut pressed);
            }
            answer(pressed, &mut steps);
        }
        let mut pressed = Vec::new();
        if from_events {
            presses.event(EV_KEY, KEYS[at("east")].0, 1, &mut pressed);
        } else {
            let mut now = [false; KEYS.len()];
            now[at("east")] = true;
            presses.state(now, &mut pressed);
        }
        answer(pressed, &mut steps);
        steps
    }

    #[test]
    fn a_hat_axis_d_pad_enters_the_sequence_from_events_and_from_state() {
        for from_events in [true, false] {
            let mut sequence = SEQ;
            assert_eq!(enter_with_hat(&mut sequence, from_events), [Step::Next, Step::Next, Step::Next, Step::Accepted], "from events: {from_events}");
        }
        // A button held as the bar appears answers nothing until it is let go and pressed again.
        let east = KEYS.iter().position(|(_, n)| *n == "east").unwrap();
        let mut held = [false; KEYS.len()];
        held[east] = true;
        let mut presses = Presses::arm(held);
        let mut pressed = Vec::new();
        presses.state(held, &mut pressed);
        presses.event(EV_KEY, KEYS[east].0, 2, &mut pressed);
        assert!(pressed.is_empty());
        presses.event(EV_KEY, KEYS[east].0, 0, &mut pressed);
        presses.event(EV_KEY, KEYS[east].0, 1, &mut pressed);
        assert_eq!(pressed, [east]);
    }

    #[test]
    fn without_a_direction_to_press_a_only_declines() {
        // No controller the bar reads has a D-pad or a hat: nobody could enter the sequence, so
        // A, or any other press, declines without keeping the app out.
        let mut sequence = SEQ;
        assert_eq!(step_for(&mut sequence, Key::A, false), Step::Declined);
        assert_eq!(step_for(&mut SEQ.clone(), Key::Other, false), Step::Declined);
        // With one, an A before the directions is a wrong answer.
        assert_eq!(step_for(&mut SEQ.clone(), Key::A, true), Step::Wrong);
        // And the right sequence still installs either way.
        let mut right = SEQ;
        for direction in SEQ.keys() {
            assert_eq!(step_for(&mut right, Key::Dir(direction), true), Step::Next);
        }
        assert_eq!(step_for(&mut right, Key::A, true), Step::Accepted);
    }

    #[test]
    fn only_the_shown_sequence_then_a_installs() {
        use Direction::*;
        let shown = [Up, Left, Down];
        let mut right = Sequence::of(shown);
        assert_eq!([Key::Dir(Up), Key::Dir(Left), Key::Dir(Down)].map(|k| right.press(k)), [Step::Next; 3]);
        assert_eq!(right.press(Key::A), Step::Accepted);
        // An app injecting A, as it can into a controller it may write, never gets past the first press.
        assert_eq!(Sequence::of(shown).press(Key::A), Step::Wrong);
        let mut wrong = Sequence::of(shown);
        assert_eq!(wrong.press(Key::Dir(Up)), Step::Next);
        assert_eq!(wrong.press(Key::Dir(Right)), Step::Wrong);
        let mut early = Sequence::of(shown);
        early.press(Key::Dir(Up));
        assert_eq!(early.press(Key::A), Step::Wrong, "A before the last direction");
        assert_eq!(Sequence::of(shown).press(Key::Other), Step::Wrong);
        // B and Home cancel, however far it got.
        let mut cancel = Sequence::of(shown);
        cancel.press(Key::Dir(Up));
        assert_eq!(cancel.press(Key::B), Step::Declined);
        assert_eq!(Sequence::of(shown).press(Key::Home), Step::Declined);
        assert_eq!(SEQ.arrows(), "↑ ← ↓");
    }

    #[test]
    fn every_request_draws_its_own_sequence() {
        let drawn: std::collections::HashSet<[Direction; SEQUENCE_LEN]> = (0..64).map(|_| Sequence::draw().unwrap().keys()).collect();
        // 64 directions-sequences, so 64 draws all the same would be a broken generator.
        assert!(drawn.len() > 8, "{} distinct sequences of 64", drawn.len());
        for direction in [Direction::Up, Direction::Down, Direction::Left, Direction::Right] {
            assert!(drawn.iter().any(|keys| keys.contains(&direction)), "{direction:?} is drawn");
        }
    }

    #[test]
    fn requests_sent_at_once_are_asked_in_turn_and_a_lockout_stops_the_rest() {
        let dir = temp("turns").join("run/confirm");
        let req = InstallRequest { requester_id: "io.gizlet.emulation-center".into(), ..request("Emulation Center", "RetroArch", "1.20.0", 1) };
        // A request is being answered: the next one waits for its turn.
        let turn = take_turn(&dir).unwrap();
        let waiting = {
            let (dir, req) = (dir.clone(), req.clone());
            std::thread::spawn(move || ask_install_in(&dir, &req, None))
        };
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(!waiting.is_finished(), "it waits while the first is answered");
        // The first is answered with a wrong sequence: the one waiting is not asked at all.
        lock_out(&dir, &req.requester_id).unwrap();
        drop(turn);
        assert_eq!(waiting.join().unwrap(), ConfirmResult::Declined);
        assert!(pending(&dir).is_empty(), "nothing was left for the Launcher either");
    }

    #[test]
    fn a_wrong_sequence_keeps_that_app_out_until_the_next_boot() {
        let dir = temp("lockout").join("run/confirm");
        assert!(!locked_out(&dir, "io.gizlet.emulation-center"));
        lock_out(&dir, "io.gizlet.emulation-center").unwrap();
        assert!(locked_out(&dir, "io.gizlet.emulation-center"));
        assert!(!locked_out(&dir, "io.gizlet.retroarch"), "other apps still ask");
        assert_eq!(lockout_dir(&dir), dir.with_file_name("confirm-locked"));
        assert!(lock_out(&dir, "../escape").is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(lockout_dir(&dir)).unwrap().permissions().mode() & 0o777, 0o700);
        }
        // Asking again is refused before anything is shown or left for the Launcher.
        let req = request("Emulation Center", "RetroArch", "1.20.0", 1);
        let req = InstallRequest { requester_id: "io.gizlet.emulation-center".into(), ..req };
        assert_eq!(ask_install_in(&dir, &req, None), ConfirmResult::Declined);
        assert!(pending(&dir).is_empty());
        assert!(lockout_message("io.gizlet.emulation-center").contains("until the handheld restarts"));
    }

    #[test]
    fn buttons_center_short_labels_and_margins_are_symmetric() {
        let req = request("商店", "超级马力欧", "1.0.0", 5 << 20);
        let geometry = Geometry::for_screen(640, 480, 448, 128).unwrap();
        let s = geometry.scale;
        let bar = compose(&req, Language::ZhCn, &geometry, &Wide, &SEQ);
        let panel = geometry.panel;
        // Left margin to icon equals right margin from buttons (16 * s).
        assert!(((bar.icon.x - panel.x) - (panel.right() - bar.accept.right())).abs() < 1e-3);
        // Short Chinese labels ("安装" / "取消") hit the 88 * s minimum button width,
        // and the [disc + gap + label] group stays horizontally centered inside each button.
        let disc = 20.0 * s;
        let disc_gap = 8.0 * s;
        for (line, button) in [(&bar.labels[0], &bar.accept), (&bar.labels[1], &bar.decline)] {
            let group_left = line.x - disc_gap - disc;
            let group_right = line.x + Wide.width(&line.text, line.px, line.bold);
            let pad_l = group_left - button.x;
            let pad_r = button.right() - group_right;
            assert!((pad_l - pad_r).abs() < 1e-3, "unbalanced button padding: left={pad_l}, right={pad_r}");
        }
        // Prompt bottom margin is well above the 8 * s old cramped value.
        let prompt_bottom_margin = panel.bottom() - (bar.prompt.mid + bar.prompt.px * 0.5);
        assert!(prompt_bottom_margin >= 9.5 * s, "prompt_bottom_margin={prompt_bottom_margin}");
    }

    #[test]
    fn sizes_read_as_the_launcher_writes_them() {
        assert_eq!(size_text(0), "0 B");
        assert_eq!(size_text(1536), "1.5 KB");
        assert_eq!(size_text(52 << 20), "52.0 MB");
        assert_eq!(size_text(300 << 20), "300 MB");
    }

    #[test]
    fn left_stick_emulated_dpad_completes_install_sequence_and_ignores_jitter() {
        let cfg = gizlet_device_input::InputConfig::default();
        let mut presses = Presses::arm([false; KEYS.len()]);
        let mut seq = Sequence::of([Direction::Up, Direction::Right, Direction::Down]);
        let mut out = Vec::new();

        // Small jitter around center does not register as a press.
        presses.event(EV_ABS, ABS_X, 4000, &mut out);
        presses.event(EV_ABS, ABS_Y, -4000, &mut out);
        assert!(out.is_empty());

        // Full left-stick deflections (matching gizlet-inputd dpad_as_left_stick output) + BTN_EAST (A).
        for &(kind, code, val) in &[
            (EV_ABS, ABS_Y, -32767),
            (EV_ABS, ABS_Y, 0),
            (EV_ABS, ABS_X, 32767),
            (EV_ABS, ABS_X, 0),
            (EV_ABS, ABS_Y, 32767),
            (EV_ABS, ABS_Y, 0),
            (EV_KEY, 0x131, 1), // BTN_EAST = default Gizlet A
            (EV_KEY, 0x131, 0),
        ] {
            presses.event(kind, code, val, &mut out);
        }
        let steps: Vec<Step> = out.into_iter().map(|i| step_for(&mut seq, key_of(&cfg, i), true)).collect();
        assert_eq!(steps, [Step::Next, Step::Next, Step::Next, Step::Accepted]);

        // Analog trigger axis (ABS_Z 0..255) works when a custom mapping binds A to left_trigger.
        let lt_cfg = gizlet_device_input::InputConfig::parse(
            r#"{"version":1,"gamepad":{"a":["left_trigger"]}}"#,
        )
        .unwrap();
        let mut lt_seq = Sequence::of([Direction::Up, Direction::Up, Direction::Up]);
        let mut lt_presses = Presses::arm([false; KEYS.len()]);
        let mut lt_out = Vec::new();
        for &(kind, code, val) in &[
            (EV_ABS, ABS_HAT0Y, -1),
            (EV_ABS, ABS_HAT0Y, 0),
            (EV_ABS, ABS_HAT0Y, -1),
            (EV_ABS, ABS_HAT0Y, 0),
            (EV_ABS, ABS_HAT0Y, -1),
            (EV_ABS, ABS_HAT0Y, 0),
            (EV_ABS, ABS_Z, 50),  // below 50%: ignored
            (EV_ABS, ABS_Z, 255), // full pull -> A
            (EV_ABS, ABS_Z, 0),
        ] {
            lt_presses.event(kind, code, val, &mut lt_out);
        }
        let lt_steps: Vec<Step> = lt_out.into_iter().map(|i| step_for(&mut lt_seq, key_of(&lt_cfg, i), true)).collect();
        assert_eq!(lt_steps, [Step::Next, Step::Next, Step::Next, Step::Accepted]);
    }

    /// With the Runtime's fonts (`GIZLET_FONT_DIR`), real text fits as the stand-in does; with
    /// `GIZLET_CONFIRM_PREVIEW` set to a folder, the bars are written there as PPM images.
    #[test]
    fn gizlet_sans_fits_and_draws_when_the_runtime_fonts_are_here() {
        let Some(fonts) = std::env::var_os("GIZLET_FONT_DIR").and_then(|dir| Fonts::load(Path::new(&dir))) else { return };
        let req = request("Emulation Center 模拟器中心", "RetroArch 全能模拟器 · Nightly", "1.20.0-dev.12", 52 << 20);
        for (lang, (w, h)) in [(Language::ZhCn, (640, 480)), (Language::En, (640, 480)), (Language::ZhCn, (1024, 768))] {
            let geometry = Geometry::for_screen(w, h, 448, 128).unwrap();
            let bar = compose(&req, lang, &geometry, &fonts, &SEQ);
            // Gizlet Sans draws the arrows (Noto Sans CJK has them).
            for arrow in ["↑", "↓", "←", "→"] {
                assert!(fonts.width(arrow, 13.0, true) > 1.0, "{arrow} has a glyph");
            }
            assert!(bar.prompt.text.contains(&SEQ.arrows()), "{:?}", bar.prompt.text);
            for line in bar.lines.iter().chain(&bar.labels).chain([&bar.prompt]) {
                assert!(fonts.width(&line.text, line.px, line.bold) <= line.max_w + 0.01, "{line:?}");
            }
            let mut canvas = Canvas::new(geometry.win_w, geometry.win_h);
            render(&mut canvas, &bar, &fonts, None);
            let inside = |x: u32, y: u32| (bar.text.x as u32..bar.text.right() as u32).contains(&x) && (bar.text.y as u32..bar.text.bottom() as u32).contains(&y);
            let lit = (0..canvas.h).flat_map(|y| (0..canvas.w).map(move |x| (x, y))).filter(|&(x, y)| inside(x, y) && (canvas.px[(y * canvas.w + x) as usize] & 0xff) > 0x90).count();
            assert!(lit > 200, "the text was drawn: {lit} light pixels");
            if let Some(out) = std::env::var_os("GIZLET_CONFIRM_PREVIEW") {
                let mut ppm = format!("P6 {} {} 255\n", canvas.w, canvas.h).into_bytes();
                for &px in &canvas.px {
                    // Over a mid grey, as above a game.
                    let a = (px >> 24) as f32 / 255.0;
                    for shift in [16, 8, 0] {
                        ppm.push((((px >> shift) & 0xff) as f32 + 0x60 as f32 * (1.0 - a)).round().min(255.0) as u8);
                    }
                }
                fs::write(Path::new(&out).join(format!("confirm-{lang:?}-{w}x{h}.ppm")), ppm).unwrap();
            }
        }
    }
}
