//! The session: what has the screen, in turn.
//!
//! `launcher/start.sh` hands its loop to `gizlet session` (root's, [`run`]), which starts one
//! program at a time, each with the whole device: the built-in Launcher (`gizlet-launcher`), the
//! profile's own launcher (`gizlet run --launcher-mode ID`), and the apps either one starts. Nothing
//! nests: a launcher that opens a game ends first, so the game gets all the memory, the display and
//! the sound card, and the session starts the launcher again once the game ends or goes to the
//! background. The system UI service's 「回主页，继续播放」 keeps working, as the game is the
//! outermost program in front.
//!
//! What runs next is written to [`STATE`] (`/run/gizlet-handoff.json`, root's, 0600) by whatever
//! ends: the built-in Launcher handing the screen to the profile's launcher, or the root side of a
//! launcher's `gizlet run` ([`crate::host_broker`]) asking for a game or a page of the built-in
//! Launcher. Without it, the built-in Launcher's old request still works: it writes an app's ID to
//! `/run/gizlet-launch` and quits.
//!
//! ```json
//! { "next": { "kind": "app", "id": "io.gizlet.overeaten", "args": [] },
//!   "return_to": { "kind": "launcher", "id": "io.gizlet.arcade-hall" },
//!   "return_context": { "reason": "app_exit", "app_id": "io.gizlet.overeaten", "duration_secs": 1420,
//!                       "exit_code": 0, "backgrounded": false } }
//! ```
//!
//! The built-in Launcher always starts first, so a system update is confirmed and the first boot's
//! welcome shown before anything else; at an ordinary boot it hands the screen to the profile's
//! launcher before it opens the display ([`auto_launcher`]). Quitting the profile's launcher from the
//! FN menu, asking for the built-in home (`system.open("home")`), a launcher that ends on its own, or
//! SELECT held as it is about to start ([`crate::hold_select`]) leaves the built-in Launcher on its
//! home ([`STAY_HOME`]) until the person goes back. A launcher that fails is started again after
//! [`RESTART_PAUSE`], for as long as it fails: holding SELECT is the way out.
//!
//! The built-in Launcher saves the page it is on as it hands the screen over
//! ([`Paths::return_page`]), and opens it again as it starts: back from a game it started, or from a
//! launcher tried out from that launcher's page. Once the profile's launcher has the screen, or the
//! built-in home is asked for, the session forgets that page, so the built-in Launcher starts on its
//! home whatever it last handed over from.

use gizlet_packages::apps::DesktopSession;
use gizlet_packages::permissions::Mode;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const DESKTOP_PRESSURE: &str = "/run/gizlet/desktop-pressure";

/// Only host-defined reasons cross the handoff. No app-supplied text is
/// interpreted or drawn by the privileged Launcher.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DesktopNotice {
    Unavailable,
    Busy,
    Limits,
    LowMemory,
    Pressure,
    Critical,
    Forced,
    Cleanup,
    Failed,
    Closed,
}

/// What runs next, what comes back after it, and how the last app ended.
pub const STATE: &str = "/run/gizlet-handoff.json";
/// The built-in Launcher stays on its home rather than handing the screen to the profile's launcher.
pub const STAY_HOME: &str = "/run/gizlet-stay-home";
/// `ID PID` of the profile's launcher while it has the screen: `gizlet start` may ask it for an app.
pub const ACTIVE: &str = "/run/gizlet-launcher-active";
/// How long the session waits before it starts a launcher that failed again, so one that fails at
/// once does not spin.
pub const RESTART_PAUSE: Duration = Duration::from_secs(1);
/// How long a launcher asked to hand the screen over by someone else has to save and end.
pub const HANDOFF_GRACE: Duration = Duration::from_millis(1500);

/// How the profile's launcher runs: as the launcher, or tried out from the built-in Launcher.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LauncherMode {
    #[default]
    Launcher,
    Preview,
}

impl LauncherMode {
    pub fn mode(self) -> Mode {
        match self {
            LauncherMode::Launcher => Mode::Launcher,
            LauncherMode::Preview => Mode::Preview,
        }
    }

    /// `gizlet run`'s option for it.
    pub fn flag(self) -> &'static str {
        match self {
            LauncherMode::Launcher => "--launcher-mode",
            LauncherMode::Preview => "--preview",
        }
    }
}

/// A program the session can start.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Target {
    /// An installed app, or a service's settings program, as `gizlet run ID ARGS` starts it.
    App {
        id: String,
        #[serde(default)]
        args: Vec<String>,
    },
    /// The profile's launcher (or one tried out).
    Launcher {
        id: String,
        #[serde(default)]
        mode: LauncherMode,
    },
    /// A page of the built-in Launcher: a [`SystemTarget`].
    System { target: String },
}

/// How the program the profile's launcher started last ended, for the launcher to pick up from.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReturnContext {
    /// `app_exit`, `app_background` or `system_page`.
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    #[serde(default)]
    pub duration_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub backgrounded: bool,
}

/// What [`STATE`] holds.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Target>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub return_to: Option<Target>,
    /// Outer return targets preserved across nested temporary handoffs (for example
    /// custom launcher -> installer app -> built-in confirmation dialog -> installer app -> custom launcher).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub return_stack: Vec<Target>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub return_context: Option<ReturnContext>,
}

/// Where the session keeps its files: `/run` on Gizlet OS, a folder of their own in tests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paths {
    pub state: PathBuf,
    pub stay_home: PathBuf,
    pub active: PathBuf,
    /// `/run/gizlet-launch`: the built-in Launcher's request for an app.
    pub request: PathBuf,
    /// The system UI service's `ID PID` of the app in the background.
    pub background: PathBuf,
    /// `/run/gizlet-launcher-return.json`: the page the built-in Launcher was on as it last handed
    /// the screen over, which it opens again as it starts.
    pub return_page: PathBuf,
}

impl Paths {
    pub fn system() -> Paths {
        Paths {
            state: PathBuf::from(STATE),
            stay_home: PathBuf::from(STAY_HOME),
            active: PathBuf::from(ACTIVE),
            request: PathBuf::from(gizlet_packages::apps::LAUNCH_REQUEST),
            // The system UI service's `BACKGROUND_FILE`.
            background: PathBuf::from("/run/gizlet/system-ui/background"),
            return_page: PathBuf::from(gizlet_packages::apps::LAUNCH_RETURN),
        }
    }

    /// The same files in `dir`, for tests.
    pub fn under(dir: &Path) -> Paths {
        Paths {
            state: dir.join("gizlet-handoff.json"),
            stay_home: dir.join("gizlet-stay-home"),
            active: dir.join("gizlet-launcher-active"),
            request: dir.join("gizlet-launch"),
            background: dir.join("background"),
            return_page: dir.join("gizlet-launcher-return.json"),
        }
    }

    /// Forgets the page the built-in Launcher saved as it last handed the screen over: it starts on
    /// its home next, not back on that page.
    fn forget_return_page(&self) {
        if let Err(error) = remove(&self.return_page) {
            eprintln!("gizlet session: {}: {error}", self.return_page.display());
        }
    }

    fn desktop_notice(&self) -> PathBuf {
        self.state.with_file_name("gizlet-desktop-notice.json")
    }

    pub(crate) fn record_desktop_notice(&self, notice: DesktopNotice) {
        let result = serde_json::to_vec(&notice).map_err(std::io::Error::other)
            .and_then(|bytes| gizlet_packages::permissions::write_private(&self.desktop_notice(), &bytes));
        if let Err(error) = result {
            eprintln!("gizlet: cannot record desktop recovery reason: {error}");
        }
    }

    fn pending_desktop_notice(&self) -> Option<DesktopNotice> {
        serde_json::from_slice(&fs::read(self.desktop_notice()).ok()?).ok()
    }

    pub fn take_desktop_notice(&self) -> Option<DesktopNotice> {
        let notice = self.pending_desktop_notice();
        let _ = remove(&self.desktop_notice());
        notice
    }

    pub fn read_state(&self) -> State {
        fs::read(&self.state).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
    }

    pub fn write_state(&self, state: &State) -> std::io::Result<()> {
        if *state == State::default() {
            return remove(&self.state);
        }
        let bytes = serde_json::to_vec(state).map_err(std::io::Error::other)?;
        gizlet_packages::permissions::write_private(&self.state, &bytes)
    }

    /// The state, removed: what the program that ended asked for.
    pub fn take_state(&self) -> State {
        let state = self.read_state();
        let _ = remove(&self.state);
        state
    }

    /// Asks for `next`, keeping what comes back after it unless `return_to` names something.
    pub fn request(&self, next: Target, return_to: Option<Target>) -> std::io::Result<()> {
        let _lock = lock_state(&self.state)?;
        let mut state = self.read_state();
        state.next = Some(next);
        if return_to.is_some() {
            state.return_to = return_to;
        }
        state.return_context = None;
        self.write_state(&state)
    }

    /// Asks for `next` and pushes any existing `return_to` onto `return_stack` before replacing
    /// it with `return_to`, so temporary detours return to the caller and then unwind outward.
    /// Repeated calls for the same caller before it exits are idempotent and never duplicate the
    /// caller onto `return_stack`.
    pub fn push_handoff(&self, next: Target, return_to: Target) -> std::io::Result<()> {
        let _lock = lock_state(&self.state)?;
        let mut state = self.read_state();
        if state.return_to.as_ref() != Some(&return_to) {
            if let Some(prev) = state.return_to.replace(return_to) {
                state.return_stack.push(prev);
            }
        }
        state.next = Some(next);
        state.return_context = None;
        self.write_state(&state)
    }

    pub fn staying_home(&self) -> bool {
        self.stay_home.exists()
    }

    pub fn stay_home(&self, on: bool) {
        let result = if on { gizlet_packages::permissions::write_private(&self.stay_home, b"1\n") } else { remove(&self.stay_home) };
        if let Err(error) = result {
            eprintln!("gizlet session: {}: {error}", self.stay_home.display());
        }
    }

    /// The app the system UI service keeps in the background, if any.
    pub fn backgrounded(&self) -> Option<String> {
        let text = fs::read_to_string(&self.background).ok()?;
        text.split_whitespace().next().map(str::to_string)
    }
}

fn remove(path: &Path) -> std::io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Serializes read-modify-write updates to `state` across concurrent host-broker client threads.
fn lock_state(state: &Path) -> std::io::Result<fs::File> {
    let path = state.with_file_name("gizlet-handoff.lock");
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let mut options = fs::File::options();
    options.create(true).truncate(false).write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options.open(&path)?;
    file.lock()?;
    Ok(file)
}

/// The categories of the built-in Settings, by the keys `settings/<cat>` takes.
pub const SETTINGS_CATEGORIES: [&str; 22] = [
    "account", "profiles", "wifi", "bluetooth", "network", "ssh", "nets", "display", "sound", "battery", "performance",
    "controls", "usb", "printers", "storage", "downloads", "runtimes", "store", "services", "language", "time", "system",
];

/// A page of the built-in Launcher that `system.open` hands the screen to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SystemTarget {
    /// The built-in home, where the person stays.
    Home,
    Services,
    ServiceDetail(String),
    AppDetail(String),
    NowPlaying,
    Profiles,
    /// The power menu: sleep, restart and power off.
    Power,
    Store,
    StoreSearch,
    StoreUpdates,
    /// A gizlet's Store page: `github.com/o/r`, `gizlet.io/o/s`, or a short ID.
    StoreDetail(String),
    /// Settings, or one of [`SETTINGS_CATEGORIES`].
    Settings(Option<&'static str>),
    /// Pending app-requested Store install confirmations (`/run/gizlet/confirm`).
    Confirm,
}

impl SystemTarget {
    pub fn parse(target: &str) -> Option<SystemTarget> {
        let (head, rest) = match target.split_once('/') {
            Some((head, rest)) => (head, Some(rest)),
            None => (target, None),
        };
        Some(match (head, rest) {
            ("home", None) => SystemTarget::Home,
            ("services", None) => SystemTarget::Services,
            ("service_detail", Some(id)) if gizlet_base::names::is_valid_id(id) => SystemTarget::ServiceDetail(id.into()),
            ("app_detail", Some(id)) if gizlet_base::names::is_valid_id(id) => SystemTarget::AppDetail(id.into()),
            ("now_playing", None) => SystemTarget::NowPlaying,
            ("profiles", None) => SystemTarget::Profiles,
            ("power", None) => SystemTarget::Power,
            ("store", None) => SystemTarget::Store,
            ("store", Some("search")) => SystemTarget::StoreSearch,
            ("store", Some("updates")) => SystemTarget::StoreUpdates,
            ("store", Some(detail)) => {
                let key = detail.strip_prefix("detail/")?;
                if !store_key_ok(key) {
                    return None;
                }
                SystemTarget::StoreDetail(key.into())
            }
            ("settings", None) => SystemTarget::Settings(None),
            ("settings", Some(cat)) => SystemTarget::Settings(Some(SETTINGS_CATEGORIES.into_iter().find(|c| *c == cat)?)),
            ("confirm", None) => SystemTarget::Confirm,
            _ => return None,
        })
    }

    /// Its form in `system.open` and `--open`.
    pub fn as_string(&self) -> String {
        match self {
            SystemTarget::Home => "home".into(),
            SystemTarget::Services => "services".into(),
            SystemTarget::ServiceDetail(id) => format!("service_detail/{id}"),
            SystemTarget::AppDetail(id) => format!("app_detail/{id}"),
            SystemTarget::NowPlaying => "now_playing".into(),
            SystemTarget::Profiles => "profiles".into(),
            SystemTarget::Power => "power".into(),
            SystemTarget::Store => "store".into(),
            SystemTarget::StoreSearch => "store/search".into(),
            SystemTarget::StoreUpdates => "store/updates".into(),
            SystemTarget::StoreDetail(key) => format!("store/detail/{key}"),
            SystemTarget::Settings(None) => "settings".into(),
            SystemTarget::Settings(Some(cat)) => format!("settings/{cat}"),
            SystemTarget::Confirm => "confirm".into(),
        }
    }

    /// What kids mode lets a launcher open: home, profiles (behind the parent PIN) and power.
    pub fn kids_allowed(&self) -> bool {
        matches!(self, SystemTarget::Home | SystemTarget::Profiles | SystemTarget::Power)
    }

    /// Whether an app may open this page directly via `system.open`.
    /// `Confirm` is reserved for root-side host-proxy confirmation handoffs.
    pub fn app_openable(&self) -> bool {
        !matches!(self, SystemTarget::Confirm)
    }
}

/// A Store key as `store/detail/<key>` takes it: `github.com/<owner>/<repo>`,
/// `gizlet.io/<owner>/<slug>`, or a short ID, in letters, digits, `.`, `-` and `_`.
fn store_key_ok(key: &str) -> bool {
    let parts: Vec<&str> = key.split('/').collect();
    let word = |w: &str| !w.is_empty() && w.len() <= 100 && w != "." && w != ".." && w.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
    match parts.as_slice() {
        [short] => word(short),
        [host, owner, name] => matches!(*host, "github.com" | "gizlet.io") && word(owner) && word(name),
        _ => false,
    }
}

/// Whether `id` can start as the profile's launcher now: an installed app the current profile may
/// open (in kids mode, one a parent allowed).
pub fn launchable(prefix: &Path, id: &str) -> Result<(), String> {
    if !gizlet_base::names::is_valid_id(id) {
        return Err(format!("{id:?} is not an app ID"));
    }
    let app = gizlet_packages::apps::Library::new(prefix.to_path_buf())
        .lookup(id)
        .map_err(|_| format!("{id} is not installed"))?;
    if app.manifest.kind() != gizlet_packages::apps::Kind::App || app.manifest.id != id || app.pending_gzl.is_some() {
        return Err(format!("{id} is not an app"));
    }
    if app.manifest.desktop_session == Some(DesktopSession::Container) {
        return Err(format!("{id} is a container desktop session, which cannot be a launcher"));
    }
    gizlet_base::parental::check_launch(prefix, id)
}

/// The profile's launcher, which the built-in Launcher hands the screen to as it starts: none while
/// the person stays home (`stay_home`, or [`STAY_HOME`]), opens a page of it (`opening`), the first
/// boot's welcome is pending, or the app cannot start.
pub fn auto_launcher(prefix: &Path, paths: &Paths, stay_home: bool, opening: bool) -> Option<String> {
    if stay_home || opening || paths.staying_home() || gizlet_base::settings::welcome_pending_path(prefix).exists() {
        return None;
    }
    let profile = gizlet_base::profiles::Profiles::new(prefix.to_path_buf()).current_dir().ok()?;
    let id = gizlet_base::settings::Settings::load(&gizlet_base::settings::settings_path(&profile)).launcher?;
    match launchable(prefix, &id) {
        Ok(()) => Some(id),
        Err(error) => {
            eprintln!("Gizlet launcher: the profile's launcher {id} cannot start ({error}); staying on the built-in one");
            None
        }
    }
}

/// How the built-in Launcher is started.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BuiltinArgs {
    /// `--open TARGET`: a page of it, which hands the screen back to `return_to` when left.
    pub open: Option<String>,
    /// `--stay-home`: no handing the screen to the profile's launcher this time.
    pub stay_home: bool,
}

impl BuiltinArgs {
    pub fn to_args(&self) -> Vec<String> {
        let mut args = Vec::new();
        if let Some(open) = &self.open {
            args.extend(["--open".to_string(), open.clone()]);
        }
        if self.stay_home {
            args.push("--stay-home".into());
        }
        args
    }

    /// The options `args` gives the built-in Launcher; unknown ones are left for its caller.
    pub fn parse(args: &[String]) -> Result<BuiltinArgs, String> {
        let mut parsed = BuiltinArgs::default();
        let mut words = args.iter();
        while let Some(word) = words.next() {
            match word.as_str() {
                "--open" => {
                    let target = words.next().ok_or("--open needs a page")?;
                    SystemTarget::parse(target).ok_or_else(|| format!("--open: unknown page {target:?}"))?;
                    parsed.open = Some(target.clone());
                }
                "--stay-home" => parsed.stay_home = true,
                other => return Err(format!("unknown option {other}")),
            }
        }
        Ok(parsed)
    }
}

/// What the session starts next.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Turn {
    Builtin(BuiltinArgs, Option<Target>, Vec<Target>),
    Launcher(String, LauncherMode),
    App { id: String, args: Vec<String>, return_to: Option<Target>, return_stack: Vec<Target> },
}

/// What the session runs its programs with: the real ones on the device, stand-ins in tests.
pub trait Runner {
    /// Runs the built-in Launcher with `args`; its exit status.
    fn builtin(&mut self, args: &[String]) -> i32;
    /// Runs `gizlet ARGS`; its exit status.
    fn cli(&mut self, args: &[String]) -> i32;
    /// Whether the app `id` can start as a launcher now.
    fn launchable(&mut self, id: &str) -> Result<(), String>;
    /// Desktop session mode declared by `id`, if any.
    fn desktop_session(&mut self, _id: &str) -> Option<DesktopSession> {
        None
    }
    fn now(&mut self) -> Instant {
        Instant::now()
    }
    /// Waits `time` before going on.
    fn pause(&mut self, time: Duration) {
        std::thread::sleep(time);
    }
}

/// Runs the session until the built-in Launcher ends without asking for anything; its status.
pub fn run(paths: &Paths, runner: &mut dyn Runner) -> i32 {
    // A request left by an earlier session is not this one's.
    let _ = remove(&paths.state);
    let _ = remove(&paths.active);
    let mut turn = Turn::Builtin(BuiltinArgs::default(), None, Vec::new());
    loop {
        turn = match turn {
            Turn::Builtin(args, return_to, mut return_stack) => {
                let _ = remove(&paths.request);
                let state = if args.open.is_some() {
                    State { return_to: return_to.clone(), return_stack: return_stack.clone(), ..State::default() }
                } else {
                    State::default()
                };
                let _ = paths.write_state(&state);
                let status = runner.builtin(&args.to_args());
                let state = paths.take_state();
                match state.next {
                    Some(next) if args.open.is_some() && return_to.as_ref() == Some(&next) => {
                        let outer = return_stack.pop();
                        after_request(paths, next, outer, return_stack)
                    }
                    Some(next) => {
                        let (next_return, next_stack) = match state.return_to {
                            Some(r) => (Some(r), state.return_stack),
                            None => (return_to, if state.return_stack.is_empty() { return_stack } else { state.return_stack }),
                        };
                        after_request(paths, next, next_return, next_stack)
                    }
                    None => match take_request(paths) {
                        // An app the built-in Launcher started; a page opened for a launcher goes back to it after.
                        Some(id) => Turn::App {
                            id,
                            args: Vec::new(),
                            return_to: return_to.filter(|_| args.open.is_some()),
                            return_stack: if args.open.is_some() { return_stack } else { Vec::new() },
                        },
                        None => {
                            println!("Gizlet launcher: the Launcher ended with status {status}");
                            return status;
                        }
                    },
                }
            }
            Turn::Launcher(id, mode) => launcher_turn(paths, runner, id, mode, None),
            Turn::App { id, args, return_to, mut return_stack } => {
                let _ = paths.write_state(&State { return_to: return_to.clone(), return_stack: return_stack.clone(), ..State::default() });
                println!("Gizlet launcher: starting {id}");
                let started = runner.now();
                let mut cli = vec!["run".to_string(), id.clone()];
                cli.extend(args);
                let desktop = runner.desktop_session(&id).is_some();
                if desktop {
                    let _ = paths.take_desktop_notice();
                }
                let status = runner.cli(&cli);
                if desktop && status != 0 && !paths.desktop_notice().exists() {
                    // Failures before the supervisor starts (e.g. opening a
                    // stale application lock) also need a visible way back.
                    paths.record_desktop_notice(DesktopNotice::Failed);
                }
                let secs = runner.now().saturating_duration_since(started).as_secs();
                println!("Gizlet launcher: {id} finished with status {status}");
                let state = paths.take_state();
                if let Some(next) = state.next {
                    let (next_return, next_stack) = match state.return_to {
                        Some(r) => (Some(r), state.return_stack),
                        None => (return_to, if state.return_stack.is_empty() { return_stack } else { state.return_stack }),
                    };
                    after_request(paths, next, next_return, next_stack)
                } else {
                    match return_to {
                        // A custom launcher cannot show the host's recovery message.
                        // On failure stay on the built-in home for this turn.
                        Some(Target::Launcher { .. })
                            if desktop && paths.pending_desktop_notice().is_some_and(|n| n != DesktopNotice::Closed) =>
                        {
                            Turn::Builtin(BuiltinArgs { stay_home: true, ..BuiltinArgs::default() }, None, Vec::new())
                        }
                        Some(Target::Launcher { id: launcher, mode }) => {
                            if desktop {
                                let _ = paths.take_desktop_notice();
                            }
                            let backgrounded = paths.backgrounded().as_deref() == Some(id.as_str());
                            let context = ReturnContext {
                                reason: if backgrounded { "app_background" } else { "app_exit" }.into(),
                                app_id: Some(id),
                                duration_secs: secs,
                                exit_code: (!backgrounded).then_some(status),
                                backgrounded,
                            };
                            launcher_turn(paths, runner, launcher, mode, Some(context))
                        }
                        Some(Target::App { id, args }) => Turn::App { id, args, return_to: return_stack.pop(), return_stack },
                        _ => Turn::Builtin(BuiltinArgs::default(), None, Vec::new()),
                    }
                }
            }
        };
    }
}

/// Runs the profile's launcher `id` (or one tried out) and works out what comes after it.
fn launcher_turn(paths: &Paths, runner: &mut dyn Runner, id: String, mode: LauncherMode, context: Option<ReturnContext>) -> Turn {
    let desktop = runner.desktop_session(&id);
    if desktop == Some(DesktopSession::Container) {
        // Container desktops never run in launcher mode or enter its restart loop.
        paths.record_desktop_notice(DesktopNotice::Unavailable);
        return Turn::Builtin(BuiltinArgs { stay_home: true, ..BuiltinArgs::default() }, None, Vec::new());
    }
    // The profile's launcher is home now. A page the built-in Launcher saved before, as it opened
    // one for this launcher or started a game from it, is not where the person comes back to when
    // the built-in starts again (this launcher quit or failing, or the built-in home asked for).
    // One tried out goes back to the page it was tried from, which stays.
    if mode == LauncherMode::Launcher {
        paths.forget_return_page();
    }
    if let Err(error) = runner.launchable(&id) {
        println!("Gizlet launcher: {id} cannot start as the launcher ({error}); staying on the built-in one");
        paths.stay_home(true);
        return Turn::Builtin(BuiltinArgs { stay_home: true, ..BuiltinArgs::default() }, None, Vec::new());
    }
    let _ = remove(&paths.request);
    let _ = paths.write_state(&State { return_context: context, ..State::default() });
    if desktop.is_some() {
        let _ = paths.take_desktop_notice();
    }
    println!("Gizlet launcher: starting the launcher {id}{}", if mode == LauncherMode::Preview { " (trying it out)" } else { "" });
    let status = runner.cli(&["run".into(), mode.flag().into(), id.clone()]);
    if desktop.is_some() && status != 0 && !paths.desktop_notice().exists() {
        paths.record_desktop_notice(DesktopNotice::Failed);
    }
    println!("Gizlet launcher: the launcher {id} finished with status {status}");
    let state = paths.take_state();
    if let Some(next) = state.next {
        if desktop.is_some() {
            let _ = paths.take_desktop_notice();
        }
        let return_to = state.return_to.or(Some(Target::Launcher { id, mode }));
        return after_request(paths, next, return_to, state.return_stack);
    }
    let preview = mode == LauncherMode::Preview;
    if desktop.is_some() && paths.pending_desktop_notice().is_some_and(|n| n != DesktopNotice::Closed) {
        // A guarded desktop launcher that hit LowMemory, Limits, Pressure,
        // Critical, or Failed falls back to the built-in home so the user sees
        // the host recovery toast instead of an infinite restart loop.
        if !preview {
            paths.stay_home(true);
        }
        return Turn::Builtin(BuiltinArgs { stay_home: true, ..BuiltinArgs::default() }, None, Vec::new());
    }
    // Quit from the FN menu or kept from starting by SELECT held (`gizlet run` marks both), or it
    // ended on its own: the built-in home.
    if paths.staying_home() || status == 0 {
        if !preview {
            paths.stay_home(true);
        }
        return Turn::Builtin(BuiltinArgs { stay_home: true, ..BuiltinArgs::default() }, None, Vec::new());
    }
    if preview {
        return Turn::Builtin(BuiltinArgs { stay_home: true, ..BuiltinArgs::default() }, None, Vec::new());
    }
    // It failed: started again in a moment, for as long as it fails, unless the person holds
    // SELECT as it starts.
    runner.pause(RESTART_PAUSE);
    Turn::Launcher(id, mode)
}

/// What to start for a request for `next`, with `return_to` coming back after it.
fn after_request(paths: &Paths, next: Target, return_to: Option<Target>, return_stack: Vec<Target>) -> Turn {
    match next {
        Target::App { id, args } => Turn::App { id, args, return_to, return_stack },
        Target::Launcher { id, mode } => {
            if mode == LauncherMode::Launcher {
                paths.stay_home(false);
            }
            Turn::Launcher(id, mode)
        }
        Target::System { target } => match SystemTarget::parse(&target) {
            None | Some(SystemTarget::Home) => {
                // The home itself, not the page the built-in Launcher last handed the screen over from.
                paths.forget_return_page();
                paths.stay_home(true);
                Turn::Builtin(BuiltinArgs { stay_home: true, ..BuiltinArgs::default() }, None, Vec::new())
            }
            Some(page) => Turn::Builtin(BuiltinArgs { open: Some(page.as_string()), ..BuiltinArgs::default() }, return_to, return_stack),
        },
    }
}

/// The app ID the built-in Launcher asked for in `/run/gizlet-launch`, removed.
fn take_request(paths: &Paths) -> Option<String> {
    let text = fs::read_to_string(&paths.request).ok()?;
    let _ = remove(&paths.request);
    text.lines().next().map(str::trim).filter(|id| !id.is_empty()).map(str::to_string)
}

/// The programs on Gizlet OS: the built-in Launcher against the runtime that `gizlet-run` resolves
/// at each start (the trial runtime of a system update first), and this CLI.
pub struct System {
    pub launcher: PathBuf,
    pub cli: PathBuf,
    pub prefix: PathBuf,
}

impl System {
    /// `gizlet-run` as `start.sh` resolves it: an update on trial's runtime, the chosen one, or the card's.
    fn runtime_runner() -> PathBuf {
        for candidate in [
            PathBuf::from("/run/gizlet-ota-runtime/bin/gizlet-run"),
            gizlet_base::paths::system_device_path("runtime/1-current/bin/gizlet-run"),
        ] {
            if let Ok(real) = fs::canonicalize(&candidate) {
                return real;
            }
        }
        gizlet_base::paths::system_device_path("runtime/1/bin/gizlet-run")
    }

    fn running_runtime(runner: &Path) -> PathBuf {
        runner.parent().and_then(Path::parent).map(Path::to_path_buf).unwrap_or_default()
    }

    fn build_builtin_command(&self, runner: &Path, args: &[String], force_mesa: bool) -> std::process::Command {
        let mut cmd = if fs::symlink_metadata("/run/gizlet-ota-trial").is_ok_and(|m| m.file_type().is_symlink()) {
            let mut cmd = std::process::Command::new("/usr/lib/gizlet/gizlet-ota-boot");
            cmd.arg("supervise").arg(runner).arg(&self.launcher);
            cmd
        } else {
            let mut cmd = std::process::Command::new(runner);
            cmd.arg(&self.launcher);
            cmd
        };
        cmd.args(args).env("GIZLET_RUNNING_RUNTIME", Self::running_runtime(runner));
        if force_mesa {
            cmd.env_remove("GIZLET_GPU_DRIVER");
        }
        cmd
    }
}

#[cfg(unix)]
#[cfg_attr(not(all(target_os = "linux", feature = "gizlet-os")), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
enum G31LaunchOutcome {
    /// G31 confirmed a visible, fault-free frame and later exited with `code`.
    Healthy(i32),
    /// Launcher cleanly handed off to a profile launcher or app before display init.
    CleanHandoff(i32),
    /// Launcher crashed, exited non-zero, or hung before confirming its first frame.
    Failed(String),
}

#[cfg(unix)]
#[cfg_attr(not(all(target_os = "linux", feature = "gizlet-os")), allow(dead_code))]
fn controlling_tty_fd() -> Option<libc::c_int> {
    [0, 1, 2].into_iter().find(|&fd| unsafe { libc::isatty(fd) == 1 })
}

#[cfg(unix)]
#[cfg_attr(not(all(target_os = "linux", feature = "gizlet-os")), allow(dead_code))]
fn set_terminal_pgrp(tty_fd: libc::c_int, pgrp: libc::pid_t) {
    unsafe {
        let old = libc::signal(libc::SIGTTOU, libc::SIG_IGN);
        libc::tcsetpgrp(tty_fd, pgrp);
        libc::signal(libc::SIGTTOU, old);
    }
}

/// Restores this process's group as the controlling terminal's foreground group
/// on every return path (healthy exit, handoff, failure, timeout, or spawn error).
#[cfg(unix)]
#[cfg_attr(not(all(target_os = "linux", feature = "gizlet-os")), allow(dead_code))]
struct TerminalGuard {
    tty_fd: Option<libc::c_int>,
}

#[cfg(unix)]
#[cfg_attr(not(all(target_os = "linux", feature = "gizlet-os")), allow(dead_code))]
impl TerminalGuard {
    fn capture() -> Self {
        Self { tty_fd: controlling_tty_fd() }
    }
}

#[cfg(unix)]
impl Drop for TerminalGuard {
    fn drop(&mut self) {
        if let Some(fd) = self.tty_fd {
            set_terminal_pgrp(fd, unsafe { libc::getpgrp() });
        }
    }
}

/// Runs `cmd` in its own foreground process group (transferring terminal
/// ownership before exec and restoring it on exit) and waits for `healthy_path`
/// to appear within `timeout`. If `cmd` crashes or hangs before confirming
/// health (and did not request a clean handoff), returns `G31LaunchOutcome::Failed`.
#[cfg(unix)]
#[cfg_attr(not(all(target_os = "linux", feature = "gizlet-os")), allow(dead_code))]
fn supervise_g31_command(
    cmd: &mut std::process::Command,
    healthy_path: &Path,
    paths: &Paths,
    timeout: Duration,
) -> G31LaunchOutcome {
    use std::os::unix::process::CommandExt;

    let terminal = TerminalGuard::capture();
    let tty_fd = terminal.tty_fd;
    // Match `supervise::spawn`: put the child in its own process group and make
    // it the terminal's foreground group before exec so raylib's DRM terminal
    // setup (tcsetattr) never stops Launcher with SIGTTOU under boot-session's PTY.
    unsafe {
        cmd.pre_exec(move || {
            if libc::setpgid(0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if let Some(fd) = tty_fd {
                let old = libc::signal(libc::SIGTTOU, libc::SIG_IGN);
                libc::tcsetpgrp(fd, libc::getpid());
                libc::signal(libc::SIGTTOU, old);
            }
            Ok(())
        });
    }
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            eprintln!("gizlet session: failed to spawn G31 launcher: {err}");
            return G31LaunchOutcome::Failed("spawn_error".into());
        }
    };
    let pgid = child.id() as libc::pid_t;
    let deadline = Instant::now() + timeout;
    loop {
        if gizlet_device::gpu_driver::is_regular_file(healthy_path) {
            return G31LaunchOutcome::Healthy(status_of(child.wait()));
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                let code = status_of(Ok(status));
                if gizlet_device::gpu_driver::is_regular_file(healthy_path) {
                    return G31LaunchOutcome::Healthy(code);
                }
                if code == 0 && (paths.read_state().next.is_some() || paths.request.is_file()) {
                    return G31LaunchOutcome::CleanHandoff(0);
                }
                return G31LaunchOutcome::Failed(format!("exit_{code}"));
            }
            Ok(None) => {}
            Err(err) => {
                eprintln!("gizlet session: failed waiting on G31 launcher: {err}");
                return G31LaunchOutcome::Failed("wait_error".into());
            }
        }
        if Instant::now() >= deadline {
            if pgid > 0 {
                unsafe {
                    libc::kill(-pgid, libc::SIGTERM);
                }
            }
            let grace = Instant::now() + Duration::from_millis(1500);
            while Instant::now() < grace {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    return G31LaunchOutcome::Failed("startup_timeout".into());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            if pgid > 0 {
                unsafe {
                    libc::kill(-pgid, libc::SIGKILL);
                }
            }
            let _ = child.wait();
            return G31LaunchOutcome::Failed("startup_timeout".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(all(target_os = "linux", feature = "gizlet-os"))]
fn restart_system_ui_for_mesa() {
    let active = std::process::Command::new("systemctl")
        .args(["is-active", "--quiet", "gizlet-system-ui.service"])
        .status()
        .is_ok_and(|s| s.success());
    if active {
        let _ = std::process::Command::new("systemctl")
            .args(["restart", "--no-block", "gizlet-system-ui.service"])
            .status();
    }
}

impl Runner for System {
    fn builtin(&mut self, args: &[String]) -> i32 {
        let runner = Self::runtime_runner();
        #[cfg(all(target_os = "linux", feature = "gizlet-os"))]
        {
            let runtime_root = Self::running_runtime(&runner);
            let healthy_path = Path::new(gizlet_device::gpu_driver::GPU_DRIVER_HEALTHY_PATH);
            let latch_path = Path::new(gizlet_device::gpu_driver::GPU_DRIVER_LATCH_PATH);
            let fallback_path = Path::new(gizlet_device::gpu_driver::GPU_DRIVER_FALLBACK_PATH);
            if !gizlet_device::gpu_driver::is_regular_file(healthy_path)
                && gizlet_device::gpu_driver::g31_will_be_active(&self.prefix, &runtime_root, latch_path)
            {
                if crate::hold_select::held() {
                    println!("Gizlet session: SELECT held at boot; reverting graphics driver from G31 to Mesa");
                    gizlet_device::gpu_driver::fallback_to_mesa(&self.prefix, latch_path, fallback_path, "select_held");
                    gizlet_device::gpu_driver::sync_legacy_config_to_mesa();
                    restart_system_ui_for_mesa();
                    return status_of(self.build_builtin_command(&runner, args, true).status());
                }
                let mut cmd = self.build_builtin_command(&runner, args, false);
                match supervise_g31_command(
                    &mut cmd,
                    healthy_path,
                    &Paths::system(),
                    gizlet_device::gpu_driver::G31_STARTUP_TIMEOUT,
                ) {
                    G31LaunchOutcome::Healthy(code) | G31LaunchOutcome::CleanHandoff(code) => {
                        return code;
                    }
                    G31LaunchOutcome::Failed(reason) => {
                        eprintln!(
                            "Gizlet session: G31 failed initial display check ({reason}); reverting to Mesa and retrying Launcher"
                        );
                        gizlet_device::gpu_driver::fallback_to_mesa(&self.prefix, latch_path, fallback_path, &reason);
                        gizlet_device::gpu_driver::sync_legacy_config_to_mesa();
                        restart_system_ui_for_mesa();
                        return status_of(self.build_builtin_command(&runner, args, true).status());
                    }
                }
            }
        }
        status_of(self.build_builtin_command(&runner, args, false).status())
    }

    fn cli(&mut self, args: &[String]) -> i32 {
        let runtime = Self::running_runtime(&Self::runtime_runner());
        let mut cmd = std::process::Command::new(&self.cli);
        cmd.args(args).env("GIZLET_RUNNING_RUNTIME", runtime);
        #[cfg(all(target_os = "linux", feature = "gizlet-os"))]
        {
            let run_id = match args {
                [run, flag, id, ..] if run == "run" && matches!(flag.as_str(), "--launcher-mode" | "--preview") => {
                    Some(id.as_str())
                }
                [run, id, ..] if run == "run" => Some(id.as_str()),
                _ => None,
            };
            if run_id.is_some_and(|id| self.desktop_session(id).is_some()) {
                let status = status_of(cmd.spawn().and_then(|mut child| {
                    let result = child.wait();
                    if result.is_ok() {
                        // A killed supervisor cannot run its Drop handlers.
                        crate::supervise::desktop::recover(child.id());
                    }
                    result
                }));
                gizlet_device::drm_reset::clear_non_primary_planes();
                return status;
            }
        }
        let status = status_of(cmd.status());
        #[cfg(all(target_os = "linux", feature = "gizlet-os"))]
        if status >= 128 {
            // If `gizlet run` itself was killed by a signal, its own exit cleanup did not run.
            gizlet_device::drm_reset::clear_non_primary_planes();
        }
        status
    }

    fn launchable(&mut self, id: &str) -> Result<(), String> {
        launchable(&self.prefix, id)
    }

    fn desktop_session(&mut self, id: &str) -> Option<DesktopSession> {
        gizlet_packages::apps::Library::new(self.prefix.clone())
            .lookup(id)
            .ok()
            .filter(|app| app.manifest.kind() == gizlet_packages::apps::Kind::App && app.pending_gzl.is_none())
            .and_then(|app| app.manifest.desktop_session)
    }
}

/// An exit status as a shell reports it: 128 plus the signal that ended it.
fn status_of(status: std::io::Result<std::process::ExitStatus>) -> i32 {
    match status {
        Ok(status) => {
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                if let Some(signal) = status.signal() {
                    return 128 + signal;
                }
            }
            status.code().unwrap_or(1)
        }
        Err(error) => {
            eprintln!("gizlet session: {error}");
            127
        }
    }
}

/// `gizlet session --launcher PATH`: the session `start.sh` hands its loop to.
pub fn command(args: &[String]) -> i32 {
    if !gizlet_base::users::is_root() {
        eprintln!("gizlet: session is for the boot session (root)");
        return crate::broker::REFUSED;
    }
    let launcher = match args {
        [flag, path] if flag == "--launcher" => PathBuf::from(path),
        _ => {
            eprintln!("usage: gizlet session --launcher PATH");
            return 2;
        }
    };
    let cli = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(error) => {
            eprintln!("gizlet session: cannot find this program: {error}");
            return 1;
        }
    };
    run(&Paths::system(), &mut System { launcher, cli, prefix: gizlet_base::paths::prefix() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    /// What the next program does, given the arguments it ran with: its exit status and how many
    /// seconds it ran.
    type Step = Box<dyn FnMut(&Paths, &[String]) -> (i32, u64)>;

    /// Plays the programs' parts from a script: each step says what the next program does.
    struct Script {
        paths: Paths,
        steps: VecDeque<Step>,
        ran: Vec<String>,
        clock: Instant,
        not_launchable: Vec<String>,
        desktop_sessions: std::collections::BTreeMap<String, DesktopSession>,
        /// What the session waited for, in turn.
        pauses: Vec<Duration>,
    }

    impl Script {
        fn new(paths: Paths) -> Script {
            Script {
                paths,
                steps: VecDeque::new(),
                ran: Vec::new(),
                clock: Instant::now(),
                not_launchable: Vec::new(),
                desktop_sessions: std::collections::BTreeMap::new(),
                pauses: Vec::new(),
            }
        }

        /// The next program `expect`s these arguments, does `then` and ends with `status` after `secs`.
        fn step(mut self, expect: &str, secs: u64, status: i32, mut then: impl FnMut(&Paths) + 'static) -> Script {
            let expect = expect.to_string();
            self.steps.push_back(Box::new(move |paths, args| {
                assert_eq!(args.join(" "), expect);
                then(paths);
                (status, secs)
            }));
            self
        }

        fn play(&mut self, who: &str, args: &[String]) -> i32 {
            self.ran.push(format!("{who} {}", args.join(" ")).trim().to_string());
            let mut step = self.steps.pop_front().unwrap_or_else(|| panic!("nothing scripted for {who} {args:?}; ran {:?}", self.ran));
            let (status, secs) = step(&self.paths, args);
            self.clock += Duration::from_secs(secs);
            status
        }
    }

    impl Runner for Script {
        fn builtin(&mut self, args: &[String]) -> i32 {
            self.play("builtin", args)
        }

        fn cli(&mut self, args: &[String]) -> i32 {
            self.play("cli", args)
        }

        fn launchable(&mut self, id: &str) -> Result<(), String> {
            if self.not_launchable.iter().any(|n| n == id) {
                Err("gone".into())
            } else {
                Ok(())
            }
        }

        fn desktop_session(&mut self, id: &str) -> Option<DesktopSession> {
            self.desktop_sessions.get(id).copied()
        }

        fn now(&mut self) -> Instant {
            self.clock
        }

        fn pause(&mut self, time: Duration) {
            self.pauses.push(time);
            self.clock += time;
        }
    }

    fn paths(name: &str) -> Paths {
        let dir = std::env::temp_dir().join(format!("gizlet-handoff-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Paths::under(&dir)
    }

    const HALL: &str = "io.gizlet.arcade-hall";
    const GAME: &str = "io.gizlet.overeaten";

    fn launcher() -> Target {
        Target::Launcher { id: HALL.into(), mode: LauncherMode::Launcher }
    }

    fn app(id: &str) -> Target {
        Target::App { id: id.into(), args: Vec::new() }
    }

    #[test]
    fn the_state_file_reads_as_documented() {
        let state = State {
            next: Some(app(GAME)),
            return_to: Some(launcher()),
            return_stack: Vec::new(),
            return_context: Some(ReturnContext {
                reason: "app_exit".into(),
                app_id: Some(GAME.into()),
                duration_secs: 1420,
                exit_code: Some(0),
                backgrounded: false,
            }),
        };
        let json = serde_json::to_value(&state).unwrap();
        assert_eq!(json["next"], serde_json::json!({"kind": "app", "id": GAME, "args": []}));
        assert_eq!(json["return_to"], serde_json::json!({"kind": "launcher", "id": HALL, "mode": "launcher"}));
        assert_eq!(json["return_context"]["duration_secs"], 1420);
        let documented: State = serde_json::from_str(
            r#"{"next":{"kind":"system","target":"settings/wifi"},"return_to":{"kind":"launcher","id":"io.gizlet.arcade-hall"}}"#,
        )
        .unwrap();
        assert_eq!(documented.next, Some(Target::System { target: "settings/wifi".into() }));
        assert_eq!(documented.return_to, Some(launcher()), "mode defaults to launcher");
        let p = paths("state");
        p.write_state(&state).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&p.state).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert_eq!(p.take_state(), state);
        assert!(!p.state.exists());
        assert_eq!(p.take_state(), State::default());
    }

    #[test]
    fn system_targets_are_the_documented_pages_only() {
        for ok in [
            "home", "services", "service_detail/io.gizlet.tailscale", "app_detail/io.gizlet.overeaten", "now_playing", "profiles", "power",
            "store", "store/search", "store/updates", "store/detail/github.com/gizlet/overeaten", "store/detail/gizlet.io/idy/rocket",
            "store/detail/rocket", "settings", "settings/wifi", "settings/performance", "settings/profiles", "settings/printers",
            "settings/downloads", "settings/runtimes", "confirm",
        ] {
            let target = SystemTarget::parse(ok).unwrap_or_else(|| panic!("{ok}"));
            assert_eq!(target.as_string(), ok);
            assert_eq!(target.app_openable(), ok != "confirm");
        }
        for bad in [
            "", "home/x", "settings/root", "settings/assets", "settings/", "store/detail/", "store/detail/evil.com/a/b", "store/detail/github.com/../x",
            "store/other", "app_detail/../../etc", "shell", "power/off", "store/detail/a/b", "confirm/1",
        ] {
            assert_eq!(SystemTarget::parse(bad), None, "{bad}");
        }
        assert_eq!(SETTINGS_CATEGORIES.len(), 22);
        let kids: Vec<String> = ["home", "profiles", "power", "store", "settings", "settings/wifi", "now_playing", "confirm"]
            .into_iter()
            .filter(|t| SystemTarget::parse(t).unwrap().kids_allowed())
            .map(String::from)
            .collect();
        assert_eq!(kids, ["home", "profiles", "power"]);
    }

    #[test]
    fn builtin_options_round_trip() {
        let args = BuiltinArgs { open: Some("settings/wifi".into()), stay_home: true };
        assert_eq!(args.to_args().join(" "), "--open settings/wifi --stay-home");
        assert_eq!(BuiltinArgs::parse(&args.to_args()).unwrap(), args);
        assert!(BuiltinArgs::parse(&["--open".into(), "shell".into()]).is_err());
        assert_eq!(BuiltinArgs::parse(&[]).unwrap(), BuiltinArgs::default());
    }

    #[test]
    fn boot_hands_off_and_a_game_returns_to_the_launcher_with_how_it_went() {
        let p = paths("flat");
        let mut s = Script::new(p.clone())
            // The built-in Launcher hands the screen over before opening the display.
            .step("", 0, 0, |p| p.request(launcher(), None).unwrap())
            // The launcher asks for a game.
            .step(&format!("run --launcher-mode {HALL}"), 30, 0, |p| {
                assert_eq!(p.read_state().return_context, None, "nothing came before at boot");
                p.request(app(GAME), Some(launcher())).unwrap();
            })
            .step(&format!("run {GAME}"), 1420, 0, |p| {
                assert_eq!(p.read_state().return_to, Some(launcher()), "the game's own requests keep coming back");
            })
            // Back in the launcher, which learns how the game went, then is quit from the FN menu.
            .step(&format!("run --launcher-mode {HALL}"), 5, 143, |p| {
                let context = p.read_state().return_context.unwrap();
                assert_eq!(context.reason, "app_exit");
                assert_eq!(context.app_id.as_deref(), Some(GAME));
                assert_eq!((context.duration_secs, context.exit_code, context.backgrounded), (1420, Some(0), false));
                p.stay_home(true);
            })
            .step("--stay-home", 0, 0, |_| {});
        assert_eq!(run(&p, &mut s), 0);
        assert!(p.staying_home(), "the person stays on the built-in home");
        assert!(s.pauses.is_empty(), "a quit is no failure");
    }

    #[test]
    fn a_game_in_the_background_comes_back_to_the_launcher_and_resumes_from_it() {
        let p = paths("background");
        let mut s = Script::new(p.clone())
            .step("", 0, 0, |p| p.request(launcher(), None).unwrap())
            .step(&format!("run --launcher-mode {HALL}"), 3, 0, |p| p.request(app("io.gizlet.live"), Some(launcher())).unwrap())
            .step("run io.gizlet.live", 60, 0, |p| fs::write(&p.background, "io.gizlet.live 4242\n").unwrap())
            .step(&format!("run --launcher-mode {HALL}"), 20, 0, |p| {
                let context = p.read_state().return_context.unwrap();
                assert_eq!(context.reason, "app_background");
                assert!(context.backgrounded && context.exit_code.is_none());
                // apps.resume: the same `gizlet run`, which brings the process forward.
                p.request(app("io.gizlet.live"), Some(launcher())).unwrap();
            })
            .step("run io.gizlet.live", 5, 0, |p| {
                let _ = fs::remove_file(&p.background);
                p.request(Target::System { target: "home".into() }, None).unwrap();
            })
            .step("--stay-home", 0, 0, |_| {});
        assert_eq!(run(&p, &mut s), 0);
        assert!(p.staying_home());
    }

    #[test]
    fn a_system_page_hands_the_screen_back_when_left() {
        let p = paths("system");
        let mut s = Script::new(p.clone())
            .step("", 0, 0, |p| p.request(launcher(), None).unwrap())
            .step(&format!("run --launcher-mode {HALL}"), 3, 0, |p| p.request(Target::System { target: "settings/wifi".into() }, Some(launcher())).unwrap())
            .step("--open settings/wifi", 40, 0, |p| {
                // The page knows where B goes.
                assert_eq!(p.read_state().return_to, Some(launcher()));
                let back = p.read_state().return_to.unwrap();
                p.request(back, None).unwrap();
            })
            .step(&format!("run --launcher-mode {HALL}"), 3, 0, |p| p.request(Target::System { target: "store".into() }, Some(launcher())).unwrap())
            // An app opened from the Store page goes back to the launcher after.
            .step("--open store", 10, 0, |p| fs::write(&p.request, format!("{GAME}\n")).unwrap())
            .step(&format!("run {GAME}"), 50, 1, |_| {})
            .step(&format!("run --launcher-mode {HALL}"), 3, 0, |p| assert_eq!(p.read_state().return_context.unwrap().exit_code, Some(1)))
            .step("--stay-home", 0, 7, |_| {});
        assert_eq!(run(&p, &mut s), 7, "the built-in Launcher's status ends the session");
        assert!(p.staying_home(), "a launcher that ends on its own leaves the person home");
    }

    #[test]
    fn a_launcher_that_fails_starts_again_until_the_person_holds_select() {
        let p = paths("crash");
        let mut s = Script::new(p.clone())
            .step("", 0, 0, |p| p.request(launcher(), None).unwrap())
            .step(&format!("run --launcher-mode {HALL}"), 2, 139, |_| {})
            .step(&format!("run --launcher-mode {HALL}"), 30, 134, |_| {})
            .step(&format!("run --launcher-mode {HALL}"), 1, 101, |_| {})
            .step(&format!("run --launcher-mode {HALL}"), 1, 101, |_| {})
            // The person holds SELECT: `gizlet run` keeps it from starting and marks the built-in home.
            .step(&format!("run --launcher-mode {HALL}"), 1, 0, |p| p.stay_home(true))
            .step("--stay-home", 0, 0, |p| {
                assert!(p.staying_home());
                // 进入〈启动器〉 on the dock.
                p.request(launcher(), None).unwrap();
            })
            .step(&format!("run --launcher-mode {HALL}"), 1, 101, |p| assert!(!p.staying_home(), "going back clears it"))
            .step(&format!("run --launcher-mode {HALL}"), 1, 0, |p| p.request(app(GAME), Some(launcher())).unwrap())
            .step(&format!("run {GAME}"), 1, 0, |_| {})
            .step(&format!("run --launcher-mode {HALL}"), 1, 0, |_| {})
            .step("--stay-home", 0, 0, |_| {});
        assert_eq!(run(&p, &mut s), 0);
        assert_eq!(s.pauses, [RESTART_PAUSE; 5], "a pause before each start after a failure, and only then");
    }

    #[test]
    fn a_launcher_that_is_gone_or_not_allowed_leaves_the_built_in_one() {
        let p = paths("gone");
        let mut s = Script::new(p.clone()).step("", 0, 0, |p| p.request(launcher(), None).unwrap()).step("--stay-home", 0, 0, |_| {});
        s.not_launchable.push(HALL.into());
        assert_eq!(run(&p, &mut s), 0);
        assert!(p.staying_home());
    }

    #[test]
    fn a_launcher_tried_out_returns_to_the_built_in_one_without_staying_home() {
        let p = paths("preview");
        let preview = Target::Launcher { id: HALL.into(), mode: LauncherMode::Preview };
        let mut s = Script::new(p.clone())
            .step("", 0, 0, move |p| p.request(preview.clone(), None).unwrap())
            .step(&format!("run --preview {HALL}"), 1, 101, |_| {})
            .step("--stay-home", 0, 0, |_| {});
        assert_eq!(run(&p, &mut s), 0);
        assert!(!p.staying_home(), "trying one out changes nothing for later");
        assert!(s.pauses.is_empty(), "one tried out that fails is not started again");
    }

    /// What the built-in Launcher does as it hands the screen over: saves the page it is on.
    fn save_page(p: &Paths, page: &str) {
        fs::write(&p.return_page, page).unwrap();
    }

    /// What the built-in Launcher does as it starts: takes the page it saved, to open it again.
    fn restored_page(p: &Paths) -> Option<String> {
        let page = fs::read_to_string(&p.return_page).ok();
        let _ = fs::remove_file(&p.return_page);
        page
    }

    #[test]
    fn the_built_in_launcher_comes_back_to_its_page_only_from_what_it_handed_the_screen_to() {
        let p = paths("return-page");
        let preview = Target::Launcher { id: HALL.into(), mode: LauncherMode::Preview };
        let mut s = Script::new(p.clone())
            .step("", 0, 0, |p| p.request(launcher(), None).unwrap())
            // The launcher opens a game's page, and the person starts the game from it.
            .step(&format!("run --launcher-mode {HALL}"), 3, 0, |p| {
                p.request(Target::System { target: format!("app_detail/{GAME}") }, Some(launcher())).unwrap()
            })
            .step(&format!("--open app_detail/{GAME}"), 5, 0, |p| {
                save_page(p, "app_detail");
                fs::write(&p.request, format!("{GAME}\n")).unwrap();
            })
            .step(&format!("run {GAME}"), 50, 0, |_| {})
            // Back in the launcher, which asks for the built-in home: the home, not the game's page.
            .step(&format!("run --launcher-mode {HALL}"), 3, 0, |p| {
                assert!(!p.return_page.exists(), "the launcher is home now");
                p.request(Target::System { target: "home".into() }, None).unwrap();
            })
            .step("--stay-home", 0, 0, move |p| {
                assert_eq!(restored_page(p), None, "the home it was asked for");
                // The person tries a launcher out from its page.
                save_page(p, "app_detail");
                p.request(preview.clone(), None).unwrap();
            })
            .step(&format!("run --preview {HALL}"), 20, 0, |_| {})
            .step("--stay-home", 0, 0, |p| {
                assert_eq!(restored_page(p).as_deref(), Some("app_detail"), "back on the page it was tried from");
                // The person starts a game from the built-in Launcher's library.
                save_page(p, "library");
                fs::write(&p.request, format!("{GAME}\n")).unwrap();
            })
            .step(&format!("run {GAME}"), 50, 0, |_| {})
            .step("", 0, 0, |p| {
                assert_eq!(restored_page(p).as_deref(), Some("library"), "back from the game it started, on its page");
                save_page(p, "library");
                fs::write(&p.request, format!("{GAME}\n")).unwrap();
            })
            // This time the game asks for the built-in home.
            .step(&format!("run {GAME}"), 50, 0, |p| p.request(Target::System { target: "home".into() }, None).unwrap())
            .step("--stay-home", 0, 0, |p| {
                assert_eq!(restored_page(p), None, "the home it was asked for");
                // 进入〈启动器〉 on the dock.
                save_page(p, "home");
                p.request(launcher(), None).unwrap();
            })
            // Quit from the FN menu: the built-in home, not where the person last left the built-in.
            .step(&format!("run --launcher-mode {HALL}"), 30, 143, |p| p.stay_home(true))
            .step("--stay-home", 0, 0, |p| assert_eq!(restored_page(p), None));
        assert_eq!(run(&p, &mut s), 0);
    }

    #[test]
    fn a_launcher_left_with_select_leaves_the_built_in_home_not_a_page_opened_for_it() {
        let p = paths("crash-page");
        let mut s = Script::new(p.clone())
            .step("", 0, 0, |p| p.request(launcher(), None).unwrap())
            .step(&format!("run --launcher-mode {HALL}"), 3, 0, |p| {
                p.request(Target::System { target: format!("app_detail/{GAME}") }, Some(launcher())).unwrap()
            })
            .step(&format!("--open app_detail/{GAME}"), 5, 0, |p| {
                save_page(p, "app_detail");
                fs::write(&p.request, format!("{GAME}\n")).unwrap();
            })
            .step(&format!("run {GAME}"), 50, 0, |_| {})
            .step(&format!("run --launcher-mode {HALL}"), 1, 101, |_| {})
            .step(&format!("run --launcher-mode {HALL}"), 1, 101, |_| {})
            // The person holds SELECT as it starts again.
            .step(&format!("run --launcher-mode {HALL}"), 1, 0, |p| p.stay_home(true))
            .step("--stay-home", 0, 0, |p| assert_eq!(restored_page(p), None, "the home, not the page opened for it"));
        assert_eq!(run(&p, &mut s), 0);
    }

    #[test]
    fn a_container_desktop_launcher_selection_never_enters_the_restart_loop() {
        let p = paths("desktop-container-launcher");
        let id = "dev.example.container-desktop";
        let mut s = Script::new(p.clone());
        s.desktop_sessions.insert(id.into(), DesktopSession::Container);
        assert_eq!(
            launcher_turn(&p, &mut s, id.into(), LauncherMode::Launcher, None),
            Turn::Builtin(BuiltinArgs { stay_home: true, ..BuiltinArgs::default() }, None, Vec::new())
        );
        assert_eq!(p.take_desktop_notice(), Some(DesktopNotice::Unavailable));
        assert!(s.ran.is_empty() && s.pauses.is_empty());
    }

    #[test]
    fn a_guarded_desktop_launcher_hands_off_to_apps_and_falls_back_home_on_failure() {
        let p = paths("desktop-guarded-launcher");
        let id = "dev.example.guarded-launcher";
        let mut s = Script::new(p.clone())
            .step(&format!("run --launcher-mode {id}"), 2, 0, |p| {
                p.record_desktop_notice(DesktopNotice::Closed);
                p.request(Target::App { id: "io.gizlet.game".into(), args: Vec::new() }, None).unwrap();
            });
        s.desktop_sessions.insert(id.into(), DesktopSession::Guarded);
        assert_eq!(
            launcher_turn(&p, &mut s, id.into(), LauncherMode::Launcher, None),
            Turn::App {
                id: "io.gizlet.game".into(),
                args: Vec::new(),
                return_to: Some(Target::Launcher { id: id.into(), mode: LauncherMode::Launcher }),
                return_stack: Vec::new(),
            }
        );
        assert_eq!(p.take_desktop_notice(), None);

        let mut fail = Script::new(p.clone())
            .step(&format!("run --launcher-mode {id}"), 1, 1, |p| {
                p.record_desktop_notice(DesktopNotice::Pressure);
            });
        fail.desktop_sessions.insert(id.into(), DesktopSession::Guarded);
        assert_eq!(
            launcher_turn(&p, &mut fail, id.into(), LauncherMode::Launcher, None),
            Turn::Builtin(BuiltinArgs { stay_home: true, ..BuiltinArgs::default() }, None, Vec::new())
        );
        assert_eq!(p.take_desktop_notice(), Some(DesktopNotice::Pressure));
        assert!(p.staying_home());
        assert!(fail.pauses.is_empty());
    }

    #[test]
    fn desktop_failure_returns_once_with_a_host_reason_and_allows_a_fresh_launch() {
        let p = paths("desktop-recovery");
        let id = "dev.example.desktop";
        let launch = move |p: &Paths| fs::write(&p.request, id).unwrap();
        let mut s = Script::new(p.clone())
            .step("", 0, 0, launch)
            .step(&format!("run {id}"), 1, 1, |p| p.record_desktop_notice(DesktopNotice::LowMemory))
            .step("", 0, 0, move |p| {
                assert_eq!(p.take_desktop_notice(), Some(DesktopNotice::LowMemory));
                assert_eq!(p.take_desktop_notice(), None);
                launch(p);
            })
            .step(&format!("run {id}"), 0, 1, |_| {})
            .step("", 0, 0, |p| assert_eq!(p.take_desktop_notice(), Some(DesktopNotice::Failed)));
        s.desktop_sessions.insert(id.into(), DesktopSession::Container);
        assert_eq!(run(&p, &mut s), 0);
        fs::write(p.desktop_notice(), b"arbitrary app text").unwrap();
        assert_eq!(p.take_desktop_notice(), None);
    }

    #[test]
    fn the_built_in_launchers_own_requests_still_work() {
        let p = paths("legacy");
        let mut s = Script::new(p.clone())
            .step("", 0, 0, |p| fs::write(&p.request, format!("{GAME}\n")).unwrap())
            .step(&format!("run {GAME}"), 10, 0, |_| {})
            .step("", 0, 3, |_| {});
        assert_eq!(run(&p, &mut s), 3);
        assert_eq!(s.ran, ["builtin", &format!("cli run {GAME}"), "builtin"]);
    }

    #[test]
    fn the_built_in_launcher_hands_off_at_boot_only_to_an_app_that_can_start() {
        let root = std::env::temp_dir().join(format!("gizlet-handoff-auto-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let p = Paths::under(&root.join("run"));
        fs::create_dir_all(root.join("run")).unwrap();
        let profiles = gizlet_base::profiles::Profiles::new(root.clone());
        let profile = profiles.current_dir().unwrap();
        assert_eq!(auto_launcher(&root, &p, false, false), None, "the built-in home by default");
        let settings = gizlet_base::settings::Settings { launcher: Some(HALL.into()), ..Default::default() };
        settings.save(&gizlet_base::settings::settings_path(&profile)).unwrap();
        assert_eq!(auto_launcher(&root, &p, false, false), None, "not installed");
        let dir = root.join("device/packages/apps").join(HALL);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("manifest.json"),
            format!(r#"{{"schema":3,"kind":"app","id":"{HALL}","name":"Hall","version":"1","tier":"lite","target":"aarch64-unknown-linux-gnu","entry":"hall"}}"#),
        )
        .unwrap();
        assert_eq!(auto_launcher(&root, &p, false, false).as_deref(), Some(HALL));
        assert_eq!(auto_launcher(&root, &p, true, false), None, "--stay-home");
        assert_eq!(auto_launcher(&root, &p, false, true), None, "--open");
        p.stay_home(true);
        assert_eq!(auto_launcher(&root, &p, false, false), None);
        p.stay_home(false);
        let welcome = gizlet_base::settings::welcome_pending_path(&root);
        fs::create_dir_all(welcome.parent().unwrap()).unwrap();
        fs::write(&welcome, "").unwrap();
        assert_eq!(auto_launcher(&root, &p, false, false), None, "the first boot's welcome comes first");
        fs::remove_file(&welcome).unwrap();
        // A child profile opens it only once a parent allows it.
        let kid = profiles.current_id().unwrap();
        let mut parental = gizlet_base::parental::Parental::default();
        parental.set_pin("1234").unwrap();
        parental.set_child(&kid, true);
        parental.save(&gizlet_base::parental::Parental::path_in(&root)).unwrap();
        assert_eq!(auto_launcher(&root, &p, false, false), None);
        parental.set_allowed(&kid, HALL, true);
        parental.save(&gizlet_base::parental::Parental::path_in(&root)).unwrap();
        assert_eq!(auto_launcher(&root, &p, false, false).as_deref(), Some(HALL));
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn g31_supervision_distinguishes_healthy_handoff_crash_and_hang() {
        let p = paths("g31-supervise");
        let root = p.state.parent().unwrap().to_path_buf();
        let healthy = root.join("gpu-driver-healthy");

        // 1. Non-zero exit without healthy marker triggers fallback.
        let mut crash = std::process::Command::new("/bin/sh");
        crash.args(["-c", "exit 1"]);
        assert_eq!(
            supervise_g31_command(&mut crash, &healthy, &p, Duration::from_secs(2)),
            G31LaunchOutcome::Failed("exit_1".into())
        );

        // 2. Startup hang past timeout kills the child group and triggers fallback.
        let mut hang = std::process::Command::new("/bin/sh");
        hang.args(["-c", "sleep 30"]);
        assert_eq!(
            supervise_g31_command(&mut hang, &healthy, &p, Duration::from_millis(250)),
            G31LaunchOutcome::Failed("startup_timeout".into())
        );

        // 3. Clean exit with a handoff target does NOT falsely fall back.
        p.write_state(&State {
            next: Some(Target::Launcher { id: HALL.into(), mode: LauncherMode::Launcher }),
            ..State::default()
        })
        .unwrap();
        let mut handoff = std::process::Command::new("/bin/sh");
        handoff.args(["-c", "exit 0"]);
        assert_eq!(
            supervise_g31_command(&mut handoff, &healthy, &p, Duration::from_secs(2)),
            G31LaunchOutcome::CleanHandoff(0)
        );
        let _ = remove(&p.state);

        // 4. Creating the healthy marker marks the session healthy.
        let mut ok = std::process::Command::new("/bin/sh");
        ok.args(["-c", &format!("touch '{}' && exit 0", healthy.display())]);
        assert_eq!(
            supervise_g31_command(&mut ok, &healthy, &p, Duration::from_secs(2)),
            G31LaunchOutcome::Healthy(0)
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn g31_supervision_transfers_and_restores_pty_ownership() {
        use std::ffi::CStr;
        use std::os::fd::FromRawFd;
        use std::os::unix::process::CommandExt;

        if std::env::var_os("GIZLET_PTY_SUPERVISE_INNER").is_some() {
            assert_eq!(unsafe { libc::isatty(0) }, 1, "inner test must run on a controlling PTY");
            let self_pgrp = unsafe { libc::getpgrp() };
            assert_eq!(unsafe { libc::tcgetpgrp(0) }, self_pgrp);

            let p = paths("g31-pty-inner");
            let root = p.state.parent().unwrap().to_path_buf();
            let healthy = root.join("gpu-driver-healthy");

            // Modifying terminal attributes (stty -echo, analogous to raylib's
            // DRM tcsetattr) stops a background process group with SIGTTOU if
            // foreground terminal ownership was not transferred.
            let mut ok = std::process::Command::new("/bin/sh");
            ok.args([
                "-c",
                &format!("stty -echo && stty echo && touch '{}' && exit 0", healthy.display()),
            ]);
            assert_eq!(
                supervise_g31_command(&mut ok, &healthy, &p, Duration::from_secs(3)),
                G31LaunchOutcome::Healthy(0)
            );
            assert_eq!(
                unsafe { libc::tcgetpgrp(0) },
                self_pgrp,
                "terminal ownership must be restored after healthy exit"
            );

            // A hung child that also took the PTY must be terminated on timeout
            // and terminal ownership restored to the session group.
            let _ = fs::remove_file(&healthy);
            let mut hang = std::process::Command::new("/bin/sh");
            hang.args(["-c", "stty -echo && sleep 30"]);
            assert_eq!(
                supervise_g31_command(&mut hang, &healthy, &p, Duration::from_millis(300)),
                G31LaunchOutcome::Failed("startup_timeout".into())
            );
            assert_eq!(
                unsafe { libc::tcgetpgrp(0) },
                self_pgrp,
                "terminal ownership must be restored after startup timeout"
            );
            let _ = fs::remove_dir_all(&root);
            return;
        }

        let master_fd = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY) };
        assert!(master_fd >= 0, "posix_openpt failed");
        assert_eq!(unsafe { libc::grantpt(master_fd) }, 0, "grantpt failed");
        assert_eq!(unsafe { libc::unlockpt(master_fd) }, 0, "unlockpt failed");
        let slave_name = unsafe {
            let ptr = libc::ptsname(master_fd);
            assert!(!ptr.is_null(), "ptsname failed");
            CStr::from_ptr(ptr).to_owned()
        };
        let slave_fd = unsafe { libc::open(slave_name.as_ptr(), libc::O_RDWR | libc::O_NOCTTY) };
        assert!(slave_fd >= 0, "opening PTY slave failed");

        let exe = std::env::current_exe().unwrap();
        let mut child_cmd = std::process::Command::new(exe);
        child_cmd
            .args([
                "--exact",
                "handoff::tests::g31_supervision_transfers_and_restores_pty_ownership",
                "--nocapture",
            ])
            .env("GIZLET_PTY_SUPERVISE_INNER", "1");
        unsafe {
            child_cmd.pre_exec(move || {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::ioctl(slave_fd, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                for target in [0, 1, 2] {
                    if libc::dup2(slave_fd, target) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                if slave_fd > 2 {
                    libc::close(slave_fd);
                }
                libc::close(master_fd);
                Ok(())
            });
        }
        let mut child = child_cmd.spawn().expect("spawn PTY test helper");
        unsafe {
            libc::close(slave_fd);
        }
        let mut master = unsafe { fs::File::from_raw_fd(master_fd) };
        let reader = std::thread::spawn(move || {
            let mut out = Vec::new();
            let _ = std::io::Read::read_to_end(&mut master, &mut out);
            String::from_utf8_lossy(&out).into_owned()
        });
        let status = child.wait().expect("wait PTY test helper");
        let output = reader.join().unwrap_or_default();
        assert!(status.success(), "PTY supervision test failed ({status}):\n{output}");
    }

    #[test]
    fn confirm_detour_from_builtin_app_returns_to_app_then_builtin() {
        const INSTALLER: &str = "io.gizlet.installer-port";
        let p = paths("confirm-builtin");
        let installer_target = Target::App { id: INSTALLER.into(), args: vec!["--tab=all".into()] };
        let mut s = Script::new(p.clone())
            // Built-in Launcher starts installer with an arg.
            .step("", 0, 0, {
                let target = installer_target.clone();
                move |p| p.request(target.clone(), None).unwrap()
            })
            // Installer defers store.install and pushes --open confirm, returning to itself.
            .step(&format!("run {INSTALLER} --tab=all"), 10, 0, {
                let back = installer_target.clone();
                move |p| {
                    assert_eq!(p.read_state().return_to, None);
                    p.push_handoff(Target::System { target: "confirm".into() }, back.clone()).unwrap();
                }
            })
            // Built-in Launcher confirms and hands back to installer.
            .step("--open confirm", 4, 0, {
                let back = installer_target.clone();
                move |p| {
                    assert_eq!(p.read_state().return_to, Some(back.clone()));
                    assert!(p.read_state().return_stack.is_empty());
                    p.request(back.clone(), None).unwrap();
                }
            })
            // Installer resumes with its args and exits cleanly back to built-in home (no self-loop).
            .step(&format!("run {INSTALLER} --tab=all"), 15, 0, |p| {
                assert_eq!(p.read_state().return_to, None, "return_to must not point back to installer itself");
                assert!(p.read_state().return_stack.is_empty());
            })
            .step("", 0, 0, |_| {});
        assert_eq!(run(&p, &mut s), 0);
        let _ = fs::remove_dir_all(p.state.parent().unwrap());
    }

    #[test]
    fn confirm_detour_from_custom_launcher_app_preserves_outer_launcher_return_stack() {
        const INSTALLER: &str = "io.gizlet.installer-port";
        let p = paths("confirm-custom");
        let installer_target = app(INSTALLER);
        let mut s = Script::new(p.clone())
            // Boot into custom launcher.
            .step("", 0, 0, |p| p.request(launcher(), None).unwrap())
            // Custom launcher opens installer.
            .step(&format!("run --launcher-mode {HALL}"), 5, 0, {
                let target = installer_target.clone();
                move |p| p.request(target.clone(), Some(launcher())).unwrap()
            })
            // Installer pushes --open confirm, preserving custom launcher on return_stack.
            .step(&format!("run {INSTALLER}"), 12, 0, {
                let back = installer_target.clone();
                move |p| {
                    assert_eq!(p.read_state().return_to, Some(launcher()));
                    p.push_handoff(Target::System { target: "confirm".into() }, back.clone()).unwrap();
                }
            })
            // Built-in Launcher shows confirm dialog and returns to installer.
            .step("--open confirm", 3, 0, {
                let back = installer_target.clone();
                move |p| {
                    let state = p.read_state();
                    assert_eq!(state.return_to, Some(back.clone()));
                    assert_eq!(state.return_stack, vec![launcher()]);
                    p.request(back.clone(), None).unwrap();
                }
            })
            // Installer resumes knowing it still returns to custom launcher when exited.
            .step(&format!("run {INSTALLER}"), 20, 0, |p| {
                let state = p.read_state();
                assert_eq!(state.return_to, Some(launcher()));
                assert!(state.return_stack.is_empty());
            })
            // Custom launcher receives app_exit for installer, then quits to built-in home.
            .step(&format!("run --launcher-mode {HALL}"), 2, 0, |p| {
                let ctx = p.read_state().return_context.expect("custom launcher gets return_context");
                assert_eq!(ctx.reason, "app_exit");
                assert_eq!(ctx.app_id.as_deref(), Some(INSTALLER));
                assert_eq!(ctx.duration_secs, 20);
                p.stay_home(true);
            })
            .step("--stay-home", 0, 0, |_| {});
        assert_eq!(run(&p, &mut s), 0);
        let _ = fs::remove_dir_all(p.state.parent().unwrap());
    }

    #[test]
    fn repeated_push_handoff_for_same_caller_is_idempotent_and_does_not_relaunch_self() {
        const INSTALLER: &str = "io.gizlet.installer-port";
        let p = paths("confirm-repeat-push");
        let installer_target = app(INSTALLER);
        let mut s = Script::new(p.clone())
            .step("", 0, 0, |p| p.request(launcher(), None).unwrap())
            .step(&format!("run --launcher-mode {HALL}"), 5, 0, {
                let target = installer_target.clone();
                move |p| p.request(target.clone(), Some(launcher())).unwrap()
            })
            // Two store.install calls (including concurrent broker threads) before the app exits.
            .step(&format!("run {INSTALLER}"), 8, 0, {
                let back = installer_target.clone();
                move |p| {
                    let handles: Vec<_> = (0..4)
                        .map(|_| {
                            let p = p.clone();
                            let back = back.clone();
                            std::thread::spawn(move || {
                                p.push_handoff(Target::System { target: "confirm".into() }, back).unwrap();
                            })
                        })
                        .collect();
                    for h in handles {
                        h.join().unwrap();
                    }
                    let state = p.read_state();
                    assert_eq!(state.next, Some(Target::System { target: "confirm".into() }));
                    assert_eq!(state.return_to, Some(back.clone()));
                    assert_eq!(state.return_stack, vec![launcher()], "caller must never be pushed onto return_stack");
                }
            })
            .step("--open confirm", 3, 0, {
                let back = installer_target.clone();
                move |p| p.request(back.clone(), None).unwrap()
            })
            // Quitting the resumed app returns straight to the outer launcher, never relaunching itself.
            .step(&format!("run {INSTALLER}"), 6, 0, |p| {
                assert_eq!(p.read_state().return_to, Some(launcher()));
                assert!(p.read_state().return_stack.is_empty());
            })
            .step(&format!("run --launcher-mode {HALL}"), 1, 0, |p| p.stay_home(true))
            .step("--stay-home", 0, 0, |_| {});
        assert_eq!(run(&p, &mut s), 0);
        let _ = fs::remove_dir_all(p.state.parent().unwrap());
    }
}
