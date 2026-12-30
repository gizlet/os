//! Changes a desktop Launcher leaves on the card for the handheld, and what
//! the handheld tells the desktop about itself.
//!
//! While the card is in a computer, Gizlet for macOS or Windows installs apps
//! on it directly, through the same steps and intermediate names as
//! [`Store::install_local`], and writes `<prefix>/device/inbox/` on the data
//! partition for what needs the handheld: packages, named as the
//! Store names release assets (`<id>-<version>-<target>-<tier>.gzl`), offline
//! system updates laid out as a release on gizlet.io (`system-<tag>/`), and
//! `plan.json`, the changes to make, in order. At every boot, once `/data` is
//! mounted, `gizlet inbox apply` (`gizlet-inbox.service`) first finishes an
//! app install or removal cut short, by the computer or here, and deletes,
//! unread, the `inbox-stars` files older versions and desktops left for Home
//! (see [`discard_legacy_stars`]); then it makes the plan's changes, beside
//! the Launcher:
//!
//! - an uninstall removes the app or service as `gizlet uninstall` does, and
//!   every profile keeps its data of it;
//! - an install checks the file's size and SHA-256, then everything
//!   `gizlet install` checks, and replaces what is installed with its ID,
//!   wherever that came from; every profile keeps its saves. A Store package,
//!   one that names its `repo`, `repository_id` and `channel`, is recorded as
//!   installed from it, as a Store install is, over any earlier record.
//!   A `favorite` is accepted and ignored: Home orders itself by recent play
//!   and install time, so nothing is starred;
//! - a system update must verify with the built-in key and is staged as a
//!   downloaded one is, for the next restart.
//!
//! A change for a program in use waits for the next boot (`deferred`). Every
//! other change is recorded in `results.json` as it finishes and its file is
//! deleted, so an apply cut short goes on at the next boot. Once every change
//! is finished, the plan and its files go; entries the plan does not name are
//! deleted at every boot. `<prefix>/device/info.json` says what the handheld
//! is and runs; it is written at every boot and after every change to what
//! is installed.

use crate::apps::{self, Kind, Library, Manifest};
use crate::store::{self, Channel, LocalSource, Store};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// The highest `plan.json` schema this handheld applies; `device/info.json` says so as `inbox`.
pub const SCHEMA: u64 = 3;
const RESULTS_SCHEMA: u64 = 1;
pub const PLAN: &str = "plan.json";
pub const RESULTS: &str = "results.json";
pub const PROGRESS: &str = "progress.json";
const PLAN_LIMIT: u64 = 1 << 20;
const RESULTS_LIMIT: u64 = 4 << 20;
/// The largest package a plan may name: as large as a package may unpack.
const PACKAGE_LIMIT: u64 = 8 << 30;

/// `<prefix>/device/inbox`, which desktop Launchers write.
pub fn dir(prefix: &Path) -> PathBuf {
    prefix.join("device/inbox")
}

/// `<prefix>/device/info.json`, what the handheld is, for desktop Launchers.
pub fn info_path(prefix: &Path) -> PathBuf {
    prefix.join("device/info.json")
}

/// The names of the programs the latest plan changed, which an uninstall takes off the device.
fn names_path(prefix: &Path) -> PathBuf {
    prefix.join("device/store/inbox-names.json")
}

/// What lasts for one boot: the lock an apply holds, which plan this boot applied, and which
/// summary the Launcher has shown. `/run/gizlet-inbox` on Gizlet OS.
pub fn runtime_dir(prefix: &Path) -> PathBuf {
    if cfg!(feature = "gizlet-os") && gizlet_base::paths::is_system_data_root(prefix) {
        PathBuf::from("/run/gizlet-inbox")
    } else {
        prefix.join("device/store/inbox-run")
    }
}

/// `<runtime_dir>/progress.json`, live progress written while `gizlet inbox apply` runs.
pub fn progress_path(prefix: &Path) -> PathBuf {
    runtime_dir(prefix).join(PROGRESS)
}

/// Live phase of the currently executing inbox change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProgressPhase {
    Verifying,
    Unpacking,
    Installing,
    System,
    Other,
}

/// Preview metadata extracted from a pending `.gzl` package in `device/inbox/` so the Launcher
/// can show its real icon, title, color, and live unpacking progress on Home/Services before
/// extraction finishes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingItem {
    pub id: String,
    pub kind: Kind,
    pub name: String,
    #[serde(default)]
    pub names: BTreeMap<String, String>,
    #[serde(default)]
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub requires_local_assets: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_path: Option<PathBuf>,
}

fn is_false(v: &bool) -> bool {
    !*v
}

impl PendingItem {
    pub fn name_for(&self, lang: &str) -> &str {
        let primary = lang.split(['-', '_']).next().unwrap_or(lang);
        self.names
            .get(lang)
            .or_else(|| {
                self.names
                    .iter()
                    .find(|(key, _)| key.split(['-', '_']).next() == Some(primary))
                    .map(|(_, name)| name)
            })
            .map(String::as_str)
            .unwrap_or(&self.name)
    }

    pub fn rgb(&self) -> Option<[u8; 3]> {
        let hex = self.color.as_deref()?.strip_prefix('#')?;
        if hex.len() != 6 || !hex.is_ascii() {
            return None;
        }
        Some([
            u8::from_str_radix(hex.get(0..2)?, 16).ok()?,
            u8::from_str_radix(hex.get(2..4)?, 16).ok()?,
            u8::from_str_radix(hex.get(4..6)?, 16).ok()?,
        ])
    }
}

/// Live apply progress written atomically to `<runtime_dir>/progress.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveProgress {
    pub plan: String,
    pub total: usize,
    pub done: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_kind: Option<Kind>,
    pub phase: ProgressPhase,
    #[serde(default)]
    pub bytes_done: u64,
    #[serde(default)]
    pub bytes_total: u64,
    #[serde(default)]
    pub pending: Vec<PendingItem>,
}

/// Reads `<runtime_dir>/progress.json`, if present and valid.
pub fn read_progress(prefix: &Path) -> Option<LiveProgress> {
    let path = progress_path(prefix);
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > PLAN_LIMIT {
        return None;
    }
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

/// Aggregate byte ceiling for preview icons extracted into `<runtime_dir>/icons`
/// during one inbox apply run so large batches never bloat RAM-backed `/run`.
const MAX_PREVIEW_ICON_TOTAL_BYTES: usize = 8 * 1024 * 1024;

struct LiveTracker {
    path: PathBuf,
    icons_dir: PathBuf,
    progress: LiveProgress,
    last_write: Instant,
}

impl LiveTracker {
    fn new(prefix: &Path, progress: LiveProgress) -> Self {
        let path = progress_path(prefix);
        let icons_dir = runtime_dir(prefix).join("icons");
        let mut tracker = Self {
            path,
            icons_dir,
            progress,
            last_write: Instant::now() - Duration::from_secs(10),
        };
        tracker.flush();
        tracker
    }

    fn flush(&mut self) {
        if let Some(parent) = self.path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(bytes) = serde_json::to_vec(&self.progress) {
            let _ = gizlet_base::write_atomic(&self.path, &bytes);
        }
        self.last_write = Instant::now();
    }

    fn set_stage(&mut self, active_id: Option<String>, active_kind: Option<Kind>, phase: ProgressPhase, done: u64, total: u64) {
        self.progress.active_id = active_id;
        self.progress.active_kind = active_kind;
        self.progress.phase = phase;
        self.progress.bytes_done = done;
        self.progress.bytes_total = total;
        self.flush();
    }

    fn set_bytes_throttled(&mut self, phase: ProgressPhase, done: u64, total: u64) {
        let phase_changed = self.progress.phase != phase;
        self.progress.phase = phase;
        self.progress.bytes_done = done;
        self.progress.bytes_total = total;
        if phase_changed || done >= total || self.last_write.elapsed() >= Duration::from_millis(200) {
            self.flush();
        }
    }

    fn finish_change(&mut self, id: Option<&str>, done: usize) {
        self.progress.done = done;
        if let Some(id) = id {
            for item in self.progress.pending.iter().filter(|item| item.id == id) {
                if let Some(icon) = item.icon_path.as_deref() {
                    let _ = fs::remove_file(icon);
                }
            }
            self.progress.pending.retain(|item| item.id != id);
        }
        self.progress.active_id = None;
        self.progress.active_kind = None;
        self.progress.bytes_done = 0;
        self.progress.bytes_total = 0;
        self.flush();
    }
}

impl Drop for LiveTracker {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_dir_all(&self.icons_dir);
    }
}

/// How a change ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Done,
    /// Not made, and never tried again.
    Rejected,
    /// Tried again at the next boot; the change stays in the plan.
    Deferred,
}

/// Why a change was rejected or deferred.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Code {
    /// The file's size or SHA-256 differs from the plan's, or a file in the package from its `CHECKSUMS`.
    Checksum,
    /// Built for a target this handheld does not run.
    Target,
    /// Needs a tier this handheld is not.
    Tier,
    /// The package holds another ID than the plan says.
    Id,
    /// The ID was installed from another repository, or from a file. No longer reported: an install
    /// replaces what has its ID, wherever it came from. Kept so results written before still read.
    Origin,
    /// A system update's signature does not verify.
    Signature,
    /// The data partition is full.
    Space,
    /// The program is in use.
    Running,
    /// The change cannot be made as written.
    Invalid,
    /// Its file is not in the inbox.
    Missing,
    Failed,
    /// Only in `results.json` from earlier versions, which starred favorites: installed, but
    /// not starred on Home as the plan asked, so done. Kept so those results still read.
    Star,
}

impl Code {
    pub fn word(self) -> &'static str {
        match self {
            Code::Checksum => "checksum",
            Code::Target => "target",
            Code::Tier => "tier",
            Code::Id => "id",
            Code::Origin => "origin",
            Code::Signature => "signature",
            Code::Space => "space",
            Code::Running => "running",
            Code::Invalid => "invalid",
            Code::Missing => "missing",
            Code::Failed => "failed",
            Code::Star => "star",
        }
    }
}

/// One companion `.gzla` asset pack for an inbox [`Install`] (plan schema 2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InboxAsset {
    pub name: String,
    pub mount: String,
    pub size: u64,
    pub sha256: String,
    /// Companion `.gzla` filename directly inside `device/inbox/`, if staged.
    pub file: Option<String>,
    /// Reuse the matching installed asset on the handheld via hard-link verification.
    pub reuse: bool,
}

/// A package to install from the inbox.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Install {
    pub file: String,
    pub id: String,
    pub version: String,
    pub kind: Kind,
    pub size: u64,
    pub sha256: String,
    /// The Store's repository it comes from; none for a `.gzl` file.
    pub source: Option<Source>,
    /// The plan's `favorite`, which earlier versions starred on Home. Accepted, and ignored.
    pub favorite: bool,
    /// Companion Schema 4 `.gzla` asset packs (plan schema 2).
    pub assets: Vec<InboxAsset>,
}

/// Where a Store package comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    pub repo: String,
    pub repository_id: u64,
    pub channel: Channel,
}

/// A single `.gzla` DLC pack to add to an already-installed app (plan schema 3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InboxAssetAdd {
    pub id: String,
    pub name: String,
    pub mount: String,
    pub size: u64,
    pub sha256: String,
    pub file: String,
}

/// One change of a plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Uninstall { id: String, kind: Kind },
    Install(Install),
    /// Adds/replaces one hosted `.gzla` DLC pack on an installed app (plan schema 3).
    AssetAdd(InboxAssetAdd),
    /// Removes one optional hosted DLC pack from an installed app (plan schema 3).
    AssetRemove { id: String, name: String },
    /// A system update in the inbox folder `dir`.
    System { tag: String, dir: String },
    /// A change this handheld cannot read, which is rejected as invalid.
    Invalid { op: String, id: Option<String>, message: String },
}

impl Change {
    pub fn op(&self) -> &str {
        match self {
            Change::Uninstall { .. } => "uninstall",
            Change::Install(_) => "install",
            Change::AssetAdd(_) => "asset_add",
            Change::AssetRemove { .. } => "asset_remove",
            Change::System { .. } => "system",
            Change::Invalid { op, .. } => op,
        }
    }

    pub fn id(&self) -> Option<&str> {
        match self {
            Change::Uninstall { id, .. } => Some(id),
            Change::Install(install) => Some(&install.id),
            Change::AssetAdd(add) => Some(&add.id),
            Change::AssetRemove { id, .. } => Some(id),
            Change::System { .. } => None,
            Change::Invalid { id, .. } => id.as_deref(),
        }
    }

    pub fn asset_name(&self) -> Option<&str> {
        match self {
            Change::AssetAdd(add) => Some(&add.name),
            Change::AssetRemove { name, .. } => Some(name),
            _ => None,
        }
    }

    /// The primary inbox entry it needs: a package, a `.gzla` pack, or a system update's folder.
    pub fn entry(&self) -> Option<&str> {
        match self {
            Change::Install(install) => Some(&install.file),
            Change::AssetAdd(add) => Some(&add.file),
            Change::System { dir, .. } => Some(dir),
            _ => None,
        }
    }

    /// Every inbox entry this change needs: its `.gzl`, any staged `.gzla` packs, or its system update folder.
    pub fn entries(&self) -> Vec<&str> {
        match self {
            Change::Install(install) => {
                let mut out = Vec::with_capacity(1 + install.assets.len());
                out.push(install.file.as_str());
                for asset in &install.assets {
                    if let Some(file) = asset.file.as_deref() {
                        out.push(file);
                    }
                }
                out
            }
            Change::AssetAdd(add) => vec![add.file.as_str()],
            Change::System { dir, .. } => vec![dir.as_str()],
            _ => Vec::new(),
        }
    }

    fn outcome(&self, status: Status, code: Option<Code>, message: Option<String>) -> Outcome {
        let (version, tag) = match self {
            Change::Install(install) => (Some(install.version.clone()), None),
            Change::System { tag, .. } => (None, Some(tag.clone())),
            _ => (None, None),
        };
        Outcome {
            op: self.op().into(),
            id: self.id().map(str::to_owned),
            asset: self.asset_name().map(str::to_owned),
            version,
            tag,
            status,
            code,
            message,
            at: now(),
        }
    }

    /// Whether `outcome` was recorded for this change.
    fn matches(&self, outcome: &Outcome) -> bool {
        let tag = match self {
            Change::System { tag, .. } => Some(tag.as_str()),
            _ => None,
        };
        outcome.op == self.op()
            && outcome.id.as_deref() == self.id()
            && outcome.asset.as_deref() == self.asset_name()
            && outcome.tag.as_deref() == tag
    }
}

/// `plan.json`: the changes a desktop Launcher asks for, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub id: String,
    /// The desktop Launcher that wrote it, such as `Gizlet for macOS 0.2.0`.
    pub from: String,
    pub created: Option<String>,
    pub changes: Vec<Change>,
}

/// What the inbox holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pending {
    Nothing,
    Plan(Plan),
    /// A plan for a newer Gizlet OS, left as it is.
    Newer { id: String, schema: u64 },
    /// A `plan.json` that cannot be read, which is deleted with everything else.
    Unreadable(String),
}

/// `results.json`: how the changes of the latest plan ended, one entry for each change applied,
/// in the plan's order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Results {
    pub schema: u64,
    pub plan: String,
    pub from: String,
    pub started: String,
    /// When the last change finished; null while changes remain.
    pub finished: Option<String>,
    pub results: Vec<Outcome>,
}

impl Results {
    fn new(plan: &Plan) -> Results {
        Results { schema: RESULTS_SCHEMA, plan: plan.id.clone(), from: plan.from.clone(), started: now(), finished: None, results: Vec::new() }
    }

    pub fn count(&self, status: Status) -> usize {
        self.results.iter().filter(|outcome| outcome.status == status).count()
    }

    /// Installs that earlier versions recorded as done but not starred on Home ([`Code::Star`]);
    /// none in results this version writes.
    pub fn unstarred(&self) -> usize {
        self.results.iter().filter(|outcome| outcome.status == Status::Done && outcome.code == Some(Code::Star)).count()
    }
}

/// How one change ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    pub op: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    pub status: Status,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<Code>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    pub at: String,
}

impl Outcome {
    /// One line for the shell: `install io.gizlet.live 0.9.1: done`.
    pub fn line(&self) -> String {
        let what = [
            Some(self.op.as_str()),
            self.id.as_deref(),
            self.asset.as_deref(),
            self.version.as_deref(),
            self.tag.as_deref(),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ");
        let status = match self.status {
            Status::Done => "done",
            Status::Rejected => "rejected",
            Status::Deferred => "deferred to the next boot",
        };
        let code = self.code.map(|code| format!(" ({})", code.word())).unwrap_or_default();
        let message = self.message.as_deref().map(|message| format!(": {message}")).unwrap_or_default();
        format!("{what}: {status}{code}{message}")
    }
}

/// Why a change was not made, or not wholly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub status: Status,
    pub code: Code,
    pub message: String,
}

impl Failure {
    pub fn rejected(code: Code, message: impl Into<String>) -> Failure {
        Failure { status: Status::Rejected, code, message: message.into() }
    }

    pub fn deferred(code: Code, message: impl Into<String>) -> Failure {
        Failure { status: Status::Deferred, code, message: message.into() }
    }
}

/// What staging a system update did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Staged {
    /// Staged; it takes effect at the next restart.
    Staged,
    /// That release, or a newer one, already runs; says so.
    Current(String),
}

/// Stages system updates from the inbox; the device's is [`OtaUpdates`].
pub trait SystemUpdates {
    /// Stages the release `tag`, laid out in `dir` as on gizlet.io, for the next restart.
    fn stage(&self, dir: &Path, tag: &str) -> Result<Staged, Failure>;
}

/// System updates staged as downloaded ones are ([`crate::ota::stage_local`]).
pub struct OtaUpdates;

impl SystemUpdates for OtaUpdates {
    fn stage(&self, dir: &Path, tag: &str) -> Result<Staged, Failure> {
        use crate::ota::{LocalFailure, LocalStaged};
        match crate::ota::stage_local(dir, tag) {
            Ok(LocalStaged::Staged) => Ok(Staged::Staged),
            Ok(LocalStaged::Current(message)) => Ok(Staged::Current(message)),
            Err((kind, message)) => Err(match kind {
                LocalFailure::Signature => Failure::rejected(Code::Signature, message),
                LocalFailure::Invalid => Failure::rejected(Code::Invalid, message),
                LocalFailure::Checksum => Failure::rejected(Code::Checksum, message),
                LocalFailure::Space => Failure::rejected(Code::Space, message),
                // Another update is staged for the next restart: this one follows at the boot after.
                LocalFailure::Busy => Failure::deferred(Code::Failed, message),
                LocalFailure::Failed => Failure::rejected(Code::Failed, message),
            }),
        }
    }
}

/// What an apply did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    /// The plan applied, if there was one this handheld reads.
    pub plan: Option<String>,
    pub done: usize,
    pub rejected: usize,
    pub deferred: usize,
    /// Changes finished by an earlier apply.
    pub earlier: usize,
    /// The plan was for a newer Gizlet OS and stays as it is.
    pub newer: Option<u64>,
    /// Every change of the plan has finished, and the plan is gone.
    pub finished: bool,
}

/// Reads `plan.json` in the inbox `dir`.
pub fn read_plan(dir: &Path) -> Pending {
    let path = dir.join(PLAN);
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Pending::Nothing,
        Err(e) => return Pending::Unreadable(format!("{PLAN}: {e}")),
        Ok(meta) if !meta.is_file() => return Pending::Unreadable(format!("{PLAN} is not a file")),
        Ok(meta) if meta.len() > PLAN_LIMIT => return Pending::Unreadable(format!("{PLAN} is larger than 1 MiB")),
        Ok(_) => {}
    }
    match fs::read(&path) {
        Ok(bytes) => parse_plan(&bytes),
        Err(e) => Pending::Unreadable(format!("{PLAN}: {e}")),
    }
}

/// Reads a plan. Each change is read on its own: one this handheld cannot read is rejected
/// when its turn comes, and the others are made.
pub fn parse_plan(bytes: &[u8]) -> Pending {
    let value: Value = match serde_json::from_slice(bytes) {
        Ok(value) => value,
        Err(e) => return Pending::Unreadable(format!("{PLAN}: {e}")),
    };
    let Some(object) = value.as_object() else {
        return Pending::Unreadable(format!("{PLAN} is not a JSON object"));
    };
    let Some(schema) = object.get("schema").and_then(Value::as_u64) else {
        return Pending::Unreadable(format!("{PLAN} has no schema"));
    };
    let Some(id) = text(object, "id").filter(|id| valid_plan_id(id)) else {
        return Pending::Unreadable(format!("{PLAN} has no valid id"));
    };
    if schema > SCHEMA {
        return Pending::Newer { id: id.into(), schema };
    }
    if schema < 1 {
        return Pending::Unreadable(format!("{PLAN} has schema {schema}"));
    }
    let Some(changes) = object.get("changes").and_then(Value::as_array) else {
        return Pending::Unreadable(format!("{PLAN} has no changes"));
    };
    Pending::Plan(Plan {
        id: id.into(),
        from: text(object, "from").unwrap_or_default().into(),
        created: text(object, "created").map(str::to_owned),
        changes: changes.iter().map(|change| parse_change(change, schema)).collect(),
    })
}

fn text<'a>(object: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    object.get(key).and_then(Value::as_str)
}

/// A plan's ID: `YYYYMMDDTHHMMSSZ-` and four hexadecimal digits from the desktop Launchers,
/// though any short printable name will do.
fn valid_plan_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
}

/// A name directly in the inbox: no path, nothing hidden.
fn plain_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 255 && !name.starts_with('.') && !name.contains(['/', '\\', '\0'])
}

fn is_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn parse_kind(object: &Map<String, Value>) -> Result<Kind, String> {
    match text(object, "kind") {
        Some("app") => Ok(Kind::App),
        Some("service") => Ok(Kind::Service),
        Some("runtime") => Ok(Kind::Runtime),
        Some(kind) => Err(format!("unknown kind {kind:?}")),
        None => Err("the change names no kind".into()),
    }
}

fn parse_change(value: &Value, plan_schema: u64) -> Change {
    let Some(object) = value.as_object() else {
        return Change::Invalid { op: String::new(), id: None, message: "a change is not a JSON object".into() };
    };
    let op = text(object, "op").or_else(|| text(object, "action")).unwrap_or_default();
    let id = text(object, "id").map(str::to_owned);
    let parsed = match op {
        "uninstall" => parse_uninstall(object),
        "install" => parse_install(object, plan_schema),
        "asset_add" => parse_asset_add(object, plan_schema),
        "asset_remove" => parse_asset_remove(object, plan_schema),
        "system" => parse_system(object),
        "" => Err("the change names no op".into()),
        other => Err(format!("this Gizlet OS cannot {other:?}")),
    };
    parsed.unwrap_or_else(|message| Change::Invalid { op: op.into(), id, message })
}

fn parse_id(object: &Map<String, Value>) -> Result<String, String> {
    match text(object, "id") {
        Some(id) if gizlet_base::names::is_valid_id(id) => Ok(id.into()),
        Some(id) => Err(format!("{id:?} is not an app ID")),
        None => Err("the change names no id".into()),
    }
}

fn parse_uninstall(object: &Map<String, Value>) -> Result<Change, String> {
    Ok(Change::Uninstall { id: parse_id(object)?, kind: parse_kind(object)? })
}

fn parse_install(object: &Map<String, Value>, plan_schema: u64) -> Result<Change, String> {
    let id = parse_id(object)?;
    let kind = parse_kind(object)?;
    let file = text(object, "file").ok_or("the change names no file")?;
    if !plain_name(file) || !file.ends_with(".gzl") {
        return Err(format!("{file:?} is not a package's name in the inbox"));
    }
    let version = text(object, "version").filter(|v| !v.trim().is_empty() && v.len() <= 128).ok_or("the change names no version")?;
    let size = object.get("size").and_then(Value::as_u64).filter(|&size| (1..=PACKAGE_LIMIT).contains(&size)).ok_or("the change has no valid size")?;
    let sha256 = text(object, "sha256").filter(|sum| is_sha256(sum)).ok_or("the change has no valid sha256")?;
    let favorite = match object.get("favorite") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(favorite)) => *favorite,
        Some(_) => return Err("favorite is not true or false".into()),
    };
    let present = ["repo", "repository_id", "channel"].map(|key| object.get(key).is_some_and(|v| !v.is_null()));
    let source = match present {
        [false, false, false] => None,
        [true, true, true] => {
            let repo = text(object, "repo").filter(|repo| store::is_repo(repo)).ok_or("repo is not a GitHub repository or a hosted gizlet")?;
            let repository_id = object.get("repository_id").and_then(Value::as_u64).ok_or("repository_id is not a number")?;
            let channel = text(object, "channel").and_then(Channel::parse).ok_or("channel is not stable or dev")?;
            Some(Source { repo: repo.into(), repository_id, channel })
        }
        _ => return Err("repo, repository_id and channel come together".into()),
    };
    let assets = parse_install_assets(object, kind, plan_schema)?;
    Ok(Change::Install(Install { file: file.into(), id, version: version.into(), kind, size, sha256: sha256.into(), source, favorite, assets }))
}

fn parse_install_assets(object: &Map<String, Value>, kind: Kind, plan_schema: u64) -> Result<Vec<InboxAsset>, String> {
    let raw = match object.get("assets") {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(arr)) => arr,
        Some(_) => return Err("assets must be an array".into()),
    };
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    if plan_schema < 2 {
        return Err("install assets require plan schema 2".into());
    }
    if kind == Kind::Runtime {
        return Err("runtime packages cannot declare assets".into());
    }
    if raw.len() > apps::MAX_ASSETS {
        return Err(format!("install may list at most {} assets", apps::MAX_ASSETS));
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::with_capacity(raw.len());
    for item in raw {
        let Some(obj) = item.as_object() else {
            return Err("each install asset must be a JSON object".into());
        };
        let Some(name) = text(obj, "name").filter(|n| apps::is_valid_asset_name(n)) else {
            return Err("install asset has no valid name".into());
        };
        if !seen.insert(name) {
            return Err(format!("install lists asset {name:?} twice"));
        }
        let mount = match obj.get("mount") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(m)) if apps::is_valid_asset_mount(m) => m.clone(),
            _ => return Err(format!("asset {name:?} has an invalid mount")),
        };
        let size = obj
            .get("size")
            .and_then(Value::as_u64)
            .filter(|&s| (1..=apps::MAX_ASSET_PACK_BYTES).contains(&s))
            .ok_or_else(|| format!("asset {name:?} has no valid size"))?;
        let sha256 = text(obj, "sha256")
            .filter(|sum| is_sha256(sum))
            .ok_or_else(|| format!("asset {name:?} has no valid sha256"))?;
        let reuse = match obj.get("reuse") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err(format!("asset {name:?}: reuse is not true or false")),
        };
        let file = match obj.get("file") {
            None | Some(Value::Null) => None,
            Some(Value::String(f)) if plain_name(f) && f.ends_with(".gzla") => Some(f.clone()),
            Some(Value::String(f)) => return Err(format!("{f:?} is not an asset pack's name in the inbox")),
            Some(_) => return Err(format!("asset {name:?}: file is not a string")),
        };
        if !reuse && file.is_none() {
            return Err(format!("asset {name:?} requires file unless reuse is true"));
        }
        out.push(InboxAsset {
            name: name.into(),
            mount,
            size,
            sha256: sha256.into(),
            file,
            reuse,
        });
    }
    Ok(out)
}

fn parse_asset_add(object: &Map<String, Value>, plan_schema: u64) -> Result<Change, String> {
    if plan_schema < 3 {
        return Err("asset_add requires plan schema 3".into());
    }
    let id = parse_id(object)?;
    // Support both flat fields (`name`, `mount`, `size`, `sha256`, `file`) and nested `"asset": { ... }`
    // matching card-tool v0.6.0 (`plan.json` schema 3).
    let asset_obj = match object.get("asset") {
        Some(Value::Object(m)) => m,
        Some(_) => return Err("asset must be a JSON object".into()),
        None => object,
    };
    let Some(name) = text(asset_obj, "name").filter(|n| apps::is_valid_asset_name(n)) else {
        return Err("asset_add has no valid asset name".into());
    };
    let mount = match asset_obj.get("mount").or_else(|| object.get("mount")) {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(m)) if apps::is_valid_asset_mount(m) => m.clone(),
        _ => return Err(format!("asset {name:?} has an invalid mount")),
    };
    let size = asset_obj
        .get("size")
        .or_else(|| object.get("size"))
        .and_then(Value::as_u64)
        .filter(|&s| (1..=apps::MAX_ASSET_PACK_BYTES).contains(&s))
        .ok_or_else(|| format!("asset {name:?} has no valid size"))?;
    let sha256 = text(asset_obj, "sha256")
        .or_else(|| text(object, "sha256"))
        .filter(|sum| is_sha256(sum))
        .ok_or_else(|| format!("asset {name:?} has no valid sha256"))?;
    let file = text(asset_obj, "file")
        .or_else(|| text(object, "file"))
        .ok_or_else(|| format!("asset {name:?} names no file"))?;
    if !plain_name(file) || !file.ends_with(".gzla") {
        return Err(format!("{file:?} is not an asset pack's name in the inbox"));
    }
    Ok(Change::AssetAdd(InboxAssetAdd {
        id,
        name: name.into(),
        mount,
        size,
        sha256: sha256.into(),
        file: file.into(),
    }))
}

fn parse_asset_remove(object: &Map<String, Value>, plan_schema: u64) -> Result<Change, String> {
    if plan_schema < 3 {
        return Err("asset_remove requires plan schema 3".into());
    }
    let id = parse_id(object)?;
    let name = text(object, "name")
        .or_else(|| text(object, "asset"))
        .or_else(|| object.get("asset").and_then(Value::as_object).and_then(|o| text(o, "name")))
        .filter(|n| apps::is_valid_asset_name(n))
        .ok_or("asset_remove has no valid asset name")?;
    Ok(Change::AssetRemove { id, name: name.into() })
}

fn parse_system(object: &Map<String, Value>) -> Result<Change, String> {
    let tag = text(object, "tag").filter(|tag| crate::ota::is_release_tag(tag)).ok_or("the change has no valid release tag")?;
    let dir = text(object, "dir").ok_or("the change names no dir")?;
    if !plain_name(dir) || !dir.starts_with("system-") {
        return Err(format!("{dir:?} is not a system update's folder in the inbox"));
    }
    Ok(Change::System { tag: tag.into(), dir: dir.into() })
}

/// The latest results in the inbox `dir`, if they can be read.
pub fn read_results(dir: &Path) -> Option<Results> {
    let path = dir.join(RESULTS);
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > RESULTS_LIMIT {
        return None;
    }
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn write_results(dir: &Path, results: &Results) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(results).map_err(|e| e.to_string())?;
    write_private(&dir.join(RESULTS), &bytes).map_err(|e| format!("{RESULTS}: {e}"))
}

/// Writes `path` through a temporary file, readable by its owner only, as the inbox's files are.
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    gizlet_base::write_atomic(path, bytes)?;
    set_mode(path, 0o600)
}

fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
    Ok(())
}

/// The programs' names, for showing changes after an uninstall took a program's manifest away.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Name {
    pub name: String,
    #[serde(default)]
    pub names: BTreeMap<String, String>,
}

impl Name {
    /// The name in `lang`, else the default one.
    pub fn for_lang(&self, lang: &str) -> &str {
        let primary = lang.split(['-', '_']).next().unwrap_or(lang);
        self.names.get(lang)
            .or_else(|| self.names.iter().find(|(key, _)| key.split(['-', '_']).next() == Some(primary)).map(|(_, name)| name))
            .unwrap_or(&self.name)
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Names {
    plan: String,
    names: BTreeMap<String, Name>,
}

fn read_names(prefix: &Path) -> Names {
    fs::read(names_path(prefix)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

/// Holds the apply lock until dropped, waiting for another apply.
fn lock(prefix: &Path) -> Result<File, String> {
    let dir = runtime_dir(prefix);
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join("lock");
    let file = File::options().create(true).truncate(false).write(true).open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    file.lock().map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(file)
}

/// Whether an apply runs now.
pub fn applying(prefix: &Path) -> bool {
    let Ok(file) = File::open(runtime_dir(prefix).join("lock")) else { return false };
    matches!(file.try_lock_shared(), Err(fs::TryLockError::WouldBlock))
}

/// The plan this boot applied, if any.
pub fn applied_this_boot(prefix: &Path) -> Option<String> {
    read_line(&runtime_dir(prefix).join("applied"))
}

/// The plan whose summary the Launcher has shown.
pub fn summary_seen(prefix: &Path) -> Option<String> {
    read_line(&runtime_dir(prefix).join("seen"))
}

/// Records that the Launcher has shown the summary of `plan`.
pub fn mark_summary_seen(prefix: &Path, plan: &str) -> io::Result<()> {
    let dir = runtime_dir(prefix);
    fs::create_dir_all(&dir)?;
    gizlet_base::write_atomic(&dir.join("seen"), format!("{plan}\n").as_bytes())
}

fn read_line(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let line = text.trim();
    (!line.is_empty()).then(|| line.to_owned())
}

/// Deletes every entry of the inbox `dir` but `plan.json`, `results.json` and `keep`.
fn clean(dir: &Path, keep: &[&str]) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name == PLAN || name == RESULTS || keep.contains(&name.as_ref()) {
            continue;
        }
        remove_entry(&entry.path());
    }
}

/// Deletes a file, link or folder, never following a link.
fn remove_entry(path: &Path) {
    let result = match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(_) => return,
    };
    if let Err(e) = result {
        eprintln!("gizlet inbox: cannot delete {}: {e}", path.display());
    }
}

/// Makes the changes the inbox of `library`'s data root asks for, as the module describes,
/// calling `report` as each finishes. Another apply running at the same time is waited for.
pub fn apply(library: &Library, system: &dyn SystemUpdates, report: &mut dyn FnMut(&Outcome)) -> Result<Applied, String> {
    let prefix = library.prefix().to_path_buf();
    let dir = dir(&prefix);
    let _lock = lock(&prefix)?;
    settle(library);
    crate::storage_v2::ensure_tf1_apps_readme(library);
    let profile = gizlet_base::profiles::Profiles::new(prefix.clone()).current_dir().ok();
    discard_legacy_stars(&prefix, profile.as_deref());
    if !fs::symlink_metadata(&dir).is_ok_and(|meta| meta.is_dir()) {
        return Ok(Applied::default());
    }
    match read_plan(&dir) {
        Pending::Nothing => {
            // What a write cut short left, and what a finished plan's deletion did not get to.
            clean(&dir, &[]);
            Ok(Applied::default())
        }
        Pending::Newer { schema, .. } => Ok(Applied { newer: Some(schema), ..Applied::default() }),
        Pending::Unreadable(problem) => {
            eprintln!("gizlet inbox: {problem}; the inbox is emptied");
            remove_entry(&dir.join(PLAN));
            clean(&dir, &[]);
            Ok(Applied::default())
        }
        Pending::Plan(plan) => Applier { library, store: Store::new(library), prefix, dir, system }.run(&plan, report),
    }
}

/// Finishes what an install, update or removal cut short left, as every `gizlet` command that
/// changes apps does first: the apps' folders (`Library::recover`), then where a Store install
/// came from (`device/store/pending.json`). A desktop Launcher installs apps on the card in a
/// computer through the same steps, so a write it could not finish is settled at the first boot,
/// before anything else reads what is installed. Another command holding the library lock then
/// (the Launcher beside it, scanning or installing) recovers the apps' folders itself; the
/// Store's recovery reads the installed app under that lock, so it waits for that command and
/// settles `pending.json` at this boot all the same, once the folders are.
fn settle(library: &Library) {
    library.recover_if_free();
    if let Err(e) = Store::new(library).settle(library) {
        eprintln!("gizlet inbox: cannot finish an install cut short: {e}");
    }
}

struct Applier<'a> {
    library: &'a Library,
    store: Store,
    prefix: PathBuf,
    dir: PathBuf,
    system: &'a dyn SystemUpdates,
}

impl Applier<'_> {
    fn run(&self, plan: &Plan, report: &mut dyn FnMut(&Outcome)) -> Result<Applied, String> {
        let mut applied = Applied { plan: Some(plan.id.clone()), ..Applied::default() };
        // The same plan goes on where an earlier apply stopped; any other starts afresh.
        let mut results = read_results(&self.dir)
            .filter(|results| results.plan == plan.id && results.results.len() <= plan.changes.len())
            .filter(|results| plan.changes.iter().zip(&results.results).all(|(change, outcome)| change.matches(outcome)))
            .unwrap_or_else(|| Results::new(plan));
        let pending: Vec<&str> = plan.changes.iter().enumerate()
            .filter(|(i, _)| results.results.get(*i).is_none_or(|outcome| outcome.status == Status::Deferred))
            .flat_map(|(_, change)| change.entries())
            .collect();
        clean(&self.dir, &pending);
        let boot = runtime_dir(&self.prefix);
        if let Err(e) = fs::create_dir_all(&boot).and_then(|()| gizlet_base::write_atomic(&boot.join("applied"), format!("{}\n", plan.id).as_bytes())) {
            eprintln!("gizlet inbox: {}: {e}", boot.display());
        }
        let mut names = read_names(&self.prefix);
        if names.plan != plan.id {
            names = Names { plan: plan.id.clone(), names: BTreeMap::new() };
        }
        // Set when an earlier apply finished every change but did not get to delete the plan.
        let finished = results.finished.take();
        write_results(&self.dir, &results)?;
        let initial_done = results.results.iter().filter(|o| o.status != Status::Deferred).count();
        let pending_items = self.collect_pending_items(plan, &results, &boot);
        let mut tracker = LiveTracker::new(
            &self.prefix,
            LiveProgress {
                plan: plan.id.clone(),
                total: plan.changes.len(),
                done: initial_done,
                active_id: None,
                active_kind: None,
                phase: ProgressPhase::Other,
                bytes_done: 0,
                bytes_total: 0,
                pending: pending_items,
            },
        );
        for (i, change) in plan.changes.iter().enumerate() {
            if results.results.get(i).is_some_and(|outcome| outcome.status != Status::Deferred) {
                applied.earlier += 1;
                continue;
            }
            let (active_kind, phase) = match change {
                Change::Install(inst) => (Some(inst.kind), ProgressPhase::Verifying),
                Change::Uninstall { kind, .. } => (Some(*kind), ProgressPhase::Other),
                Change::AssetAdd(_) => (Some(Kind::App), ProgressPhase::Verifying),
                Change::AssetRemove { .. } => (Some(Kind::App), ProgressPhase::Other),
                Change::System { .. } => (None, ProgressPhase::System),
                Change::Invalid { .. } => (None, ProgressPhase::Other),
            };
            tracker.set_stage(change.id().map(str::to_owned), active_kind, phase, 0, 0);
            let outcome = match self.make(change, &mut names, &mut tracker) {
                Ok(message) => change.outcome(Status::Done, None, message),
                Err(failure) => change.outcome(failure.status, Some(failure.code), Some(failure.message)),
            };
            match outcome.status {
                Status::Done => applied.done += 1,
                Status::Rejected => applied.rejected += 1,
                Status::Deferred => applied.deferred += 1,
            }
            report(&outcome);
            let status = outcome.status;
            if i < results.results.len() {
                results.results[i] = outcome;
            } else {
                results.results.push(outcome);
            }
            write_results(&self.dir, &results)?;
            let completed = results.results.iter().filter(|o| o.status != Status::Deferred).count();
            tracker.finish_change(change.id(), completed);
            if status != Status::Deferred {
                for entry in change.entries() {
                    let still_needed = plan.changes.iter().enumerate().any(|(j, other)| {
                        j != i
                            && results.results.get(j).is_none_or(|outcome| outcome.status == Status::Deferred)
                            && other.entries().contains(&entry)
                    });
                    if !still_needed {
                        remove_entry(&self.dir.join(entry));
                    }
                }
            }
        }
        drop(tracker);
        if results.count(Status::Deferred) == 0 {
            results.finished = Some(finished.unwrap_or_else(now));
            write_results(&self.dir, &results)?;
            remove_entry(&self.dir.join(PLAN));
            clean(&self.dir, &[]);
            applied.finished = true;
        }
        Ok(applied)
    }

    fn collect_pending_items(&self, plan: &Plan, results: &Results, boot: &Path) -> Vec<PendingItem> {
        let icon_dir = boot.join("icons");
        let _ = fs::remove_dir_all(&icon_dir);
        let mut preview_bytes: usize = 0;
        let mut items = Vec::new();
        for (i, change) in plan.changes.iter().enumerate() {
            if results.results.get(i).is_some_and(|o| o.status != Status::Deferred) {
                continue;
            }
            let Change::Install(install) = change else { continue };
            let path = self.dir.join(&install.file);
            // Validate regular-file metadata before opening so a FIFO or symlink-to-FIFO
            // named in the plan cannot block `File::open` indefinitely while holding the lock.
            let is_regular = fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_file());
            let item = match is_regular.then(|| apps::package_manifest_and_icon(&path)).and_then(Result::ok) {
                Some((manifest, icon_bytes)) => {
                    let icon_path = icon_bytes.and_then(|bytes| {
                        let next_total = preview_bytes.checked_add(bytes.len())?;
                        if next_total > MAX_PREVIEW_ICON_TOTAL_BYTES {
                            return None;
                        }
                        let _ = fs::create_dir_all(&icon_dir);
                        let dst = icon_dir.join(format!("{}.png", install.id));
                        gizlet_base::write_atomic(&dst, &bytes).ok().map(|()| {
                            preview_bytes = next_total;
                            dst
                        })
                    });
                    let requires_local_assets = manifest.requires_local_assets();
                    PendingItem {
                        id: install.id.clone(),
                        kind: install.kind,
                        name: manifest.name,
                        names: manifest.names,
                        version: install.version.clone(),
                        color: manifest.color,
                        platform: manifest.platform,
                        category: manifest.category,
                        tags: manifest.tags,
                        requires_local_assets,
                        icon_path,
                    }
                }
                None => PendingItem {
                    id: install.id.clone(),
                    kind: install.kind,
                    name: install.id.clone(),
                    names: BTreeMap::new(),
                    version: install.version.clone(),
                    color: None,
                    platform: None,
                    category: None,
                    tags: Vec::new(),
                    requires_local_assets: false,
                    icon_path: None,
                },
            };
            items.push(item);
        }
        items
    }

    /// Makes one change: Ok with a note, or why not.
    fn make(&self, change: &Change, names: &mut Names, tracker: &mut LiveTracker) -> Result<Option<String>, Failure> {
        match change {
            Change::Invalid { message, .. } => Err(Failure::rejected(Code::Invalid, message.clone())),
            Change::Uninstall { id, kind } => self.uninstall(id, *kind, names),
            Change::Install(install) => self.install(install, names, tracker),
            Change::AssetAdd(add) => self.asset_add(add, names),
            Change::AssetRemove { id, name } => self.asset_remove(id, name, names),
            Change::System { tag, dir } => self.system(tag, dir),
        }
    }

    fn remember(&self, names: &mut Names, manifest: &Manifest) {
        names.names.insert(manifest.id.clone(), Name { name: manifest.name.clone(), names: manifest.names.clone() });
        if let Ok(bytes) = serde_json::to_vec_pretty(names) {
            if let Err(e) = gizlet_base::write_atomic(&names_path(&self.prefix), &bytes) {
                eprintln!("gizlet inbox: {}: {e}", names_path(&self.prefix).display());
            }
        }
    }

    fn uninstall(&self, id: &str, kind: Kind, names: &mut Names) -> Result<Option<String>, Failure> {
        let installed = self.library.get(id);
        let present = self.library.apps_dir().join(id).exists() || self.library.services_dir().join(id).exists();
        if installed.is_err() && !present {
            return Ok(Some(format!("{id} is not installed")));
        }
        if let Ok(app) = &installed {
            if app.manifest.kind() != kind {
                return Err(Failure::rejected(Code::Invalid, format!("{id} is installed as {}", apps::kind_word(app.manifest.kind()))));
            }
            self.remember(names, &app.manifest);
        }
        if self.library.in_use(id) {
            return Err(Failure::deferred(Code::Running, format!("{id} is in use")));
        }
        self.store.uninstall(self.library, id).map_err(|e| classify(&e))?;
        Ok(None)
    }

    fn install(&self, install: &Install, names: &mut Names, tracker: &mut LiveTracker) -> Result<Option<String>, Failure> {
        let id = install.id.as_str();
        let path = self.dir.join(&install.file);
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(Failure::rejected(Code::Missing, format!("{} is not in the inbox", install.file))),
            Err(e) => return Err(Failure::rejected(Code::Failed, format!("{}: {e}", install.file))),
        };
        if !meta.is_file() {
            return Err(Failure::rejected(Code::Invalid, format!("{} is not a file", install.file)));
        }
        if meta.len() != install.size {
            return Err(Failure::rejected(Code::Checksum, format!("{} has {} bytes, not {}", install.file, meta.len(), install.size)));
        }
        let verify_total = install.size.max(1);
        match sha256_file_with_progress(&path, |done| {
            let scaled = (u128::from(done.min(verify_total)) * 200 / u128::from(verify_total)) as u64;
            tracker.set_bytes_throttled(ProgressPhase::Verifying, scaled, 1000);
        }) {
            Ok(sum) if sum == install.sha256 => {}
            Ok(_) => return Err(Failure::rejected(Code::Checksum, format!("{} does not match its SHA-256", install.file))),
            Err(e) => return Err(Failure::rejected(Code::Failed, format!("{}: {e}", install.file))),
        }
        let manifest = apps::package_manifest(&path).map_err(|e| Failure::rejected(Code::Invalid, e))?;
        self.remember(names, &manifest);
        if manifest.id != id {
            return Err(Failure::rejected(Code::Id, format!("the package holds {}, not {id}", manifest.id)));
        }
        if manifest.kind() != install.kind {
            return Err(Failure::rejected(Code::Invalid, format!("{id} is packaged as {}", apps::kind_word(manifest.kind()))));
        }
        if manifest.version != install.version {
            return Err(Failure::rejected(Code::Invalid, format!("the package holds {id} {}, not {}", manifest.version, install.version)));
        }
        let device = apps::device_target();
        if !apps::runs_here(&manifest.target, &device) {
            return Err(Failure::rejected(Code::Target, format!("{id} is built for {}; this device runs {device}", manifest.target)));
        }
        let tier = apps::device_tier();
        if manifest.tier == "full" && tier != "full" {
            return Err(Failure::rejected(Code::Tier, format!("{id} needs a full-tier device; this one is {tier}")));
        }
        if let Ok(installed) = self.library.get(id) {
            if installed.manifest.kind() != install.kind {
                return Err(Failure::rejected(Code::Invalid, format!("{id} is installed as {}", apps::kind_word(installed.manifest.kind()))));
            }
        }
        if self.library.in_use(id) {
            return Err(Failure::deferred(Code::Running, format!("{id} is in use")));
        }
        let mounted_volumes = if manifest.schema() >= 5 && !manifest.assets.is_empty() {
            crate::local_assets::MountedVolumes::detect()
        } else {
            crate::local_assets::MountedVolumes::default()
        };
        let mut bypass_inputs: Vec<apps::AssetInput> = Vec::new();
        if manifest.schema() == 4 {
            if install.assets.len() != manifest.assets.len() {
                return Err(Failure::rejected(
                    Code::Invalid,
                    format!("{id} declares {} assets, but the plan lists {}", manifest.assets.len(), install.assets.len()),
                ));
            }
            for declared in &manifest.assets {
                let Some(planned) = install.assets.iter().find(|a| a.name == declared.name) else {
                    return Err(Failure::rejected(
                        Code::Invalid,
                        format!("plan is missing asset {:?} declared by manifest.json", declared.name),
                    ));
                };
                if declared.mount != planned.mount
                    || declared.size != Some(planned.size)
                    || declared.sha256.as_deref() != Some(planned.sha256.as_str())
                {
                    return Err(Failure::rejected(
                        Code::Invalid,
                        format!("plan asset {:?} does not match manifest.json", planned.name),
                    ));
                }
            }
        } else if manifest.schema() == 5 {
            for planned in &install.assets {
                let Some(declared) = manifest.assets.iter().find(|a| a.name == planned.name) else {
                    return Err(Failure::rejected(
                        Code::Invalid,
                        format!("plan lists unknown asset {:?} for {id}", planned.name),
                    ));
                };
                if !declared.download {
                    return Err(Failure::rejected(
                        Code::Invalid,
                        format!("plan lists local-only asset {:?} for {id}", planned.name),
                    ));
                }
                if declared.mount != planned.mount
                    || declared.size != Some(planned.size)
                    || declared.sha256.as_deref() != Some(planned.sha256.as_str())
                {
                    return Err(Failure::rejected(
                        Code::Invalid,
                        format!("plan asset {:?} does not match manifest.json", planned.name),
                    ));
                }
            }
            for declared in &manifest.assets {
                if !declared.download || !declared.required {
                    continue;
                }
                if install.assets.iter().any(|a| a.name == declared.name) {
                    continue;
                }
                if crate::local_assets::has_ready_local_source(&self.prefix, id, declared, &mounted_volumes) {
                    if let (Some(sz), Some(sum)) = (declared.size, declared.sha256.as_ref()) {
                        bypass_inputs.push(apps::AssetInput {
                            name: declared.name.clone(),
                            mount: declared.mount.clone(),
                            size: sz,
                            sha256: sum.clone(),
                            source: apps::AssetSource::LocalBypass,
                        });
                        continue;
                    }
                }
                return Err(Failure::rejected(
                    Code::Invalid,
                    format!("plan is missing required asset {:?} declared by manifest.json", declared.name),
                ));
            }
        } else if !install.assets.is_empty() {
            return Err(Failure::rejected(Code::Invalid, "assets are only valid for schema 4 and 5 packages"));
        }

        let mut asset_inputs = Vec::with_capacity(install.assets.len() + bypass_inputs.len());
        let current_origin = (manifest.schema() >= 4).then(|| self.store.origin(id)).flatten();
        for asset in &install.assets {
            let verified_file = if let Some(file_name) = &asset.file {
                let asset_path = self.dir.join(file_name);
                let meta = match fs::symlink_metadata(&asset_path) {
                    Ok(meta) => meta,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        return Err(Failure::rejected(Code::Missing, format!("{file_name} is not in the inbox")));
                    }
                    Err(e) => return Err(Failure::rejected(Code::Failed, format!("{file_name}: {e}"))),
                };
                if !meta.is_file() {
                    return Err(Failure::rejected(Code::Invalid, format!("{file_name} is not a file")));
                }
                if meta.len() != asset.size {
                    return Err(Failure::rejected(
                        Code::Checksum,
                        format!("{file_name} has {} bytes, not {}", meta.len(), asset.size),
                    ));
                }
                match sha256_file(&asset_path) {
                    Ok(sum) if sum == asset.sha256 => {}
                    Ok(_) => return Err(Failure::rejected(Code::Checksum, format!("{file_name} does not match its SHA-256"))),
                    Err(e) => return Err(Failure::rejected(Code::Failed, format!("{file_name}: {e}"))),
                }
                Some(asset_path)
            } else {
                None
            };
            let source_kind = if asset.reuse {
                if let Some(fallback) = verified_file {
                    let origin_ok = current_origin.as_ref().is_none_or(|o| {
                        o.assets.as_deref().is_some_and(|list| {
                            list.iter().any(|a| {
                                a.name == asset.name
                                    && a.mount == asset.mount
                                    && a.size == asset.size
                                    && a.sha256 == asset.sha256
                            })
                        })
                    });
                    if origin_ok
                        && self.library.can_reuse_asset(id, install.kind, &asset.name, &asset.mount, asset.size, &asset.sha256)
                    {
                        apps::AssetSource::Reuse
                    } else {
                        apps::AssetSource::File(fallback)
                    }
                } else {
                    apps::AssetSource::Reuse
                }
            } else {
                apps::AssetSource::File(verified_file.expect("validated non-reuse asset has file"))
            };
            asset_inputs.push(apps::AssetInput {
                name: asset.name.clone(),
                mount: asset.mount.clone(),
                size: asset.size,
                sha256: asset.sha256.clone(),
                source: source_kind,
            });
        }
        asset_inputs.extend(bypass_inputs);

        let source = install.source.as_ref().map(|source| LocalSource {
            repo: &source.repo,
            repository_id: source.repository_id,
            version: &install.version,
            sha256: &install.sha256,
            channel: source.channel,
        });
        self.store
            .install_local_with_assets_progress(self.library, &path, id, install.kind, source, &asset_inputs, &mut |stage| {
                match stage {
                    apps::UnpackStage::Unpacking { done, total } if total > 0 => {
                        let scaled = 200 + (u128::from(done.min(total)) * 800 / u128::from(total)) as u64;
                        tracker.set_bytes_throttled(ProgressPhase::Unpacking, scaled.min(1000), 1000);
                    }
                    apps::UnpackStage::Unpacking { .. } => {
                        tracker.set_bytes_throttled(ProgressPhase::Unpacking, 200, 1000);
                    }
                    apps::UnpackStage::Finalizing => {
                        tracker.set_bytes_throttled(ProgressPhase::Installing, 0, 0);
                    }
                }
            })
            .map_err(|e| classify(&e))?;
        let _ = install.favorite;
        Ok(None)
    }

    fn asset_add(&self, add: &InboxAssetAdd, names: &mut Names) -> Result<Option<String>, Failure> {
        let id = add.id.as_str();
        let installed = self.library.get(id).map_err(|_| {
            Failure::rejected(Code::Invalid, format!("{id} is not installed"))
        })?;
        self.remember(names, &installed.manifest);
        if installed.manifest.schema() < 4 {
            return Err(Failure::rejected(Code::Invalid, format!("{id} does not declare asset packs")));
        }
        let Some(declared) = installed.manifest.assets.iter().find(|a| a.name == add.name) else {
            return Err(Failure::rejected(
                Code::Invalid,
                format!("{id} has no asset slot {:?}", add.name),
            ));
        };
        if !declared.download {
            return Err(Failure::rejected(
                Code::Invalid,
                format!("asset {:?} of {id} is local-only", add.name),
            ));
        }
        if declared.mount != add.mount
            || declared.size != Some(add.size)
            || declared.sha256.as_deref() != Some(add.sha256.as_str())
        {
            return Err(Failure::rejected(
                Code::Checksum,
                format!("asset {:?} in plan does not match installed manifest.json", add.name),
            ));
        }
        let path = self.dir.join(&add.file);
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(Failure::rejected(Code::Missing, format!("{} is not in the inbox", add.file)));
            }
            Err(e) => return Err(Failure::rejected(Code::Failed, format!("{}: {e}", add.file))),
        };
        if !meta.is_file() {
            return Err(Failure::rejected(Code::Invalid, format!("{} is not a file", add.file)));
        }
        if meta.len() != add.size {
            return Err(Failure::rejected(
                Code::Checksum,
                format!("{} has {} bytes, not {}", add.file, meta.len(), add.size),
            ));
        }
        match sha256_file(&path) {
            Ok(sum) if sum == add.sha256 => {}
            Ok(_) => {
                return Err(Failure::rejected(
                    Code::Checksum,
                    format!("{} does not match its SHA-256", add.file),
                ));
            }
            Err(e) => return Err(Failure::rejected(Code::Failed, format!("{}: {e}", add.file))),
        }
        if self.library.in_use(id) {
            return Err(Failure::deferred(Code::Running, format!("{id} is in use")));
        }
        self.store
            .install_local_asset(self.library, id, &add.name, &path)
            .map_err(|e| classify(&e))?;
        Ok(None)
    }

    fn asset_remove(&self, id: &str, name: &str, names: &mut Names) -> Result<Option<String>, Failure> {
        let Ok(installed) = self.library.get(id) else {
            return Ok(Some(format!("{id} is not installed")));
        };
        self.remember(names, &installed.manifest);
        if installed.manifest.schema() < 4 {
            return Err(Failure::rejected(Code::Invalid, format!("{id} does not declare asset packs")));
        }
        let Some(declared) = installed.manifest.assets.iter().find(|a| a.name == name) else {
            return Err(Failure::rejected(
                Code::Invalid,
                format!("{id} has no asset slot {name:?}"),
            ));
        };
        if !declared.download {
            return Err(Failure::rejected(
                Code::Invalid,
                format!("asset {name:?} of {id} is local-only"),
            ));
        }
        if declared.required {
            return Err(Failure::rejected(
                Code::Invalid,
                format!("asset {name:?} of {id} is required and cannot be removed"),
            ));
        }
        if !self.library.is_hosted_asset_installed(&installed, name) {
            return Ok(Some(format!("asset {name} is not installed")));
        }
        if self.library.in_use(id) {
            return Err(Failure::deferred(Code::Running, format!("{id} is in use")));
        }
        self.store
            .remove_asset(self.library, id, name)
            .map_err(|e| classify(&e))?;
        Ok(None)
    }

    fn system(&self, tag: &str, dir: &str) -> Result<Option<String>, Failure> {
        let path = self.dir.join(dir);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Err(Failure::rejected(Code::Invalid, format!("{dir} is not a folder"))),
            Err(_) => return Err(Failure::rejected(Code::Missing, format!("{dir} is not in the inbox"))),
        }
        match self.system.stage(&path, tag)? {
            Staged::Staged => Ok(None),
            Staged::Current(message) => Ok(Some(message)),
        }
    }
}

/// Why the Store did not install or uninstall something.
fn classify(error: &store::Error) -> Failure {
    match error {
        store::Error::Other(message) => {
            let code = if message.contains("is running; quit it first") || message.contains("are open; close them first") {
                return Failure::deferred(Code::Running, message.clone());
            } else if message.contains("No space left on device") || message.contains("os error 28") {
                Code::Space
            } else if message.contains("CHECKSUMS")
                || message.contains("does not match its checksum")
                || message.contains("has the wrong size")
                || message.contains("cannot be reused")
            {
                Code::Checksum
            } else if message.contains("is built for") || message.contains("dynamically linked musl") {
                Code::Target
            } else if message.contains("needs a full-tier device") {
                Code::Tier
            } else if message.contains("the package holds") {
                Code::Id
            } else {
                Code::Failed
            };
            Failure::rejected(code, message.clone())
        }
        other => Failure::rejected(Code::Failed, other.to_string()),
    }
}

/// The stars files of earlier versions, which starred an install's `favorite` on Home: a
/// profile's `launcher/inbox-stars`, and `device/inbox-stars` for whichever profile booted
/// first, each with any copy a Launcher took under a name of its own (`inbox-stars.taken-*`).
pub const STARS: &str = "inbox-stars";

/// `<profile>/launcher/inbox-stars`.
pub fn stars_path(profile: &Path) -> PathBuf {
    profile.join("launcher").join(STARS)
}

/// `<prefix>/device/inbox-stars`.
pub fn device_stars_path(prefix: &Path) -> PathBuf {
    prefix.join("device").join(STARS)
}

/// Deletes, unread, the [`STARS`] files left for the device and for `profile`: Home orders
/// itself by recent play and install time, and installs accept `favorite` but star nothing.
/// The inbox does it at every boot and the Launcher when it starts or takes in a profile.
pub fn discard_legacy_stars(prefix: &Path, profile: Option<&Path>) {
    let taken = format!("{STARS}.taken-");
    for dir in std::iter::once(prefix.join("device")).chain(profile.map(|profile| profile.join("launcher"))) {
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name != STARS && !name.starts_with(&taken) {
                continue;
            }
            if let Err(e) = fs::remove_file(entry.path()) {
                if e.kind() != io::ErrorKind::NotFound {
                    eprintln!("gizlet: cannot delete {}: {e}", entry.path().display());
                }
            }
        }
    }
}

fn sha256_file(path: &Path) -> io::Result<String> {
    sha256_file_with_progress(path, |_| {})
}

fn sha256_file_with_progress(path: &Path, mut on_bytes: impl FnMut(u64)) -> io::Result<String> {
    use sha2::{Digest, Sha256};
    let mut file = File::open(path)?;
    let mut digest = Sha256::new();
    let mut block = vec![0u8; 128 * 1024];
    let mut done = 0u64;
    loop {
        let n = file.read(&mut block)?;
        if n == 0 {
            break;
        }
        digest.update(&block[..n]);
        done = done.saturating_add(n as u64);
        on_bytes(done);
    }
    Ok(digest.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// What the inbox holds and how its latest plan went, for `gizlet inbox status` and the Launcher.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    pub pending: Pending,
    pub results: Option<Results>,
    /// An apply runs now.
    pub applying: bool,
    /// This boot applied the plan of `results`.
    pub this_boot: bool,
    /// The names of the programs the latest plan changed.
    pub names: BTreeMap<String, Name>,
    /// Live per-item progress and preview metadata while `applying` is true.
    pub live: Option<LiveProgress>,
}

impl State {
    /// The plan of `results` is the one waiting, so its changes are known.
    pub fn plan(&self) -> Option<&Plan> {
        match &self.pending {
            Pending::Plan(plan) => Some(plan),
            _ => None,
        }
    }

    /// Changes finished and changes in all, while an apply runs.
    pub fn progress(&self) -> Option<(usize, usize)> {
        let plan = self.plan().filter(|_| self.applying)?;
        let finished = self.results.as_ref().filter(|results| results.plan == plan.id)
            .map_or(0, |results| results.results.iter().filter(|outcome| outcome.status != Status::Deferred).count());
        Some((finished.min(plan.changes.len()), plan.changes.len()))
    }

    /// The release tag of a system update the active inbox apply has yet to finish, if any.
    pub fn applying_system(&self) -> Option<&str> {
        let plan = self.plan().filter(|_| self.applying)?;
        let outcomes = self.results.as_ref().filter(|results| results.plan == plan.id)
            .map_or(&[][..], |results| results.results.as_slice());
        plan.changes.iter().enumerate().find_map(|(i, change)| match change {
            Change::System { tag, .. } if outcomes.get(i).is_none_or(|outcome| outcome.status == Status::Deferred) => Some(tag.as_str()),
            _ => None,
        })
    }

    /// A program's name in `lang` as the latest plan saw it, or its ID.
    pub fn name(&self, id: &str, lang: &str) -> String {
        self.names.get(id).map_or_else(|| id.to_owned(), |name| name.for_lang(lang).to_owned())
    }

    /// Whether the waiting plan changes the program `id` and the apply at this boot has yet to
    /// get to it. Such a change waits for another boot while `id` runs (`deferred`), so a
    /// launcher that would start on its own waits instead. Once this boot's apply has ended,
    /// whatever became of the change, nothing holds `id`.
    pub fn holds(&self, id: &str) -> bool {
        let Some(plan) = self.plan() else { return false };
        let results = self.results.as_ref().filter(|results| results.plan == plan.id);
        let open = plan.changes.iter().enumerate().any(|(i, change)| {
            change.id() == Some(id) && results.and_then(|results| results.results.get(i)).is_none_or(|outcome| outcome.status == Status::Deferred)
        });
        let tried = self.this_boot && results.is_some() && !self.applying;
        open && !tried
    }
}

/// [`State::holds`] for the inbox of `prefix`.
pub fn holds(prefix: &Path, id: &str) -> bool {
    state(prefix).holds(id)
}

/// Reads the inbox of `prefix`, without changing anything.
pub fn state(prefix: &Path) -> State {
    let dir = dir(prefix);
    let results = read_results(&dir);
    let names = read_names(prefix);
    let applying = applying(prefix);
    let this_boot = results.as_ref().is_some_and(|results| applied_this_boot(prefix).as_deref() == Some(results.plan.as_str()));
    let names = if results.as_ref().is_some_and(|results| results.plan == names.plan) { names.names } else { BTreeMap::new() };
    let pending = read_plan(&dir);
    let live = if applying {
        read_progress(prefix).filter(|live| match &pending {
            Pending::Plan(plan) => live.plan == plan.id,
            _ => false,
        })
    } else {
        None
    };
    State { pending, results, applying, this_boot, names, live }
}

/// `device/info.json`.
#[derive(Serialize)]
struct Info {
    schema: u64,
    updated: String,
    model: Option<String>,
    targets: Vec<String>,
    tier: String,
    base: Option<String>,
    launcher: Option<String>,
    runtime: Option<String>,
    system_channel: Channel,
    inbox: u64,
    /// Apps and services run as their own users, not root: desktop apps say so before installing a service.
    unprivileged: bool,
}

/// The handheld's model as Gizlet OS names it: its device tree's model without the
/// `Game Console` the R36S's tree starts with, such as `R36S V30`.
pub fn model() -> Option<String> {
    let model = gizlet_base::machine::model()?;
    let model = model.strip_prefix("Game Console ").unwrap_or(&model).trim();
    (!model.is_empty()).then(|| model.to_owned())
}

/// Writes `device/info.json` under `prefix`: what the handheld is and runs, and the inbox
/// schema it applies, for desktop Launchers.
pub fn write_info(prefix: &Path) -> io::Result<()> {
    write_info_on(prefix, crate::ota::channel_in(prefix))
}

/// [`write_info`] for a device that follows `system_channel` for system updates.
fn write_info_on(prefix: &Path, system_channel: Channel) -> io::Result<()> {
    let (launcher, runtime) = crate::ota::running_tags();
    let info = Info {
        schema: 1,
        updated: now(),
        model: model(),
        targets: apps::device_targets(),
        tier: apps::device_tier(),
        base: crate::ota::base_tag(),
        launcher,
        runtime,
        system_channel,
        inbox: SCHEMA,
        unprivileged: true,
    };
    let path = info_path(prefix);
    let mut bytes = serde_json::to_vec_pretty(&info).map_err(io::Error::other)?;
    bytes.push(b'\n');
    gizlet_base::write_atomic(&path, &bytes)?;
    set_mode(&path, 0o644)
}

/// Writes `device/info.json` after a change to what is installed or runs, when the data root
/// has a `device/` folder; a failure is only logged.
pub fn describe_device(prefix: &Path) {
    describe_device_on(prefix, crate::ota::channel_in(prefix));
}

/// [`describe_device`] once the device follows `system_channel` for system updates, so a
/// desktop Launcher reads the channel Settings or `gizlet system ota channel` just set.
pub fn describe_device_on(prefix: &Path, system_channel: Channel) {
    if !prefix.join("device").is_dir() {
        return;
    }
    if let Err(e) = write_info_on(prefix, system_channel) {
        eprintln!("gizlet: cannot write {}: {e}", info_path(prefix).display());
    }
}

fn now() -> String {
    rfc3339(SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs()))
}

/// `secs` after 1970 in UTC, as `2026-12-07T09:41:02Z`.
pub fn rfc3339(secs: u64) -> String {
    // Days to a civil date: Howard Hinnant's algorithm.
    let days = (secs / 86_400) as i64 + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days - era * 146_097;
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 { shifted + 3 } else { shifted - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    let second = secs % 86_400;
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z", second / 3600, second / 60 % 60, second % 60)
}

#[cfg(test)]
mod tests;
