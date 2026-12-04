//! The Gizlet Store on the device: browsing gizlet.io's public API, and
//! installing, updating and removing gizlets from it. Shared by the launcher's
//! Store page and `gizlet store`.
//!
//! Its lists and search show apps and services. A GitHub repository or a short
//! link id (`gizlet.io/<id>`) also opens gizlets that do not appear in the lists.
//!
//! Browsing needs no account: every request is to the public API. Package
//! downloads from the official site name the device, and once it signs in to
//! gizlet.io, its account too, so they count toward that account's Fame
//! ([`account`]). Requests and downloads go through `curl`, like system
//! updates. A package is downloaded beside the library, resumed after a
//! dropped connection, checked against the sha256 the API named, and
//! installed by [`Library::install`]. The repository it came from is recorded
//! in `<prefix>/device/store/origins.json`, and only that repository, with
//! the same app ID, may update it later.

mod account;

pub use account::{is_device_id, Account, DeviceCode, CLIENT_ID};

use crate::apps::{self, App, Kind, Library};
use crate::sites;
pub use crate::sites::mirror_domain;
use crate::write_atomic;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, atomic::{AtomicU8, Ordering}};
use std::time::{Duration, SystemTime};

const API: &str = "https://gizlet.io/api";
const JSON_LIMIT: u64 = 4 * 1024 * 1024;
const IMAGE_LIMIT: u64 = 4 * 1024 * 1024;
const PACKAGE_LIMIT: u64 = 1024 * 1024 * 1024;
/// Store art kept on the card; the least recently used goes first.
const CACHE_LIMIT: u64 = 32 * 1024 * 1024;

/// Why a store request failed.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub enum Error {
    Cancelled,
    /// No network, or the server could not be reached.
    Offline,
    /// The API answered with an error: its code and message.
    Api { status: u16, code: String, message: String },
    /// The app is installed from another repository or as a file.
    OtherSource { id: String, from: Option<String> },
    /// The repository the app came from was renamed or deleted, and another one has its path.
    RepositoryChanged { id: String, repo: String },
    Other(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Cancelled => f.write_str("download cancelled"),
            Error::Offline => f.write_str("cannot reach gizlet.io; check the network"),
            Error::Api { message, .. } => f.write_str(message),
            Error::OtherSource { id, from: Some(repo) } => write!(f, "{id} is installed from {repo}"),
            Error::OtherSource { id, from: None } => write!(f, "{id} is installed from a file; uninstall it first"),
            Error::RepositoryChanged { id, repo } => write!(f, "{repo} is no longer the repository {id} came from; uninstall it first"),
            Error::Other(message) => f.write_str(message),
        }
    }
}

impl Error {
    /// The API's error code, when it answered with one.
    pub fn code(&self) -> Option<&str> {
        match self {
            Error::Api { code, .. } => Some(code),
            _ => None,
        }
    }
}

fn other(e: impl std::fmt::Display) -> Error {
    Error::Other(e.to_string())
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Rating {
    pub average: Option<f32>,
    #[serde(default)]
    pub count: u32,
}

/// A gizlet as lists show it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Summary {
    pub repo: String,
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub names: BTreeMap<String, String>,
    pub description: Option<String>,
    #[serde(default)]
    pub descriptions: BTreeMap<String, String>,
    #[serde(default = "app_kind")]
    pub kind: String,
    pub category: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub color: Option<String>,
    pub license: Option<String>,
    pub device_icon_url: Option<String>,
    pub device_cover_url: Option<String>,
    pub version: Option<String>,
    pub updated_at: Option<String>,
    #[serde(default)]
    pub downloads: u64,
    #[serde(default)]
    pub marks: Vec<String>,
    #[serde(default)]
    pub rating: Rating,
    /// How many people like it, and comments on its page on the web.
    #[serde(default)]
    pub likes: u64,
    #[serde(default)]
    pub comments: u64,
    /// Its fame: downloads, plus 10 a like and 5 a comment; servers before 2.3 do not say.
    #[serde(default)]
    pub fame: u64,
    /// Its page on the web, where people like it and comment on it.
    #[serde(default)]
    pub share_url: Option<String>,
    #[serde(default = "listed")]
    pub visibility: String,
}

fn app_kind() -> String {
    "app".into()
}

fn listed() -> String {
    "listed".into()
}

impl Summary {
    pub fn name_for(&self, lang: &str) -> &str {
        localized(&self.names, lang).unwrap_or(&self.name)
    }

    pub fn description_for(&self, lang: &str) -> Option<&str> {
        localized(&self.descriptions, lang).or(self.description.as_deref())
    }

    pub fn is_service(&self) -> bool {
        self.kind == "service"
    }

    /// Installable by link, but not approved for the lists.
    pub fn is_unlisted(&self) -> bool {
        self.visibility != "listed"
    }

    pub fn rgb(&self) -> Option<[u8; 3]> {
        self.color.as_deref().and_then(parse_rgb)
    }
}

fn localized<'a>(map: &'a BTreeMap<String, String>, lang: &str) -> Option<&'a str> {
    let base = lang.split('-').next().unwrap_or(lang);
    map.get(lang).or_else(|| map.iter().find(|(k, _)| k.split('-').next() == Some(base)).map(|(_, v)| v)).map(String::as_str)
}

pub fn parse_rgb(hex: &str) -> Option<[u8; 3]> {
    let hex = hex.strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let n = u32::from_str_radix(hex, 16).ok()?;
    Some([(n >> 16) as u8, (n >> 8) as u8, n as u8])
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Control {
    pub button: String,
    pub action: String,
    #[serde(default)]
    pub actions: BTreeMap<String, String>,
}

impl Control {
    pub fn action_for(&self, lang: &str) -> &str {
        localized(&self.actions, lang).unwrap_or(&self.action)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Package {
    pub file: String,
    pub target: String,
    pub tier: String,
    pub size: Option<u64>,
    pub sha256: Option<String>,
    pub url: Option<String>,
}

/// A gizlet's page.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Detail {
    #[serde(flatten)]
    pub summary: Summary,
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub device_screenshots: Vec<String>,
    #[serde(default)]
    pub controls: Vec<Control>,
    #[serde(default)]
    pub packages: Vec<Package>,
    /// Who made it, as GitHub describes them; servers before 2.3 do not say.
    #[serde(default)]
    pub developer: Option<Developer>,
    /// Its own links (gizlet.toml `[links]`), by kind: website, x, discord, ...
    #[serde(default)]
    pub links: BTreeMap<String, String>,
    #[serde(default)]
    pub github_url: Option<String>,
    #[serde(default)]
    pub private: bool,
}

impl Detail {
    /// The package this device would install from the shown release, if any.
    pub fn package_here(&self) -> Option<&Package> {
        package_for(&self.packages, &apps::device_target(), &apps::device_tier())
    }

    /// Where to follow it from a phone: its page on the web (to like it and comment), its
    /// developer on GitHub, its own links and then its developer's, each once.
    pub fn follow_links(&self) -> Vec<Link> {
        let mut out: Vec<Link> = Vec::new();
        if let Some(url) = self.summary.share_url.as_ref().filter(|u| !u.is_empty()) {
            out.push(Link { kind: "community".into(), name: String::new(), url: url.clone(), shown: shown(url) });
        }
        if let Some(d) = &self.developer {
            out.push(Link { kind: "github".into(), name: "GitHub".into(), url: d.github_url.clone(), shown: shown(&d.github_url) });
        }
        // The gizlet's website first, then its other links in the order the store shows them.
        for kind in LINK_ORDER {
            if let Some(url) = self.links.get(*kind) {
                out.push(Link { kind: (*kind).into(), name: link_name(kind).into(), url: url.clone(), shown: shown(url) });
            }
        }
        out.extend(self.developer.iter().flat_map(|d| d.links.iter().cloned()));
        let mut seen = std::collections::HashSet::new();
        out.retain(|l| seen.insert(same_url(&l.url)));
        out.truncate(MAX_FOLLOW_LINKS);
        out
    }
}

const MAX_FOLLOW_LINKS: usize = 8;

/// The kinds of links gizlet.toml names, in the order the store shows them.
const LINK_ORDER: &[&str] = &[
    "website", "x", "bluesky", "mastodon", "youtube", "twitch", "discord", "bilibili", "weibo", "xiaohongshu", "itch", "steam", "patreon", "kofi", "afdian",
];

fn link_name(kind: &str) -> &'static str {
    match kind {
        "x" => "X",
        "bluesky" => "Bluesky",
        "mastodon" => "Mastodon",
        "youtube" => "YouTube",
        "twitch" => "Twitch",
        "discord" => "Discord",
        "bilibili" => "Bilibili",
        "weibo" => "Weibo",
        "xiaohongshu" => "小红书",
        "itch" => "itch.io",
        "steam" => "Steam",
        "patreon" => "Patreon",
        "kofi" => "Ko-fi",
        "afdian" => "爱发电",
        _ => "Website",
    }
}

/// A URL as people read it: no scheme, `www.` or trailing slash.
fn shown(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let rest = match rest.get(..4) {
        Some(www) if www.eq_ignore_ascii_case("www.") => &rest[4..],
        _ => rest,
    };
    rest.trim_end_matches('/').to_string()
}

/// A URL as two links to the same place share it: its host in lowercase, its path and query as they are.
fn same_url(url: &str) -> String {
    let url = shown(url);
    match url.split_once('/') {
        Some((host, rest)) => format!("{}/{rest}", host.to_lowercase()),
        None => url.to_lowercase(),
    }
}

/// Who made a gizlet: the owner of its repository, as their GitHub profile describes them.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Developer {
    pub login: String,
    pub name: Option<String>,
    pub bio: Option<String>,
    /// `user` or `organization`.
    pub kind: Option<String>,
    pub followers: Option<u64>,
    pub github_url: String,
    pub page_url: Option<String>,
    /// A 128×128 PNG.
    pub avatar_url: Option<String>,
    #[serde(default)]
    pub links: Vec<Link>,
}

impl Developer {
    pub fn display_name(&self) -> &str {
        self.name.as_deref().filter(|n| !n.is_empty()).unwrap_or(&self.login)
    }
}

/// A link to follow: what it is (`website`, `x`, ..., or `community` for the gizlet's own page,
/// to like it and comment), its name, where it goes and that shortened for reading.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    pub kind: String,
    #[serde(default)]
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub shown: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Section {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub titles: BTreeMap<String, String>,
    #[serde(default)]
    pub layout: String,
    pub gizlets: Vec<Summary>,
}

impl Section {
    pub fn title_for(&self, lang: &str) -> &str {
        localized(&self.titles, lang).unwrap_or(&self.title)
    }
}

/// The Store's home: a hero row and the sections below it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Featured {
    #[serde(default)]
    pub hero: Vec<Summary>,
    #[serde(default)]
    pub sections: Vec<Section>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Offer {
    pub repo: String,
    /// GitHub's id for the repository, which a later owner of its path never has.
    pub repository_id: Option<u64>,
    pub id: String,
    pub name: String,
    pub kind: String,
    pub category: Option<String>,
    pub version: String,
    pub tag: String,
    pub package: Package,
}

/// What `/v1/updates` says about one installed app.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct UpdateStatus {
    pub repo: String,
    pub repository_id: Option<u64>,
    pub id: String,
    pub installed: String,
    pub status: String,
    pub version: Option<String>,
    pub tag: Option<String>,
    pub kind: Option<String>,
    pub category: Option<String>,
    pub name: Option<String>,
    #[serde(default)]
    pub names: BTreeMap<String, String>,
    pub color: Option<String>,
    pub device_icon_url: Option<String>,
    pub package: Option<Package>,
}

impl UpdateStatus {
    pub fn has_update(&self) -> bool {
        self.status == "update" && self.package.is_some()
    }

    pub fn name_for(&self, lang: &str) -> &str {
        localized(&self.names, lang).or(self.name.as_deref()).unwrap_or(&self.id)
    }
}

/// Where an installed app came from.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Origin {
    pub repo: String,
    pub category: Option<String>,
    /// GitHub's id for `repo` when installed; updates must come from the same repository.
    #[serde(default)]
    pub repository_id: Option<u64>,
    pub version: String,
    pub tag: String,
    pub sha256: String,
}

/// An install whose package may be committed before its origin record is
/// changed: the origin `id` takes if the install landed, which it did if the
/// installed package's stamp is no longer `before`.
#[derive(Serialize, Deserialize)]
struct Pending {
    id: String,
    origin: Option<Origin>,
    before: Option<String>,
}

/// When `id` was installed, as a string that changes with every install
/// (each unpacks its manifest afresh); None when it is not installed.
fn install_stamp(library: &Library, id: &str) -> Option<String> {
    let app = library.get(id).ok()?;
    let since = app.installed.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
    Some(format!("{}.{:09}", since.as_secs(), since.subsec_nanos()))
}

/// Where a package comes from, as the API named it.
#[derive(Clone, Copy)]
struct Source<'a> {
    repo: &'a str,
    category: Option<&'a str>,
    repository_id: Option<u64>,
    id: &'a str,
    kind: Kind,
    /// For an update: the version it replaces, which must still be the installed one.
    replaces: Option<&'a str>,
    version: &'a str,
    tag: &'a str,
}

/// Progress of an install: downloading (bytes so far, of total), then installing.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub enum Progress {
    Downloading(u64, u64),
    Installing,
}

#[derive(Clone, Default)]
pub struct DownloadControl(Arc<AtomicU8>);

impl DownloadControl {
    const DOWNLOADING: u8 = 0;
    const CANCELLED: u8 = 1;
    const INSTALLING: u8 = 2;

    pub fn can_cancel(&self) -> bool {
        self.0.load(Ordering::Acquire) == Self::DOWNLOADING
    }

    pub fn cancel(&self) {
        let _ = self.0.compare_exchange(Self::DOWNLOADING, Self::CANCELLED, Ordering::AcqRel, Ordering::Acquire);
    }

    pub fn cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire) == Self::CANCELLED
    }

    fn begin_install(&self) -> Result<(), Error> {
        self.0.compare_exchange(Self::DOWNLOADING, Self::INSTALLING, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| ()).map_err(|_| Error::Cancelled)
    }
}

/// The Store of one library: its API and its files under `<prefix>/device/store`,
/// shared by every profile like the packages.
#[derive(Clone)]
pub struct Store {
    api: Option<String>,
    prefix: PathBuf,
    dir: PathBuf,
    control: Option<DownloadControl>,
}

impl Store {
    /// The Store for `library`; `GIZLET_STORE_API` points it at another API.
    pub fn new(library: &Library) -> Store {
        Store { api: None, prefix: library.prefix().into(), dir: library.device_dir().join("store"), control: None }
    }

    pub fn with_api(library: &Library, api: &str) -> Store {
        Store { api: Some(api.trim_end_matches('/').into()), ..Self::new(library) }
    }

    fn custom_api(&self, preferences: &sites::Preferences) -> Option<Cow<'_, str>> {
        if let Some(api) = self.api.as_deref() {
            return Some(Cow::Borrowed(api));
        }
        preferences.store_mirror.as_ref().map(|domain| format!("https://{domain}/api"))
            .or_else(|| std::env::var("GIZLET_STORE_API").ok().filter(|api| !api.is_empty())
                .map(|api| api.trim_end_matches('/').into()))
            .map(Cow::Owned)
    }

    fn api(&self) -> Cow<'_, str> {
        self.api_source().0
    }

    fn api_source(&self) -> (Cow<'_, str>, bool) {
        if let Some(api) = self.api.as_deref() {
            return (Cow::Borrowed(api), true);
        }
        let site = sites::current(&self.prefix);
        match self.custom_api(&site.preferences) {
            Some(api) => (api, true),
            None => (Cow::Owned(format!("{}/api", site.origin())), false),
        }
    }

    fn asset_url<'a>(&self, url: &'a str) -> Cow<'a, str> {
        if self.api.is_some() || !url.starts_with("https://") {
            return Cow::Borrowed(url);
        }
        let site = sites::current(&self.prefix);
        if self.custom_api(&site.preferences).is_none() {
            if let Some(path) = site.asset_path(url) {
                return Cow::Owned(format!("{}{path}", site.origin()));
            }
        }
        Cow::Borrowed(url)
    }

    pub fn with_control(mut self, control: DownloadControl) -> Self {
        self.control = Some(control);
        self
    }

    fn cancelled(&self) -> bool {
        self.control.as_ref().is_some_and(DownloadControl::cancelled)
    }

    fn featured_path(&self) -> PathBuf {
        let mirrors = sites::MirrorTable::cached(&self.prefix);
        let preferences = sites::Preferences::load(&self.prefix, &mirrors);
        self.featured_path_for(self.custom_api(&preferences).as_deref())
    }

    fn featured_path_for(&self, custom_api: Option<&str>) -> PathBuf {
        match custom_api {
            None | Some(API) => self.dir.join("featured.json"),
            Some(api) => self.dir.join(format!("featured-{}.json", sha256_hex(api.as_bytes()))),
        }
    }

    fn query(target: &str) -> String {
        format!("target={}&tier={}", encode(target), encode(&apps::device_tier()))
    }

    /// The home lists, saved for when the device is offline: of every target
    /// this device runs (the API matches targets exactly), its own first.
    pub fn featured(&self) -> Result<Featured, Error> {
        let (api, custom) = self.api_source();
        let cache = self.featured_path_for(custom.then_some(api.as_ref()));
        let mut featured = Featured::default();
        for (i, target) in apps::device_targets().iter().enumerate() {
            let got = get(&format!("{api}/v1/featured?{}", Store::query(target)), JSON_LIMIT)
                .and_then(|body| serde_json::from_slice::<Featured>(&body).map_err(other));
            match got {
                Ok(more) => merge_featured(&mut featured, more),
                // The device's own target answers for the Store; the others only add to it.
                Err(e) if i == 0 => return Err(e),
                Err(_) => {}
            }
        }
        if let Ok(body) = serde_json::to_vec(&featured) {
            let _ = write_atomic(&cache, &body);
        }
        Ok(featured)
    }

    /// The home lists last fetched.
    pub fn featured_saved(&self) -> Option<Featured> {
        serde_json::from_slice(&fs::read(self.featured_path()).ok()?).ok()
    }

    /// Listed apps and services this device can install that match `q`.
    pub fn search(&self, q: &str) -> Result<Vec<Summary>, Error> {
        #[derive(Deserialize)]
        struct Page {
            gizlets: Vec<Summary>,
        }
        let api = self.api();
        let mut found: Vec<Summary> = Vec::new();
        for (i, target) in apps::device_targets().iter().enumerate() {
            let url = format!("{api}/v1/gizlets?{}&sort=score&limit=48&q={}", Store::query(target), encode(q.trim()));
            match get(&url, JSON_LIMIT).and_then(|body| serde_json::from_slice::<Page>(&body).map_err(other)) {
                Ok(page) => found.extend(page.gizlets.into_iter().filter(|g| !found.iter().any(|f| f.repo == g.repo)).collect::<Vec<_>>()),
                Err(e) if i == 0 => return Err(e),
                Err(_) => {}
            }
        }
        Ok(found)
    }

    /// The repository a link names: a short link (`rocket`, `gizlet.io/rocket`)
    /// or any way of writing a GitHub repository.
    pub fn resolve(&self, link: &str) -> Result<String, Error> {
        #[derive(Deserialize)]
        struct Resolved {
            repo: String,
        }
        let link = link.trim();
        if link.is_empty() {
            return Err(Error::Other("enter a link".into()));
        }
        let short = !link.contains('/') && !link.contains('.');
        let url = if short { format!("gizlet.io/{}", link.to_ascii_lowercase()) } else { link.to_string() };
        let resolved: Resolved = serde_json::from_slice(&get(&format!("{}/v1/resolve?url={}", self.api(), encode(&url)), JSON_LIMIT)?).map_err(other)?;
        Ok(resolved.repo)
    }

    /// A gizlet's page, whatever its visibility but blocked.
    pub fn detail(&self, repo: &str) -> Result<Detail, Error> {
        serde_json::from_slice(&get(&format!("{}/v1/gizlets/{}", self.api(), repo_path(repo)?), JSON_LIMIT)?).map_err(other)
    }

    /// The package this device would install.
    /// The package this device would install: for its own target, else a static musl one.
    pub fn offer(&self, repo: &str) -> Result<Offer, Error> {
        let repo = repo_path(repo)?;
        let api = self.api();
        let mut answer = Err(Error::Other("this device has no target".into()));
        for target in apps::device_targets() {
            let url = format!("{api}/v1/gizlets/{repo}/install?target={}&tier={}", encode(&target), encode(&apps::device_tier()));
            answer = get(&url, JSON_LIMIT).and_then(|body| serde_json::from_slice(&body).map_err(other));
            if !matches!(&answer, Err(e) if e.code() == Some("no_compatible_package")) {
                break;
            }
        }
        answer
    }

    /// Installs or updates what `repo` holds, an app or a service.
    pub fn install(&self, library: &Library, repo: &str, progress: &mut dyn FnMut(Progress)) -> Result<App, Error> {
        let offer = self.offer(repo)?;
        let kind = kind_of(&offer.kind)?;
        let source = Source { repo: &offer.repo, category: offer.category.as_deref(), repository_id: offer.repository_id, id: &offer.id, kind, replaces: None, version: &offer.version, tag: &offer.tag };
        self.install_package(library, source, &offer.package, progress)
    }

    /// Installs `repo` only while it offers what was asked for: `id`, as `kind`. A page shown from
    /// saved lists may be out of date, and a service is only installed after asking.
    pub fn install_expecting(&self, library: &Library, repo: &str, id: &str, kind: Kind, progress: &mut dyn FnMut(Progress)) -> Result<App, Error> {
        let offer = self.offer(repo)?;
        let offered = kind_of(&offer.kind)?;
        if offer.id != id || offered != kind {
            return Err(Error::Other(format!("{repo} now offers {} as {}; open its page again", offer.id, apps::kind_word(offered))));
        }
        let source = Source { repo: &offer.repo, category: offer.category.as_deref(), repository_id: offer.repository_id, id: &offer.id, kind, replaces: None, version: &offer.version, tag: &offer.tag };
        self.install_package(library, source, &offer.package, progress)
    }

    /// Installs the update `/v1/updates` offered.
    pub fn upgrade(&self, library: &Library, update: &UpdateStatus, progress: &mut dyn FnMut(Progress)) -> Result<App, Error> {
        let (Some(package), Some(version), Some(tag)) = (&update.package, &update.version, &update.tag) else {
            return Err(Error::Other(format!("{} has no update", update.id)));
        };
        // An update keeps the kind: an app that became a service, or the reverse, is installed again by hand.
        let kind = library.get(&update.id).map_err(Error::Other)?.manifest.kind();
        if kind_of(update.kind.as_deref().unwrap_or("app"))? != kind {
            return Err(Error::Other(format!("{} is no longer {}; uninstall it and install it again", update.id, apps::kind_word(kind))));
        }
        // The repository it came from, by GitHub's id when the API knows it now and did not then.
        let repository_id = update.repository_id.or_else(|| self.origin(&update.id).and_then(|o| o.repository_id));
        let source = Source { repo: &update.repo, category: update.category.as_deref(), repository_id, id: &update.id, kind, replaces: Some(&update.installed), version, tag };
        self.install_package(library, source, package, progress)
    }

    fn install_package(&self, library: &Library, source: Source<'_>, package: &Package, progress: &mut dyn FnMut(Progress)) -> Result<App, Error> {
        let Source { repo, id, .. } = source;
        if !apps::is_valid_id(id) {
            return Err(Error::Other(format!("{id:?} is not an app ID")));
        }
        // One Store change at a time, across processes: downloads, installs and origins.
        let _lock = self.lock(library)?;
        // An installed app is only replaced by the repository it came from: the same path, and
        // GitHub's id for it when known then, which a new repository at a renamed one's path lacks.
        let current = library.get(id).ok();
        if let Some(expected) = source.replaces {
            if current.as_ref().is_none_or(|app| app.manifest.version != expected) {
                return Err(Error::Other(format!("{id} changed while waiting to update; check for updates again")));
            }
        }
        if let Some(installed) = current {
            if installed.manifest.kind() != source.kind {
                return Err(Error::Other(format!("{id} is installed as {}; uninstall it first", apps::kind_word(installed.manifest.kind()))));
            }
            match self.origin(id) {
                Some(origin) if origin.repo != repo => return Err(Error::OtherSource { id: id.into(), from: Some(origin.repo) }),
                Some(origin) if origin.repository_id.is_some() && origin.repository_id != source.repository_id => {
                    return Err(Error::RepositoryChanged { id: id.into(), repo: repo.into() });
                }
                None => return Err(Error::OtherSource { id: id.into(), from: None }),
                Some(_) => {}
            }
        }
        let (Some(url), Some(sha256), Some(size)) = (&package.url, &package.sha256, package.size) else {
            return Err(Error::Other("the package is still being checked; try again in a minute".into()));
        };
        if !is_sha256(sha256) || size == 0 || size > PACKAGE_LIMIT {
            return Err(Error::Other("the Store sent an invalid package".into()));
        }
        let file = self.download(&self.asset_url(url), sha256, size, progress)?;
        if let Some(control) = &self.control {
            if let Err(error) = control.begin_install() {
                let _ = fs::remove_file(&file);
                return Err(error);
            }
        }
        progress(Progress::Installing);
        let origin = Origin { repo: repo.into(), category: source.category.map(str::to_owned), repository_id: source.repository_id, version: source.version.into(), tag: source.tag.into(), sha256: sha256.clone() };
        let installed = self.install_recorded(library, id, Some(origin), || library.install_as(&file, id, source.kind).map_err(Error::Other));
        let _ = fs::remove_file(&file);
        installed
    }

    /// Downloads a package into `store/downloads`, resuming a partial file
    /// of the same bytes, and checks its size and sha256.
    fn download(&self, url: &str, sha256: &str, size: u64, progress: &mut dyn FnMut(Progress)) -> Result<PathBuf, Error> {
        let dir = self.dir.join("downloads");
        fs::create_dir_all(&dir).map_err(other)?;
        // Other packages' leftovers: a store install runs one download at a time.
        for e in fs::read_dir(&dir).into_iter().flatten().flatten() {
            if !e.file_name().to_string_lossy().starts_with(sha256) {
                let _ = fs::remove_file(e.path());
            }
        }
        let part = dir.join(format!("{sha256}.part"));
        let done = dir.join(format!("{sha256}.gzl"));
        if fs::metadata(&part).is_ok_and(|m| m.len() > size) {
            let _ = fs::remove_file(&part);
        }
        let official = self.official();
        // Set once the site sent the download elsewhere: it goes on there without the device's credentials.
        let mut anonymous = false;
        let mut tries = 0;
        loop {
            if self.cancelled() {
                let _ = fs::remove_file(&part);
                return Err(Error::Cancelled);
            }
            let have = fs::metadata(&part).map_or(0, |m| m.len());
            if have == size {
                break;
            }
            if have > size || tries >= 5 {
                let _ = fs::remove_file(&part);
                return Err(Error::Other("the download did not match its size; try again".into()));
            }
            tries += 1;
            let mut curl = curl(url);
            let credentials = !anonymous && self.identify(&mut curl, url, &official);
            curl.args(["-f", "--max-time", "3600", "--speed-limit", "1024", "--speed-time", "30", "--max-filesize", &size.to_string(), "-o"]).arg(&part);
            if have > 0 {
                curl.args(["-C", "-"]);
            }
            curl.arg("--").arg(url);
            let mut child = curl.stdout(Stdio::null()).stderr(Stdio::piped()).spawn().map_err(|e| Error::Other(format!("cannot run curl: {e}")))?;
            loop {
                if self.cancelled() {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = fs::remove_file(&part);
                    return Err(Error::Cancelled);
                }
                progress(Progress::Downloading(fs::metadata(&part).map_or(0, |m| m.len()).min(size), size));
                if child.try_wait().map_err(other)?.is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(150));
            }
            let output = child.wait_with_output().map_err(other)?;
            if output.status.success() {
                continue;
            }
            let code = output.status.code().unwrap_or(-1);
            // curl's "too many redirects": a redirect, which credentials never follow.
            if code == 47 && credentials {
                anonymous = true;
                tries -= 1;
                continue;
            }
            eprintln!("gizlet store: {}", String::from_utf8_lossy(&output.stderr).trim());
            // Some bytes arrived: try again from where it stopped, a few times.
            let grew = fs::metadata(&part).map_or(0, |m| m.len()) > have;
            if tries >= 5 || !grew {
                return Err(if offline(code) { Error::Offline } else { Error::Other(format!("download failed (curl {code})")) });
            }
        }
        progress(Progress::Downloading(size, size));
        if sha256_file(&part).map_err(other)? != sha256 {
            let _ = fs::remove_file(&part);
            return Err(Error::Other("the download is damaged (sha256 mismatch); try again".into()));
        }
        fs::rename(&part, &done).map_err(other)?;
        Ok(done)
    }

    /// Holds the Store's lock, `<prefix>/store/.lock`, until dropped, and
    /// finishes a Store install that was cut short: every change to what is
    /// installed and where it came from happens under it, `gizlet install` and
    /// `gizlet uninstall` included.
    fn lock(&self, library: &Library) -> Result<File, Error> {
        fs::create_dir_all(&self.dir).map_err(other)?;
        let file = File::options().create(true).truncate(false).write(true).open(self.dir.join(".lock")).map_err(other)?;
        if self.control.is_some() {
            loop {
                if self.cancelled() {
                    return Err(Error::Cancelled);
                }
                match file.try_lock() {
                    Ok(()) => break,
                    Err(fs::TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(150)),
                    Err(fs::TryLockError::Error(error)) => return Err(other(error)),
                }
            }
        } else {
            file.lock().map_err(other)?;
        }
        self.recover(library)?;
        Ok(file)
    }

    fn pending_path(&self) -> PathBuf {
        self.dir.join("pending.json")
    }

    /// An install recorded in `pending.json` before its package was committed
    /// ended without recording its origin: it is recorded if that version is
    /// installed now, and dropped otherwise.
    /// Until that succeeds, no other Store change is made.
    fn recover(&self, library: &Library) -> Result<(), Error> {
        let path = self.pending_path();
        let Some(pending) = fs::read(&path).ok().and_then(|b| serde_json::from_slice::<Pending>(&b).ok()) else {
            let _ = fs::remove_file(&path);
            return Ok(());
        };
        let landed = install_stamp(library, &pending.id).is_some_and(|now| Some(now) != pending.before);
        if landed {
            self.set_origin(&pending.id, pending.origin)
                .map_err(|e| Error::Other(format!("cannot finish recording where {} came from: {e}", pending.id)))?;
        }
        fs::remove_file(&path).map_err(|e| Error::Other(format!("{}: {e}", path.display())))
    }

    /// Runs `install`, changing `id`'s origin record to `origin` once it has
    /// committed, recoverably: see [`Store::recover`]. Holds the Store lock.
    fn install_recorded(&self, library: &Library, id: &str, origin: Option<Origin>, install: impl FnOnce() -> Result<App, Error>) -> Result<App, Error> {
        let before = install_stamp(library, id);
        let pending = serde_json::to_vec(&Pending { id: id.into(), origin: origin.clone(), before }).map_err(other)?;
        write_atomic(&self.pending_path(), &pending).map_err(other)?;
        let installed = install();
        let id = installed.as_ref().map_or(id, |app| app.manifest.id.as_str());
        let recorded = match &installed {
            Ok(_) if origin.is_some() || self.origins().contains_key(id) => Some(self.set_origin(id, origin)),
            _ => None,
        };
        if recorded.as_ref().is_none_or(|r| r.is_ok()) {
            let _ = fs::remove_file(self.pending_path());
        }
        let app = installed?;
        recorded.transpose().map_err(other)?;
        Ok(app)
    }

    /// Installs a `.gzl` file, as `gizlet install` does: the Store no longer
    /// updates what it replaces.
    pub fn install_file(&self, library: &Library, file: &Path) -> Result<App, Error> {
        let _lock = self.lock(library)?;
        // The ID is known only once the package is read; it is the one recovery checks.
        let id = apps::package_id(file).map_err(Error::Other)?;
        self.install_recorded(library, &id, None, || library.install(file).map_err(Error::Other))
    }

    /// Removes an app or a service, keeping every profile's data of it, and forgets its origin.
    pub fn uninstall(&self, library: &Library, id: &str) -> Result<Kind, Error> {
        let _lock = self.lock(library)?;
        let kind = library.remove(id).map_err(Error::Other)?;
        self.set_origin(id, None).map_err(other)?;
        Ok(kind)
    }

    /// Updates for the installed apps and services that came from the Store.
    pub fn updates(&self, library: &Library) -> Result<Vec<UpdateStatus>, Error> {
        // An install cut short is recorded first, so it is checked too.
        drop(self.lock(library)?);
        let origins = self.origins();
        let services = library.services().unwrap_or_default().into_iter().map(|s| s.package);
        let installed: Vec<serde_json::Value> = library
            .scan()
            .into_iter()
            .chain(services)
            .filter_map(|app| {
                let origin = origins.get(app.id())?;
                Some(serde_json::json!({ "repo": origin.repo, "repository_id": origin.repository_id, "id": app.id(), "version": app.manifest.version }))
            })
            .collect();
        if installed.is_empty() {
            return Ok(Vec::new());
        }
        let api = self.api();
        #[derive(Deserialize)]
        struct Answer {
            gizlets: Vec<UpdateStatus>,
        }
        // The device's own target first; what has no package for it is asked again for the
        // others it runs (static musl), as installing does.
        let mut statuses: Vec<UpdateStatus> = Vec::new();
        let mut ask: Vec<serde_json::Value> = installed;
        for target in apps::device_targets() {
            if ask.is_empty() {
                break;
            }
            let body = serde_json::json!({ "target": target, "tier": apps::device_tier(), "installed": ask });
            let answer: Answer = serde_json::from_slice(&post(&format!("{api}/v1/updates"), &body.to_string(), JSON_LIMIT)?).map_err(other)?;
            statuses.retain(|u| !answer.gizlets.iter().any(|a| a.id == u.id));
            ask.retain(|one| answer.gizlets.iter().any(|u| u.status == "no_package" && one["id"] == u.id.as_str()));
            statuses.extend(answer.gizlets);
        }
        let _lock = self.lock(library)?;
        let mut current = self.origins();
        let mut changed = false;
        for update in &statuses {
            if !matches!(update.status.as_str(), "current" | "update") || update.category.is_none() {
                continue;
            }
            if let Some(origin) = current.get_mut(&update.id) {
                if Some(&*origin) == origins.get(&update.id) && origin.repo == update.repo && origin.category != update.category {
                    origin.category.clone_from(&update.category);
                    changed = true;
                }
            }
        }
        if changed {
            write_atomic(&self.dir.join("origins.json"), &serde_json::to_vec_pretty(&current).map_err(other)?).map_err(other)?;
        }
        Ok(statuses)
    }

    /// Origins of the apps installed from the Store, by app ID.
    pub fn origins(&self) -> BTreeMap<String, Origin> {
        fs::read(self.dir.join("origins.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn origin(&self, id: &str) -> Option<Origin> {
        self.origins().remove(id)
    }

    fn set_origin(&self, id: &str, origin: Option<Origin>) -> std::io::Result<()> {
        let mut origins = self.origins();
        match origin {
            Some(origin) => origins.insert(id.into(), origin),
            None => origins.remove(id),
        };
        write_atomic(&self.dir.join("origins.json"), &serde_json::to_vec_pretty(&origins).unwrap_or_default())
    }

    /// A PNG of store art on the card, downloading it the first time; the
    /// cache keeps the most recently used up to its limit.
    pub fn image(&self, url: &str) -> Result<PathBuf, Error> {
        let dir = self.dir.join("cache");
        let path = dir.join(format!("{}.png", &sha256_hex(url.as_bytes())[..32]));
        if let Ok(file) = File::options().write(true).open(&path) {
            let _ = file.set_modified(SystemTime::now());
            return Ok(path);
        }
        let url = self.asset_url(url);
        fs::create_dir_all(&dir).map_err(other)?;
        let tmp = dir.join(format!(".{}-{:?}.tmp", std::process::id(), std::thread::current().id()).replace(['(', ')'], ""));
        let mut curl = curl(&url);
        curl.args(["--max-time", "60", "--max-filesize", &IMAGE_LIMIT.to_string(), "-f", "-o"]).arg(&tmp).arg("--").arg(url.as_ref());
        let output = curl.stdout(Stdio::null()).output().map_err(|e| Error::Other(format!("cannot run curl: {e}")))?;
        if !output.status.success() {
            let _ = fs::remove_file(&tmp);
            let code = output.status.code().unwrap_or(-1);
            return Err(if offline(code) { Error::Offline } else { Error::Other(format!("image download failed (curl {code})")) });
        }
        let png = fs::read(&tmp).is_ok_and(|b| b.starts_with(b"\x89PNG\r\n\x1a\n"));
        if !png {
            let _ = fs::remove_file(&tmp);
            return Err(Error::Other("not a PNG".into()));
        }
        fs::rename(&tmp, &path).map_err(other)?;
        prune(&dir, CACHE_LIMIT);
        Ok(path)
    }
}

/// Deletes the least recently used files until the folder fits in `limit`.
fn prune(dir: &Path, limit: u64) {
    let mut files: Vec<(SystemTime, u64, PathBuf)> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".png"))
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            Some((m.modified().unwrap_or(SystemTime::UNIX_EPOCH), m.len(), e.path()))
        })
        .collect();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    files.sort();
    for (_, len, path) in files {
        if total <= limit {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            total -= len;
        }
    }
}

/// The package a device of `target` and `tier` installs: its own target before a static musl one,
/// its own tier before `lite` on a `full` device.
fn package_for<'a>(packages: &'a [Package], target: &str, tier: &str) -> Option<&'a Package> {
    let fits = |p: &&Package| apps::runs_here(&p.target, target) && (p.tier == "lite" || tier == "full");
    let rank = |p: &&Package| (p.target != target, p.tier != tier);
    packages.iter().filter(fits).min_by_key(rank)
}

/// Adds the lists `more` has to `featured`: each gizlet once, each section once by id.
fn merge_featured(featured: &mut Featured, more: Featured) {
    for g in more.hero {
        if !featured.hero.iter().any(|h| h.repo == g.repo) {
            featured.hero.push(g);
        }
    }
    for section in more.sections {
        match featured.sections.iter_mut().find(|s| s.id == section.id) {
            Some(mine) => {
                for g in section.gizlets {
                    if !mine.gizlets.iter().any(|m| m.repo == g.repo) {
                        mine.gizlets.push(g);
                    }
                }
            }
            None => featured.sections.push(section),
        }
    }
}

fn kind_of(kind: &str) -> Result<Kind, Error> {
    match kind {
        "app" => Ok(Kind::App),
        "service" => Ok(Kind::Service),
        other => Err(Error::Other(format!("this device cannot install a {other}"))),
    }
}

fn repo_path(repo: &str) -> Result<&str, Error> {
    let ok = repo.starts_with("github.com/")
        && repo.split('/').count() == 3
        && repo.bytes().all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b));
    if ok { Ok(repo) } else { Err(Error::Other(format!("{repo:?} is not a repository"))) }
}

fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Percent-encodes a query parameter.
pub fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// curl's exit codes for a network that is down or unreachable.
fn offline(code: i32) -> bool {
    matches!(code, 5 | 6 | 7 | 28 | 35 | 52 | 55 | 56)
}

/// HTTPS only, unless the API was pointed at a plain HTTP test server.
fn curl(url: &str) -> Command {
    let mut curl = Command::new("curl");
    let proto = if url.starts_with("http://") && std::env::var_os("GIZLET_STORE_API").is_some() { "=http,https" } else { "=https" };
    curl.args(["-q", "-sS", "-L", "--max-redirs", "3", "--proto", proto, "--proto-redir", proto, "--connect-timeout", "10", "-A", "gizlet-launcher"]);
    curl
}

fn get(url: &str, limit: u64) -> Result<Vec<u8>, Error> {
    request(url, curl(url), None, limit)
}

fn post(url: &str, body: &str, limit: u64) -> Result<Vec<u8>, Error> {
    let mut c = curl(url);
    c.args(["-H", "content-type: application/json", "--data-binary", "@-"]);
    request(url, c, Some(body), limit)
}

/// Runs a JSON request; the status code follows the body on its own line.
fn request(url: &str, curl: Command, body: Option<&str>, limit: u64) -> Result<Vec<u8>, Error> {
    let (status, out) = exchange(url, curl, body, limit)?;
    if (200..300).contains(&status) {
        return Ok(out);
    }
    #[derive(Deserialize)]
    struct Problem {
        code: String,
        message: String,
    }
    #[derive(Deserialize)]
    struct Wrapped {
        error: Problem,
    }
    match serde_json::from_slice::<Wrapped>(&out) {
        Ok(w) => Err(Error::Api { status, code: w.error.code, message: w.error.message }),
        Err(_) => Err(unexplained(status)),
    }
}

/// An answer without the API's error: the server is down, or answered something else.
fn unexplained(status: u16) -> Error {
    if status >= 500 || status == 0 {
        Error::Offline
    } else {
        Error::Api { status, code: "http".into(), message: format!("gizlet.io answered {status}") }
    }
}

/// Runs a request and returns its status and body, whatever the status.
fn exchange(url: &str, mut curl: Command, body: Option<&str>, limit: u64) -> Result<(u16, Vec<u8>), Error> {
    curl.args(["--max-time", "30", "--max-filesize", &limit.to_string(), "-H", "accept: application/json", "-w", "\n%{http_code}", "--", url]);
    let mut child = curl
        .stdin(if body.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Error::Other(format!("cannot run curl: {e}")))?;
    if let (Some(body), Some(mut stdin)) = (body, child.stdin.take()) {
        stdin.write_all(body.as_bytes()).map_err(other)?;
    }
    let output = child.wait_with_output().map_err(other)?;
    if !output.status.success() {
        let code = output.status.code().unwrap_or(-1);
        eprintln!("gizlet store: {}", String::from_utf8_lossy(&output.stderr).trim());
        return Err(if offline(code) { Error::Offline } else { Error::Other(format!("request failed (curl {code})")) });
    }
    let mut out = output.stdout;
    let split = out.iter().rposition(|&b| b == b'\n').ok_or_else(|| Error::Other("no answer".into()))?;
    let status: u16 = std::str::from_utf8(&out[split + 1..]).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0);
    out.truncate(split);
    Ok((status, out))
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let mut digest = Sha256::new();
    let mut block = vec![0u8; 128 * 1024];
    loop {
        let n = file.read(&mut block)?;
        if n == 0 {
            break;
        }
        digest.update(&block[..n]);
    }
    Ok(digest.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_package_the_installer_runs() {
        let pkg = |target: &str, tier: &str| Package { file: format!("{target}-{tier}"), target: target.into(), tier: tier.into(), size: None, sha256: None, url: None };
        let gnu = "aarch64-unknown-linux-gnu";
        let musl_only = [pkg("aarch64-unknown-linux-musl", "lite"), pkg("x86_64-unknown-linux-gnu", "lite")];
        assert_eq!(package_for(&musl_only, gnu, "lite").unwrap().file, "aarch64-unknown-linux-musl-lite");
        let both = [pkg("aarch64-unknown-linux-musl", "lite"), pkg(gnu, "full"), pkg(gnu, "lite")];
        assert_eq!(package_for(&both, gnu, "lite").unwrap().file, "aarch64-unknown-linux-gnu-lite");
        assert_eq!(package_for(&both, gnu, "full").unwrap().file, "aarch64-unknown-linux-gnu-full");
        assert!(package_for(&[pkg(gnu, "full")], gnu, "lite").is_none());
    }

    #[test]
    fn merges_the_lists_of_every_target() {
        let g = |repo: &str| serde_json::from_value::<Summary>(serde_json::json!({ "repo": repo, "id": "dev.a.b", "name": repo })).unwrap();
        let section = |id: &str, repos: &[&str]| Section { id: id.into(), title: id.into(), titles: BTreeMap::new(), layout: "row".into(), gizlets: repos.iter().map(|r| g(r)).collect() };
        let mut featured = Featured { hero: vec![g("a")], sections: vec![section("new", &["a", "b"])] };
        merge_featured(&mut featured, Featured { hero: vec![g("a"), g("m")], sections: vec![section("new", &["b", "m"]), section("games", &["m"])] });
        assert_eq!(featured.hero.iter().map(|h| h.repo.as_str()).collect::<Vec<_>>(), ["a", "m"]);
        let ids: Vec<_> = featured.sections.iter().map(|s| (s.id.as_str(), s.gizlets.iter().map(|g| g.repo.as_str()).collect::<Vec<_>>())).collect();
        assert_eq!(ids, [("new", vec!["a", "b", "m"]), ("games", vec!["m"])]);
    }

    #[test]
    fn encodes_queries() {
        assert_eq!(encode("rocket snail/火"), "rocket%20snail%2F%E7%81%AB");
        assert_eq!(encode("a-b_c.d~"), "a-b_c.d~");
    }

    #[test]
    fn accepts_only_repositories() {
        assert!(repo_path("github.com/gizlet/overeaten").is_ok());
        assert!(repo_path("github.com/gizlet/../x").is_err());
        assert!(repo_path("github.com/gizlet").is_err());
        assert!(repo_path("github.com/a/b?x=1").is_err());
    }

    #[test]
    fn mirror_is_persisted_and_can_be_reset_without_reusing_cached_lists() {
        let dir = crate::apps::tests::temp("store-mirror");
        let library = Library::new(dir.clone());
        let official = Store::with_api(&library, API);
        let mirror = Store::new(&library);
        let mut preferences = sites::Preferences { store_mirror: Some("mirror.example".into()), ..sites::Preferences::default() };
        preferences.save(&dir).unwrap();
        assert_eq!(mirror.custom_api(&preferences).as_deref(), Some("https://mirror.example/api"));
        assert_ne!(mirror.featured_path(), official.featured_path());
        preferences.store_mirror = None;
        preferences.save(&dir).unwrap();
        assert_eq!(mirror.featured_path(), official.featured_path());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn cancellation_and_install_commit_are_mutually_exclusive() {
        let cancelled = DownloadControl::default();
        cancelled.cancel();
        assert_eq!(cancelled.begin_install(), Err(Error::Cancelled));

        let installing = DownloadControl::default();
        installing.begin_install().unwrap();
        installing.cancel();
        assert!(!installing.cancelled());
        assert!(!installing.can_cancel());
    }

    #[test]
    fn can_cancel_while_another_store_process_holds_the_lock() {
        let dir = crate::apps::tests::temp("store-lock-cancel");
        let library = Library::new(dir.clone());
        let store = Store::with_api(&library, API);
        let held = store.lock(&library).unwrap();
        let control = DownloadControl::default();
        let waiting = store.with_control(control.clone());
        let (send, receive) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            send.send(waiting.lock(&library).map(|_| ())).unwrap();
        });
        assert!(matches!(receive.recv_timeout(Duration::from_millis(200)), Err(std::sync::mpsc::RecvTimeoutError::Timeout)));
        control.cancel();
        let result = receive.recv_timeout(Duration::from_secs(2));
        drop(held);
        worker.join().unwrap();
        assert_eq!(result.unwrap(), Err(Error::Cancelled));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn picks_localized_names() {
        let names = BTreeMap::from([("zh-CN".to_string(), "吃吃吃".to_string())]);
        assert_eq!(localized(&names, "zh-CN"), Some("吃吃吃"));
        assert_eq!(localized(&names, "zh-TW"), Some("吃吃吃"));
        assert_eq!(localized(&names, "en"), None);
    }

    #[test]
    fn reads_api_summaries() {
        let s: Summary = serde_json::from_str(r##"{"repo":"github.com/a/b","id":"dev.a.b","name":"B","names":{"zh-CN":"乙"},"description":null,"kind":"app","category":"game","color":"#c8553d","device_icon_url":"https://gizlet.io/assets/x/~device/icon.png","rating":{"average":4.5,"count":2},"visibility":"unlisted","extra":1}"##).unwrap();
        assert_eq!(s.name_for("zh-CN"), "乙");
        assert_eq!(s.rgb(), Some([0xc8, 0x55, 0x3d]));
        assert!(s.is_unlisted());
        assert!(!s.is_service());
    }

    #[test]
    fn prunes_the_least_recently_used() {
        let dir = std::env::temp_dir().join(format!("gizlet-store-prune-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for (i, name) in ["old.png", "mid.png", "new.png"].iter().enumerate() {
            let path = dir.join(name);
            fs::write(&path, vec![0u8; 100]).unwrap();
            File::options().write(true).open(&path).unwrap().set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1000 + i as u64)).unwrap();
        }
        prune(&dir, 200);
        assert!(!dir.join("old.png").exists());
        assert!(dir.join("mid.png").exists() && dir.join("new.png").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_install_cut_short_is_recorded_or_dropped() {
        use crate::apps::tests::{manifest, package, temp};
        let dir = temp("store-pending");
        let library = Library::new(dir.join("prefix"));
        let store = Store::with_api(&library, "http://127.0.0.1:9");
        let id = "dev.example.hello";
        let origin = |version: &str| Origin { repo: "github.com/a/b".into(), category: None, repository_id: Some(7), version: version.into(), tag: format!("v{version}"), sha256: "0".repeat(64) };
        let journal = |origin: Option<Origin>| {
            let before = install_stamp(&library, id);
            write_atomic(&store.pending_path(), &serde_json::to_vec(&Pending { id: id.into(), origin, before }).unwrap()).unwrap();
        };
        let pkg = package(&dir, &manifest(id, &apps::device_target()), &[]);
        // Cut short before the package was committed: nothing is recorded.
        journal(Some(origin("0.1.0")));
        drop(store.lock(&library).unwrap());
        assert!(store.origins().is_empty());
        assert!(!store.pending_path().exists());
        // Cut short after: the origin is recorded.
        journal(Some(origin("0.1.0")));
        library.install(&pkg).unwrap();
        drop(store.lock(&library).unwrap());
        assert_eq!(store.origin(id), Some(origin("0.1.0")));
        assert!(!store.pending_path().exists());
        // An update that never landed leaves the recorded origin.
        journal(Some(origin("0.2.0")));
        drop(store.lock(&library).unwrap());
        assert_eq!(store.origin(id), Some(origin("0.1.0")));
        // A file installed over it, cut short after it landed: the Store no longer updates it.
        journal(None);
        std::thread::sleep(Duration::from_millis(20));
        library.install(&pkg).unwrap();
        drop(store.lock(&library).unwrap());
        assert_eq!(store.origin(id), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn origins_survive_and_guard_updates() {
        let prefix = std::env::temp_dir().join(format!("gizlet-store-origin-{}", std::process::id()));
        let _ = fs::remove_dir_all(&prefix);
        let library = Library::new(prefix.clone());
        let store = Store::with_api(&library, "http://127.0.0.1:9");
        let origin = Origin { repo: "github.com/a/b".into(), category: None, repository_id: Some(42), version: "1.0.0".into(), tag: "v1.0.0".into(), sha256: "0".repeat(64) };
        store.set_origin("dev.a.b", Some(origin.clone())).unwrap();
        assert_eq!(Store::with_api(&library, API).origin("dev.a.b"), Some(origin));
        store.set_origin("dev.a.b", None).unwrap();
        assert!(store.origins().is_empty());
        let _ = fs::remove_dir_all(&prefix);
    }

    #[test]
    fn a_page_names_its_developer_and_where_to_follow_them() {
        let d: Detail = serde_json::from_str(r##"{
            "repo": "github.com/o/b", "id": "dev.o.b", "name": "B", "description": null, "kind": "app", "category": "game",
            "color": null, "license": null, "device_icon_url": null, "device_cover_url": null, "version": "1.0.0", "updated_at": null,
            "likes": 12, "comments": 3, "share_url": "https://gizlet.io/github.com/o/b", "visibility": "published",
            "owner": "o", "links": { "discord": "https://discord.gg/b", "website": "https://b.example/" },
            "developer": { "login": "o", "name": "O Games", "bio": "Small games.", "kind": "organization", "followers": 7,
                "github_url": "https://github.com/o", "page_url": "https://gizlet.io/github.com/o", "avatar_url": "https://gizlet.io/assets/developers/github.com/o/0123456789abcdef.png",
                "links": [{ "kind": "website", "name": "Website", "url": "https://www.b.example", "shown": "b.example" }, { "kind": "x", "name": "X", "url": "https://x.com/o", "shown": "x.com/o" }] }
        }"##).unwrap();
        assert_eq!((d.summary.likes, d.summary.comments), (12, 3));
        assert!(d.summary.is_unlisted());
        let dev = d.developer.as_ref().unwrap();
        assert_eq!(dev.display_name(), "O Games");
        let links = d.follow_links();
        let kinds: Vec<&str> = links.iter().map(|l| l.kind.as_str()).collect();
        // Its page first, then GitHub, its own links in the store's order, then the developer's
        // that it does not repeat (www. and a trailing slash are the same site).
        assert_eq!(kinds, ["community", "github", "website", "discord", "x"]);
        assert_eq!(links[0].url, "https://gizlet.io/github.com/o/b");
        assert_eq!(links[2].shown, "b.example");

        // Hosts are compared without case, paths with it: /Game and /game can be different pages.
        let mut cased = d.clone();
        cased.links = BTreeMap::from([("website".into(), "https://WWW.Example.com/Game".into())]);
        cased.developer.as_mut().unwrap().links = vec![
            Link { kind: "website".into(), url: "https://example.com/Game/".into(), ..Default::default() },
            Link { kind: "itch".into(), url: "https://example.com/game".into(), ..Default::default() },
        ];
        let urls: Vec<String> = cased.follow_links().into_iter().map(|l| l.url).collect();
        assert_eq!(urls[2..], ["https://WWW.Example.com/Game".to_string(), "https://example.com/game".to_string()]);

        // A server from before developers: the page still parses, and offers what it has.
        let old: Detail = serde_json::from_str(r##"{"repo": "github.com/o/c", "id": "dev.o.c", "name": "C", "description": null, "category": null,
            "color": null, "license": null, "device_icon_url": null, "device_cover_url": null, "version": null, "updated_at": null}"##).unwrap();
        assert!(old.developer.is_none());
        assert!(old.follow_links().is_empty());
    }
}
