//! Looks up the device's public UDP endpoint, IP region and Gizlet origin.
//!
//! Public IP and endpoint discovery races public RFC 5389 STUN servers in
//! parallel and maps the discovered IP to a 2-letter ISO region offline using
//! the embedded RIR allocation table (`rir_geoip`). The official mirror table
//! is fetched by racing IP-literal DoH resolvers (`223.5.5.5` and `1.1.1.1`) in
//! parallel. A complete answer is kept until the device's connections or
//! addresses change, or for at most [`MAX_AGE`] (10 minutes), as the router's
//! public address can change behind them. An incomplete answer, as while the
//! network comes up or STUN fails, keeps the last known region (if any) without
//! carrying a stale UDP endpoint and retries after [`RETRY`].

use crate::network;
pub use crate::region_timezones::time_zone_for_region;
use serde::{Deserialize, Serialize};
use std::process::{Child, Command, Stdio};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc, Mutex, OnceLock,
};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{
    collections::BTreeMap,
    fs, io,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
};

pub const CANONICAL: &str = "https://gizlet.io";
pub const DEFAULT_HOST: &str = "gizlet.io";
pub const MIRROR_ENV: &str = "GIZLET_MIRROR";
const TXT_HOST: &str = "sites.gizlet.io";
/// Total budget for racing the configured STUN servers in parallel.
const STUN_TIMEOUT: Duration = Duration::from_secs(3);
/// How soon an incomplete lookup is tried again on the same network.
pub const RETRY: Duration = Duration::from_secs(30);
/// How long a complete public-endpoint lookup holds on the same network.
pub const MAX_AGE: Duration = Duration::from_secs(10 * 60);
const MIRRORS_MAX_AGE: Duration = Duration::from_secs(60 * 60);
const RESOLVERS: [&str; 2] = [
    "https://223.5.5.5/resolve?name=sites.gizlet.io&type=TXT",
    "https://1.1.1.1/dns-query?name=sites.gizlet.io&type=TXT",
];
const TERRITORIES: &str = include_str!("territories.tsv");

#[derive(Clone, Deserialize, Serialize)]
pub struct Selection {
    pub ip: Option<IpAddr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<SocketAddr>,
    pub region: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stun_server: Option<String>,
    #[serde(skip)]
    mirrors: MirrorTable,
    /// The [`network::key`] of the network this was looked up on.
    network: u64,
    /// The IP, its location and the mirror table were all found.
    complete: bool,
    checked: SystemTime,
}

impl Selection {
    pub fn mirrors(&self) -> &MirrorTable {
        &self.mirrors
    }

    /// The IANA time zone for the detected IP region, when known.
    pub fn time_zone(&self) -> Option<&'static str> {
        self.region.as_deref().and_then(time_zone_for_region)
    }

    /// Was looked up on the network `network` identifies.
    pub fn is_on(&self, network: u64) -> bool {
        self.network == network
    }

    /// Still describes the network `network` identifies.
    pub fn holds_on(&self, network: u64) -> bool {
        self.is_on(network)
            && self.checked.elapsed().is_ok_and(|age| age < if self.complete { MAX_AGE } else { RETRY })
    }

    fn path(prefix: &Path) -> PathBuf {
        prefix.join("device/settings/site-location.json")
    }

    #[cfg(test)]
    fn host(&self) -> &str {
        self.mirrors.host(self.region.as_deref())
    }

    #[cfg(test)]
    fn origin(&self) -> String {
        format!("https://{}", self.host())
    }
}

/// Device-wide region and official site choices.
#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Preferences {
    pub region: Option<String>,
    pub mirror: Option<String>,
}

impl Preferences {
    fn path(prefix: &Path) -> PathBuf {
        prefix.join("device/settings/site.json")
    }

    pub fn load(prefix: &Path) -> Self {
        match fs::read(Self::path(prefix)) {
            Ok(bytes) => Self::parse(&bytes),
            Err(_) => Self::default(),
        }
    }

    fn parse(bytes: &[u8]) -> Self {
        let mut saved: Self = serde_json::from_slice(bytes).unwrap_or_default();
        saved.region = saved.region.as_deref()
            .filter(|code| regions().any(|(known, _, _)| known.eq_ignore_ascii_case(code)))
            .map(str::to_ascii_lowercase);
        saved.mirror = saved.mirror.as_deref().and_then(saved_domain);
        saved
    }

    pub fn save(&self, prefix: &Path) -> io::Result<()> {
        let path = Self::path(prefix);
        let _guard = lock_file(&path.with_extension("lock"))?;
        let res = crate::write_atomic(&path, &serde_json::to_vec(self)?);
        invalidate_site_cache();
        res
    }

    pub fn effective_region<'a>(&'a self, selection: Option<&'a Selection>) -> Option<&'a str> {
        self.region.as_deref().or_else(|| selection?.region.as_deref())
    }

    pub fn host<'a>(&'a self, mirrors: &'a MirrorTable, selection: Option<&Selection>) -> &'a str {
        match self.mirror.as_deref() {
            Some(host) if mirrors.is_official(host) => host,
            Some(_) => DEFAULT_HOST,
            None => mirrors.host(self.effective_region(selection)),
        }
    }
}

pub fn regions() -> impl Iterator<Item = (&'static str, &'static str, &'static str)> {
    TERRITORIES.lines().filter_map(|line| {
        let (code, names) = line.split_once('\t')?;
        let (chinese, english) = names.split_once('\t')?;
        Some((code, chinese, english))
    })
}

fn saved_domain(domain: &str) -> Option<String> {
    mirror_domain(domain).filter(|host| !host.is_empty())
}

/// Parses an `http://` or `https://` site origin without path, query, fragment or userinfo.
pub fn parse_mirror_origin(input: &str) -> Option<String> {
    let trimmed = input.trim();
    let (scheme, rest) = if let Some(rest) = trimmed.get(..8).filter(|p| p.eq_ignore_ascii_case("https://")).map(|_| &trimmed[8..]) {
        ("https", rest)
    } else if let Some(rest) = trimmed.get(..7).filter(|p| p.eq_ignore_ascii_case("http://")).map(|_| &trimmed[7..]) {
        ("http", rest)
    } else {
        return None;
    };
    let authority = rest.strip_suffix('/').unwrap_or(rest);
    if authority.is_empty() || authority.bytes().any(|b| b <= 0x20 || b >= 0x7f || b"/?#@".contains(&b)) {
        return None;
    }
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let (addr, tail) = rest.split_once(']')?;
        let parsed: std::net::Ipv6Addr = addr.parse().ok()?;
        let port = match tail {
            "" => None,
            t => Some(parse_port(t.strip_prefix(':')?)?),
        };
        (format!("[{parsed}]"), port)
    } else {
        let (host, port) = match authority.split_once(':') {
            Some((h, p)) => (h, Some(parse_port(p)?)),
            None => (authority, None),
        };
        let host = host.to_ascii_lowercase();
        if host.is_empty() || host.len() > 253 {
            return None;
        }
        if host.parse::<std::net::Ipv4Addr>().is_err()
            && !host.split('.').all(|label| {
                !label.is_empty() && label.len() <= 63
                    && !label.starts_with('-') && !label.ends_with('-')
                    && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
        {
            return None;
        }
        (host, port)
    };
    Some(match port {
        Some(port) => format!("{scheme}://{host}:{port}"),
        None => format!("{scheme}://{host}"),
    })
}

fn parse_port(text: &str) -> Option<u16> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port: u16 = text.parse().ok()?;
    (port != 0).then_some(port)
}

/// The site override from `GIZLET_MIRROR`, when set to a valid `http://` or `https://` origin.
pub fn env_override() -> Option<String> {
    std::env::var(MIRROR_ENV).ok().and_then(|value| parse_mirror_origin(&value))
}

/// The scheme, host and port of a URL: `https://gizlet.io` of `https://gizlet.io/api`.
pub fn origin_of(url: &str) -> &str {
    let start = url.find("://").map_or(0, |i| i + 3);
    let end = url[start..].find(['/', '?', '#']).map_or(url.len(), |i| start + i);
    &url[..end]
}

/// Whether `url` may use plain HTTP: only when `GIZLET_MIRROR` itself is an `http://` origin and matches `url`.
pub fn allow_plain_http(url: &str) -> bool {
    env_override().is_some_and(|origin| origin.starts_with("http://") && origin_of(url) == origin)
}

fn lock_file(path: &Path) -> io::Result<fs::File> {
    fs::create_dir_all(path.parent().unwrap())?;
    let file = fs::OpenOptions::new().write(true).create(true).truncate(false).open(path)?;
    file.lock()?;
    Ok(file)
}

/// A Gizlet site origin usable by first-party clients.
#[derive(Clone)]
pub struct OfficialSite {
    origin: String,
    mirrors: MirrorTable,
}

impl OfficialSite {
    pub fn host(&self) -> &str {
        self.origin.strip_prefix("https://").unwrap_or(&self.origin)
    }

    pub fn origin(&self) -> String {
        self.origin.clone()
    }

    /// Returns the canonical origin (`https://gizlet.io`) when this site is a
    /// non-canonical official mirror and no explicit `GIZLET_MIRROR` override is active.
    pub fn canonical_fallback(&self) -> Option<&'static str> {
        if env_override().is_some() {
            return None;
        }
        if self.origin.starts_with("https://") && self.origin != CANONICAL {
            Some(CANONICAL)
        } else {
            None
        }
    }

    /// Whether `origin` is this official site, `https://gizlet.io`, or a listed official mirror.
    pub fn is_official_origin(&self, origin: &str) -> bool {
        if origin == self.origin || origin == CANONICAL {
            return true;
        }
        origin
            .strip_prefix("https://")
            .is_some_and(|host| !host.contains('/') && self.mirrors.is_official(host))
    }

    pub fn asset_path<'a>(&self, url: &'a str) -> Option<&'a str> {
        let (host, path) = url.strip_prefix("https://")?.split_once('/')?;
        if !self.mirrors.is_official(host) || !path.starts_with("assets/") {
            return None;
        }
        url.get("https://".len() + host.len()..)
    }
}

struct CachedSite {
    prefix: PathBuf,
    env_override: Option<String>,
    online: bool,
    network: u64,
    epoch: u64,
    stamps: [Option<(SystemTime, u64)>; 3],
    checked_at: network::BootInstant,
    /// Underlying selection / mirror freshness window `(not_before, expires_at)` in wall time.
    /// `None` for env overrides or offline snapshots that have no timed selection.
    valid_window: Option<(SystemTime, SystemTime)>,
    site: OfficialSite,
}

impl CachedSite {
    fn within_validity(&self, wall_now: SystemTime) -> bool {
        match self.valid_window {
            None => true,
            Some((not_before, expires_at)) => wall_now >= not_before && wall_now < expires_at,
        }
    }
}

fn selection_valid_window(
    selection: Option<&Selection>,
    mirror_stamp: Option<(SystemTime, u64)>,
) -> Option<(SystemTime, SystemTime)> {
    let sel = selection?;
    let ttl = if sel.complete { MAX_AGE } else { RETRY };
    let sel_exp = sel.checked.checked_add(ttl)?;
    let expires_at = if sel.complete {
        match mirror_stamp.and_then(|(mtime, _)| mtime.checked_add(MIRRORS_MAX_AGE)) {
            Some(mirror_exp) => sel_exp.min(mirror_exp),
            None => SystemTime::UNIX_EPOCH,
        }
    } else {
        sel_exp
    };
    Some((sel.checked, expires_at))
}

static SITE_CACHE: OnceLock<Mutex<Option<CachedSite>>> = OnceLock::new();
const SITE_CACHE_TTL: Duration = Duration::from_secs(5);

pub fn invalidate_site_cache() {
    if let Some(lock) = SITE_CACHE.get() {
        if let Ok(mut guard) = lock.lock() {
            *guard = None;
        }
    }
}

fn file_mtime_len(path: &Path) -> Option<(SystemTime, u64)> {
    let m = fs::metadata(path).ok()?;
    Some((m.modified().ok()?, m.len()))
}

fn site_file_stamps(prefix: &Path) -> [Option<(SystemTime, u64)>; 3] {
    [
        file_mtime_len(&Preferences::path(prefix)),
        file_mtime_len(&Selection::path(prefix)),
        file_mtime_len(&MirrorTable::path(prefix)),
    ]
}

pub fn current(prefix: &Path) -> OfficialSite {
    let env_url = env_override();
    let stamps = site_file_stamps(prefix);
    let epoch = network::epoch();
    let now = network::BootInstant::now();
    let wall_now = SystemTime::now();
    let cache = SITE_CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock() {
        if let Some(entry) = guard.as_ref() {
            if entry.prefix == prefix
                && entry.env_override == env_url
                && entry.epoch == epoch
                && entry.stamps == stamps
                && now.saturating_duration_since(entry.checked_at) < SITE_CACHE_TTL
                && entry.within_validity(wall_now)
            {
                return entry.site.clone();
            }
        }
    }
    if let Some(origin) = env_url.clone() {
        let site = OfficialSite { origin, mirrors: MirrorTable::cached(prefix) };
        if let Ok(mut guard) = cache.lock() {
            *guard = Some(CachedSite {
                prefix: prefix.to_path_buf(),
                env_override: env_url,
                online: false,
                network: 0,
                epoch,
                stamps,
                checked_at: now,
                valid_window: None,
                site: site.clone(),
            });
        }
        return site;
    }
    let links = network::links();
    #[cfg(unix)]
    let usb_online = crate::relay_status::read().is_some_and(|r| r.connected && r.sharing);
    #[cfg(not(unix))]
    let usb_online = false;
    let online = !links.is_empty() || !network::SUPPORTED || usb_online;
    let net_key = network::key(&links);
    if let Ok(mut guard) = cache.lock() {
        if let Some(entry) = guard.as_mut() {
            if entry.prefix == prefix
                && entry.env_override.is_none()
                && entry.online == online
                && entry.network == net_key
                && entry.epoch == epoch
                && entry.stamps == stamps
                && entry.within_validity(wall_now)
            {
                entry.checked_at = now;
                return entry.site.clone();
            }
        }
    }
    let selection = online.then(|| selection_on(prefix, net_key, Refresh::Cached));
    let fallback_selection = if selection.is_none() { last_known_region_selection(prefix) } else { None };
    let effective_selection = selection.as_ref().or(fallback_selection.as_ref());
    let mirrors = effective_selection.map(|source| source.mirrors().clone())
        .unwrap_or_else(|| MirrorTable::cached(prefix));
    let preferences = Preferences::load(prefix);
    let host = preferences.host(&mirrors, effective_selection);
    let site = OfficialSite { origin: format!("https://{host}"), mirrors };
    publish(prefix, &site.origin);
    publish_endpoint(prefix, selection.as_ref(), net_key);
    let stamps = site_file_stamps(prefix);
    let valid_window = selection_valid_window(selection.as_ref(), stamps[2]);
    if let Ok(mut guard) = cache.lock() {
        *guard = Some(CachedSite {
            prefix: prefix.to_path_buf(),
            env_override: None,
            online,
            network: net_key,
            epoch,
            stamps,
            checked_at: network::BootInstant::now(),
            valid_window,
            site: site.clone(),
        });
    }
    site
}

/// Where root publishes the device's effective origin, 0644, for programs
/// without root and without a broker to ask: services' `gizlet network site`.
pub const PUBLISHED: &str = "/run/gizlet/site";

/// Where root publishes the device's latest STUN-discovered public endpoint,
/// 0644 JSON, so background services can reuse it without re-querying STUN.
pub const PUBLISHED_ENDPOINT: &str = "/run/gizlet/public-endpoint.json";

/// Public endpoint snapshot shared across processes on the device.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct PublishedEndpoint {
    pub endpoint: SocketAddr,
    pub ip: IpAddr,
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    pub network: u64,
    pub checked_at: u64,
}

impl PublishedEndpoint {
    fn from_selection(selection: &Selection) -> Option<Self> {
        let endpoint = selection.endpoint?;
        let checked_at = selection.checked.duration_since(UNIX_EPOCH).ok()?.as_secs();
        Some(Self {
            endpoint,
            ip: endpoint.ip(),
            port: endpoint.port(),
            region: selection.region.clone(),
            server: selection.stun_server.clone(),
            network: selection.network,
            checked_at,
        })
    }

    /// Whether this published snapshot is fresher than [`MAX_AGE`] at `now`.
    pub fn is_fresh(&self, now: SystemTime) -> bool {
        let checked = UNIX_EPOCH + Duration::from_secs(self.checked_at);
        now.duration_since(checked).is_ok_and(|age| age < MAX_AGE)
    }
}

/// Publishes `origin` at [`PUBLISHED`] when root works out Gizlet OS's own site.
fn publish(prefix: &Path, origin: &str) {
    if crate::users::enforced() && crate::paths::is_system_data_root(prefix) {
        if let Err(e) = crate::write_readable(Path::new(PUBLISHED), format!("{origin}\n").as_bytes()) {
            eprintln!("gizlet: cannot publish the site at {PUBLISHED}: {e}");
        }
    }
}

/// Publishes the latest STUN public endpoint at [`PUBLISHED_ENDPOINT`] (0644)
/// when root works out Gizlet OS's own location. Removes a stale endpoint from a
/// different network or one older than [`MAX_AGE`] when no fresh endpoint was
/// discovered.
fn publish_endpoint(prefix: &Path, selection: Option<&Selection>, current_network: u64) {
    if !(crate::users::enforced() && crate::paths::is_system_data_root(prefix)) {
        return;
    }
    let path = Path::new(PUBLISHED_ENDPOINT);
    let now = SystemTime::now();
    if let Some(published) = selection.and_then(PublishedEndpoint::from_selection) {
        if published.is_fresh(now) {
            if let Ok(bytes) = serde_json::to_vec(&published) {
                if let Err(e) = crate::write_readable(path, &bytes) {
                    eprintln!("gizlet: cannot publish the public endpoint at {PUBLISHED_ENDPOINT}: {e}");
                }
            }
            return;
        }
    }
    if let Some(existing) = read_published_endpoint_raw(path) {
        if existing.network != current_network || !existing.is_fresh(now) {
            let _ = fs::remove_file(path);
        }
    } else if path.exists() {
        let _ = fs::remove_file(path);
    }
}

fn read_published_endpoint_raw(path: &Path) -> Option<PublishedEndpoint> {
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Publishes the site at [`PUBLISHED`] and any cached endpoint at
/// [`PUBLISHED_ENDPOINT`] from what this device chose before, without asking the
/// network, so services find them from the start of a boot.
pub fn publish_cached(prefix: &Path) {
    if env_override().is_some() {
        return;
    }
    let links = network::links();
    let net_key = network::key(&links);
    let selection = cached_on(prefix, net_key);
    let fallback_selection = if selection.is_none() { last_known_region_selection(prefix) } else { None };
    let effective_selection = selection.as_ref().or(fallback_selection.as_ref());
    let mirrors = effective_selection.map(|source| source.mirrors().clone()).unwrap_or_else(|| MirrorTable::cached(prefix));
    let preferences = Preferences::load(prefix);
    let host = preferences.host(&mirrors, effective_selection);
    publish(prefix, &format!("https://{host}"));
    publish_endpoint(prefix, selection.as_ref(), net_key);
}

/// `gizlet network site` for a program without root and without a broker:
/// the origin root published, if it has.
pub fn published() -> Option<String> {
    let text = fs::read_to_string(PUBLISHED).ok()?;
    let origin = text.trim();
    origin.starts_with("https://").then(|| origin.to_string())
}

/// Reads the shared public endpoint published at [`PUBLISHED_ENDPOINT`],
/// returning `None` when absent, unreadable, or older than [`MAX_AGE`].
pub fn published_endpoint() -> Option<PublishedEndpoint> {
    let ep = read_published_endpoint_raw(Path::new(PUBLISHED_ENDPOINT))?;
    ep.is_fresh(SystemTime::now()).then_some(ep)
}

/// Reads the saved public endpoint from `<prefix>/device/settings/site-location.json`
/// if it belongs to `network` and is fresher than [`MAX_AGE`] (without issuing a new STUN probe).
pub fn cached_endpoint_on(prefix: &Path, network: u64) -> Option<PublishedEndpoint> {
    let bytes = fs::read(Selection::path(prefix)).ok()?;
    let selection: Selection = serde_json::from_slice(&bytes).ok()?;
    if !selection.is_on(network)
        || !selection.checked.elapsed().is_ok_and(|age| age < MAX_AGE)
    {
        return None;
    }
    PublishedEndpoint::from_selection(&selection)
}

/// Reads the saved public endpoint for the device's current network from
/// `<prefix>/device/settings/site-location.json` (without issuing a new STUN probe).
pub fn cached_endpoint(prefix: &Path) -> Option<PublishedEndpoint> {
    let links = network::links();
    #[cfg(unix)]
    let usb_online = crate::relay_status::read().is_some_and(|r| r.connected && r.sharing);
    #[cfg(not(unix))]
    let usb_online = false;
    if links.is_empty() && network::SUPPORTED && !usb_online {
        return None;
    }
    cached_endpoint_on(prefix, network::key(&links))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Refresh {
    Cached,
    Mirrors,
}

fn normalize_region_code(code: &str) -> Option<String> {
    let trimmed = code.trim();
    if trimmed.len() == 2 && trimmed.bytes().all(|b| b.is_ascii_alphabetic()) {
        Some(trimmed.to_ascii_lowercase())
    } else {
        None
    }
}

fn load_saved(prefix: &Path) -> Option<Selection> {
    let bytes = fs::read(Selection::path(prefix)).ok()?;
    let mut selection: Selection = serde_json::from_slice(&bytes).ok()?;
    selection.region = selection.region.as_deref().and_then(normalize_region_code);
    Some(selection)
}

/// Returns a non-holding `Selection` carrying only the last persisted region and
/// cached mirror table (no stale IP or UDP endpoint), so offline boots and
/// network transitions keep the previous region until a fresh STUN probe runs.
pub fn last_known_region_selection(prefix: &Path) -> Option<Selection> {
    let region = load_saved(prefix)?.region?;
    Some(Selection {
        ip: None,
        endpoint: None,
        region: Some(region),
        stun_server: None,
        mirrors: MirrorTable::cached(prefix),
        network: 0,
        complete: false,
        checked: UNIX_EPOCH,
    })
}

pub fn cached_on(prefix: &Path, network: u64) -> Option<Selection> {
    let mut selection = load_saved(prefix)?;
    if !selection.holds_on(network) {
        return None;
    }
    let (mirrors, fresh) = MirrorTable::read(&MirrorTable::path(prefix)).unwrap_or_default();
    if !fresh && selection.complete {
        return None;
    }
    selection.mirrors = mirrors;
    Some(selection)
}

pub fn selection_on(prefix: &Path, network: u64, refresh: Refresh) -> Selection {
    selection_on_with(prefix, network, refresh, discover_mirrors, lookup_stun_address)
}

fn selection_on_with(
    prefix: &Path,
    network: u64,
    refresh: Refresh,
    discover: impl FnOnce() -> Option<MirrorTable> + Send,
    lookup: impl FnOnce() -> Address,
) -> Selection {
    if let Some(selection) = (refresh == Refresh::Cached).then(|| cached_on(prefix, network)).flatten() {
        return selection;
    }
    let path = Selection::path(prefix);
    let _guard = lock_file(&path.with_extension("lock"));
    if let Some(selection) = (refresh == Refresh::Cached).then(|| cached_on(prefix, network)).flatten() {
        return selection;
    }
    let previous = load_saved(prefix);
    let selection = thread::scope(|scope| {
        let mirrors = scope.spawn(|| MirrorTable::refresh(prefix, refresh == Refresh::Mirrors, discover));
        let address = lookup();
        let (mirrors, mirrors_current) = mirrors.join().unwrap();
        select_with_previous(address, network, mirrors, mirrors_current, previous.as_ref())
    });
    if let Err(error) = serde_json::to_vec(&selection).map_err(io::Error::from)
        .and_then(|bytes| crate::write_atomic(&path, &bytes))
    {
        eprintln!("Gizlet network location cache: {error}");
    } else {
        invalidate_site_cache();
    }
    publish_endpoint(prefix, Some(&selection), network);
    selection
}

#[cfg(test)]
fn select(address: Address, network: u64, mirrors: MirrorTable, mirrors_current: bool) -> Selection {
    select_with_previous(address, network, mirrors, mirrors_current, None)
}

fn select_with_previous(
    address: Address,
    network: u64,
    mirrors: MirrorTable,
    mirrors_current: bool,
    previous: Option<&Selection>,
) -> Selection {
    let fresh_region = address.country_code.as_deref().and_then(normalize_region_code);
    let complete = address.ip.is_some() && fresh_region.is_some() && mirrors_current;
    let region = fresh_region.or_else(|| previous.and_then(|prev| prev.region.clone()));
    Selection {
        ip: address.ip,
        endpoint: address.endpoint,
        region,
        stun_server: address.stun_server,
        mirrors,
        network,
        complete,
        checked: SystemTime::now(),
    }
}

fn lookup_stun_address() -> Address {
    let Some(res) = crate::stun::probe(STUN_TIMEOUT, |ip| crate::rir_geoip::lookup(ip).is_some()) else {
        return Address::default();
    };
    address_from_stun(res)
}

fn address_from_stun(res: crate::stun::ProbeResult) -> Address {
    let ip = res.endpoint.ip();
    let country_code = crate::rir_geoip::lookup(ip).map(str::to_owned);
    Address {
        ip: Some(ip),
        endpoint: Some(res.endpoint),
        country_code,
        stun_server: Some(res.server),
    }
}

type ChildList = Mutex<Vec<Arc<Mutex<Option<Child>>>>>;

fn discover_mirrors() -> Option<MirrorTable> {
    let cancelled = AtomicBool::new(false);
    let children: ChildList = Mutex::new(Vec::new());
    race_mirrors(
        &RESOLVERS,
        |url| request_cancellable::<DnsResponse>(url, "application/dns-json", &cancelled, &children)?.mirrors(),
        || {
            cancelled.store(true, Ordering::Release);
            if let Ok(list) = children.lock() {
                for slot in list.iter() {
                    if let Ok(mut guard) = slot.lock() {
                        if let Some(child) = guard.as_mut() {
                            let _ = child.kill();
                        }
                    }
                }
            }
        },
    )
}

fn race_mirrors<F, C>(resolvers: &[&str], fetch: F, cancel: C) -> Option<MirrorTable>
where
    F: Fn(&str) -> Option<MirrorTable> + Sync,
    C: Fn(),
{
    if resolvers.is_empty() {
        return None;
    }
    thread::scope(|scope| {
        let (tx, rx) = mpsc::channel();
        for &url in resolvers {
            let tx = tx.clone();
            let fetch = &fetch;
            scope.spawn(move || {
                let _ = tx.send(fetch(url));
            });
        }
        drop(tx);
        for res in rx {
            if let Some(table) = res {
                cancel();
                return Some(table);
            }
        }
        None
    })
}

fn request_cancellable<T: serde::de::DeserializeOwned>(
    url: &str,
    accept: &str,
    cancelled: &AtomicBool,
    children: &ChildList,
) -> Option<T> {
    use std::io::Read;

    if cancelled.load(Ordering::Acquire) {
        return None;
    }
    let mut cmd = Command::new("curl");
    cmd.args([
        "-q", "-fsS", "--proto", "=https", "--connect-timeout", "2",
        "--max-time", "3", "--max-filesize", "32768",
        "-H", &format!("Accept: {accept}"), "--", url,
    ]);
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = crate::process::isolate_child(&mut cmd).spawn().ok()?;
    let stdout = child.stdout.take()?;
    let slot = Arc::new(Mutex::new(Some(child)));
    {
        let mut list = children.lock().ok()?;
        if cancelled.load(Ordering::Acquire) {
            if let Some(mut c) = slot.lock().ok()?.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
            return None;
        }
        list.push(Arc::clone(&slot));
    }
    let mut buf = Vec::new();
    let read_ok = stdout.take(32_769).read_to_end(&mut buf).is_ok() && buf.len() <= 32_768;
    let status = slot.lock().ok().and_then(|mut guard| guard.take()).and_then(|mut c| c.wait().ok());
    if !read_ok || !status.is_some_and(|s| s.success()) {
        return None;
    }
    serde_json::from_slice(&buf).ok()
}

#[derive(Default)]
struct Address {
    ip: Option<IpAddr>,
    endpoint: Option<SocketAddr>,
    country_code: Option<String>,
    stun_server: Option<String>,
}

#[derive(Deserialize)]
struct DnsResponse {
    #[serde(rename = "Status")]
    status: u16,
    #[serde(rename = "TC", default)]
    truncated: bool,
    #[serde(rename = "Answer", default)]
    answers: Vec<Answer>,
}

#[derive(Deserialize)]
struct Answer {
    name: String,
    #[serde(rename = "type")]
    kind: u16,
    data: String,
}

#[derive(Clone, Default)]
pub struct MirrorTable {
    text: String,
    domains: BTreeMap<String, String>,
}

impl MirrorTable {
    fn parse(text: String) -> Option<Self> {
        let mut domains = BTreeMap::new();
        for entry in text.split([',', ';', '\n']).map(str::trim).filter(|entry| !entry.is_empty()) {
            let (code, domain) = entry.split_once(':')?;
            let code = code.trim().to_ascii_lowercase();
            if code.len() != 2 || !code.bytes().all(|byte| byte.is_ascii_lowercase()) {
                return None;
            }
            if domains.insert(code, mirror_domain(domain)?).is_some() {
                return None;
            }
        }
        Some(Self { text, domains })
    }

    fn host(&self, region: Option<&str>) -> &str {
        region.and_then(|region| self.domains.get(region)).map(String::as_str)
            .filter(|host| !host.is_empty()).unwrap_or(DEFAULT_HOST)
    }

    pub fn is_official(&self, host: &str) -> bool {
        host == DEFAULT_HOST || (!host.is_empty() && self.domains.values().any(|domain| domain == host))
    }

    pub fn hosts(&self) -> Vec<&str> {
        let mut hosts: Vec<_> = self.domains.values().map(String::as_str)
            .filter(|host| !host.is_empty() && *host != DEFAULT_HOST).collect();
        hosts.sort_unstable();
        hosts.dedup();
        hosts.insert(0, DEFAULT_HOST);
        hosts
    }

    fn path(prefix: &Path) -> PathBuf {
        prefix.join("device/settings/mirrors.txt")
    }

    fn read(path: &Path) -> Option<(Self, bool)> {
        use std::io::Read;

        let file = fs::File::open(path).ok()?;
        let fresh = file.metadata().ok().and_then(|meta| meta.modified().ok())
            .and_then(|modified| SystemTime::now().duration_since(modified).ok())
            .is_some_and(|age| age < MIRRORS_MAX_AGE);
        let mut text = String::new();
        file.take(32_769).read_to_string(&mut text).ok()?;
        if text.len() > 32_768 {
            return None;
        }
        Some((Self::parse(text)?, fresh))
    }

    pub fn cached(prefix: &Path) -> Self {
        Self::read(&Self::path(prefix)).map(|(table, _)| table).unwrap_or_default()
    }

    fn refresh(prefix: &Path, force: bool, discover: impl FnOnce() -> Option<Self>) -> (Self, bool) {
        let path = Self::path(prefix);
        let (cached, fresh) = Self::read(&path).unwrap_or_default();
        if fresh && !force {
            return (cached, true);
        }
        let Some(table) = discover() else { return (cached, false) };
        if let Err(error) = crate::write_atomic(&path, table.text.as_bytes()) {
            eprintln!("Gizlet mirror cache: {error}");
        }
        (table, true)
    }
}

impl DnsResponse {
    fn mirrors(&self) -> Option<MirrorTable> {
        if self.status != 0 || self.truncated {
            return None;
        }
        let mut records = self.answers.iter().filter(|answer| {
            answer.kind == 16 && answer.name.trim_end_matches('.').eq_ignore_ascii_case(TXT_HOST)
        });
        let record = &records.next()?.data;
        if records.next().is_some() {
            return None;
        }
        // DoH JSON returns the TXT record as DNS presentation text. Joining the
        // quoted strings preserves tables split across 255-byte TXT segments.
        let table = if record.starts_with('"') {
            let mut table = String::new();
            let mut remaining = record.as_str();
            while let Some(chunk) = remaining.strip_prefix('"') {
                let (part, rest) = chunk.split_once('"')?;
                table.push_str(part);
                remaining = rest.trim_start();
            }
            if !remaining.is_empty() {
                return None;
            }
            table
        } else {
            record.clone()
        };
        MirrorTable::parse(table)
    }
}

pub fn mirror_domain(input: &str) -> Option<String> {
    let domain = input.trim().to_ascii_lowercase();
    if domain.is_empty() {
        return Some(domain);
    }
    if domain.len() > 253 || !domain.contains('.') || !domain.split('.').all(|label| {
        !label.is_empty() && label.len() <= 63 &&
            !label.starts_with('-') && !label.ends_with('-') &&
            label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    }) || !domain.rsplit('.').next().is_some_and(|label| label.bytes().any(|byte| byte.is_ascii_alphabetic())) {
        return None;
    }
    Some(domain)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mirrors(text: &str) -> MirrorTable {
        MirrorTable::parse(text.into()).unwrap()
    }

    #[test]
    fn the_clock_can_read_the_shared_zone_without_waiting_for_a_lookup() {
        let prefix = crate::testing::temp("location-cache");
        let network = 42;
        let (table, fresh) = MirrorTable::refresh(&prefix, true, || Some(mirrors("cn: gizlet.cc")));
        let address = Address {
            ip: "114.114.114.114".parse().ok(),
            endpoint: "114.114.114.114:54321".parse().ok(),
            country_code: Some("CN".into()),
            stun_server: Some("stun.miwifi.com:3478".into()),
        };
        let mut selection = select(address, network, table, fresh);
        let path = Selection::path(&prefix);
        crate::write_atomic(&path, &serde_json::to_vec(&selection).unwrap()).unwrap();
        let cached = cached_on(&prefix, network).unwrap();
        assert_eq!(cached.time_zone(), Some("Asia/Shanghai"));
        assert_eq!(cached.host(), "gizlet.cc");
        assert_eq!(cached.endpoint, "114.114.114.114:54321".parse().ok());
        let saved_ep = cached_endpoint_on(&prefix, network).unwrap();
        assert_eq!(saved_ep.endpoint, "114.114.114.114:54321".parse().unwrap());
        assert_eq!(saved_ep.region.as_deref(), Some("cn"));
        assert_eq!(saved_ep.server.as_deref(), Some("stun.miwifi.com:3478"));
        assert_eq!(cached_endpoint_on(&prefix, network + 1), None);
        assert!(cached_on(&prefix, network + 1).is_none());
        // Legacy cache entries written without `endpoint`/`stun_server` and with
        // an explicit `time_zone: null` field still deserialize and derive the
        // zone from `region`.
        let mut legacy: serde_json::Value = serde_json::to_value(&selection).unwrap();
        legacy.as_object_mut().unwrap().remove("endpoint");
        legacy.as_object_mut().unwrap().remove("stun_server");
        legacy["time_zone"] = serde_json::Value::Null;
        crate::write_atomic(&path, &serde_json::to_vec(&legacy).unwrap()).unwrap();
        assert_eq!(cached_on(&prefix, network).unwrap().time_zone(), Some("Asia/Shanghai"));
        assert_eq!(cached_endpoint_on(&prefix, network), None);
        selection.checked -= MAX_AGE;
        crate::write_atomic(&path, &serde_json::to_vec(&selection).unwrap()).unwrap();
        assert!(cached_on(&prefix, network).is_none());
        assert_eq!(cached_endpoint_on(&prefix, network), None);
        let _ = fs::remove_dir_all(prefix);
    }

    #[test]
    fn preferences_ignore_legacy_files_and_unknown_fields() {
        let prefix = crate::testing::temp("site-prefs");
        let table = mirrors("cn: gizlet.cc, jp: jp.gizlet.io");
        crate::write_atomic(&prefix.join("device/settings/ota-mirror"), b"gizlet.cc").unwrap();
        crate::write_atomic(&prefix.join("device/store/mirror"), b"custom.example").unwrap();
        let loaded = Preferences::load(&prefix);
        assert_eq!(loaded.region, None);
        assert_eq!(loaded.mirror, None);
        assert_eq!(loaded.host(&table, None), DEFAULT_HOST);

        // Legacy `store_mirror` in site.json is ignored without failing to load.
        crate::write_atomic(
            &Preferences::path(&prefix),
            br#"{"region":"CN","mirror":"jp.gizlet.io","store_mirror":"custom.example"}"#,
        ).unwrap();
        let mut loaded = Preferences::load(&prefix);
        assert_eq!(loaded.region.as_deref(), Some("cn"));
        assert_eq!(loaded.mirror.as_deref(), Some("jp.gizlet.io"));
        assert_eq!(loaded.host(&table, None), "jp.gizlet.io");
        assert_eq!(loaded.host(&mirrors("cn: gizlet.cc"), None), DEFAULT_HOST);
        loaded.mirror = Some("custom.example".into());
        assert_eq!(loaded.host(&table, None), DEFAULT_HOST);
        loaded.mirror = None;
        assert_eq!(loaded.host(&table, None), "gizlet.cc");
        let _ = fs::remove_dir_all(prefix);
    }

    #[test]
    fn origins() {
        assert_eq!(origin_of("https://gizlet.io/api"), "https://gizlet.io");
        assert_eq!(origin_of("https://gizlet.io/assets/github.com/a/b/v1/x.gzl"), "https://gizlet.io");
        assert_eq!(origin_of("http://127.0.0.1:8787?x=1"), "http://127.0.0.1:8787");
        assert_ne!(origin_of("https://gizlet.io.example/api"), origin_of("https://gizlet.io/api"));

        let mirror_site = OfficialSite { origin: "https://gizlet.cc".into(), mirrors: mirrors("cn: gizlet.cc") };
        let canonical_site = OfficialSite { origin: CANONICAL.into(), mirrors: mirrors("cn: gizlet.cc") };
        let plain_site = OfficialSite { origin: "http://127.0.0.1:8787".into(), mirrors: MirrorTable::default() };
        if env_override().is_none() {
            assert_eq!(mirror_site.canonical_fallback(), Some(CANONICAL));
            assert_eq!(canonical_site.canonical_fallback(), None);
            assert_eq!(plain_site.canonical_fallback(), None);
        }
    }

    #[test]
    fn parses_gizlet_mirror_origins() {
        assert_eq!(parse_mirror_origin("https://Staging.Gizlet.IO/").as_deref(), Some("https://staging.gizlet.io"));
        assert_eq!(parse_mirror_origin("HTTP://LOCALHOST:8787").as_deref(), Some("http://localhost:8787"));
        assert_eq!(parse_mirror_origin("  http://127.0.0.1:8765/  ").as_deref(), Some("http://127.0.0.1:8765"));
        assert_eq!(parse_mirror_origin("http://[::1]:8787/").as_deref(), Some("http://[::1]:8787"));
        assert_eq!(parse_mirror_origin("https://[::1]").as_deref(), Some("https://[::1]"));
        for bad in [
            "",
            "   ",
            "gizlet.cc",
            "ftp://gizlet.cc",
            "https://gizlet.cc/api",
            "https://gizlet.cc//",
            "https://gizlet.cc?x=1",
            "https://gizlet.cc#x",
            "https://user@gizlet.cc",
            "https://gizlet.cc:0",
            "https://gizlet.cc:70000",
            "https://gizlet.cc:",
            "https://-bad.example",
            "https://a..b",
            "http://[::1:8787",
        ] {
            assert_eq!(parse_mirror_origin(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn maps_ip_regions_to_valid_iana_time_zones() {
        use std::io::Read;

        for (region, expected) in [
            ("cn", Some("Asia/Shanghai")),
            ("CN", Some("Asia/Shanghai")),
            (" hk ", Some("Asia/Hong_Kong")),
            ("mo", Some("Asia/Macau")),
            ("tw", Some("Asia/Taipei")),
            ("jp", Some("Asia/Tokyo")),
            ("kr", Some("Asia/Seoul")),
            ("sg", Some("Asia/Singapore")),
            ("us", Some("America/New_York")),
            ("ca", Some("America/Toronto")),
            ("gb", Some("Europe/London")),
            ("de", Some("Europe/Berlin")),
            ("fr", Some("Europe/Paris")),
            ("au", Some("Australia/Sydney")),
            ("ru", Some("Europe/Moscow")),
            ("br", Some("America/Sao_Paulo")),
            ("ua", Some("Europe/Kyiv")),
            ("uz", Some("Asia/Tashkent")),
            ("eu", None),
            ("un", None),
            ("", None),
            ("invalid", None),
        ] {
            assert_eq!(time_zone_for_region(region), expected, "{region}");
        }

        let table = crate::region_timezones::REGION_TIME_ZONES;
        assert!(table.windows(2).all(|pair| pair[0].0 < pair[1].0), "region table must be strictly sorted");
        let known: std::collections::HashSet<_> = regions().map(|(code, _, _)| code.to_ascii_lowercase()).collect();
        let zoneinfo = Path::new("/usr/share/zoneinfo");
        for &(code, zone) in table {
            assert_eq!(code.len(), 2, "{code}");
            assert!(code.bytes().all(|byte| byte.is_ascii_lowercase()), "{code}");
            assert!(known.contains(code), "{code} missing from territories.tsv");
            assert_eq!(time_zone_for_region(code), Some(zone));
            if zoneinfo.is_dir() {
                let mut header = [0; 4];
                fs::File::open(zoneinfo.join(zone))
                    .and_then(|mut file| file.read_exact(&mut header))
                    .unwrap_or_else(|error| panic!("{code} -> {zone}: {error}"));
                assert_eq!(&header, b"TZif", "{code} -> {zone} is not TZif");
            }
        }
        if let Ok(tab) = fs::read_to_string(zoneinfo.join("zone.tab")) {
            for line in tab.lines().filter(|line| !line.is_empty() && !line.starts_with('#')) {
                let code = line.split('\t').next().unwrap();
                assert!(time_zone_for_region(code).is_some(), "{code} from zone.tab has no mapped zone");
            }
        }
    }

    #[test]
    fn keeps_public_endpoint_and_region_code_when_no_mirror_is_available() {
        let res = crate::stun::ProbeResult {
            endpoint: "202.12.27.33:54321".parse().unwrap(),
            server: "stun.cloudflare.com:3478".into(),
        };
        let selection = select(address_from_stun(res), 1, mirrors("cn: gizlet.cc"), true);
        assert_eq!(selection.ip, "202.12.27.33".parse().ok());
        assert_eq!(selection.endpoint, "202.12.27.33:54321".parse().ok());
        assert_eq!(selection.region.as_deref(), Some("jp"));
        assert_eq!(selection.time_zone(), Some("Asia/Tokyo"));
        assert_eq!(selection.host(), "gizlet.io");
        assert_eq!(selection.origin(), "https://gizlet.io");
        assert!(selection.holds_on(1), "a complete answer holds while the network stays");
        assert!(!selection.holds_on(2), "another network needs another lookup");
        let mut aged = selection.clone();
        aged.checked -= RETRY;
        assert!(aged.holds_on(1));
        aged.checked -= MAX_AGE;
        assert!(!aged.holds_on(1), "the router's address may have changed after MAX_AGE (10 min)");
    }

    #[test]
    fn maps_stun_ips_via_embedded_rir_table_to_mirror_codes_and_time_zones() {
        for (endpoint, expected, zone) in [
            ("114.114.114.114:51821", "cn", "Asia/Shanghai"),
            ("[2400:3200::1]:51821", "cn", "Asia/Shanghai"),
            ("202.45.84.58:51821", "hk", "Asia/Hong_Kong"),
            ("1.34.0.1:51821", "tw", "Asia/Taipei"),
            ("202.12.27.33:51821", "jp", "Asia/Tokyo"),
            ("8.8.8.8:51821", "us", "America/New_York"),
        ] {
            let res = crate::stun::ProbeResult {
                endpoint: endpoint.parse().unwrap(),
                server: "stun.test:3478".into(),
            };
            let selection = select(address_from_stun(res), 1, mirrors(&format!("{expected}: mirror.test")), true);
            assert_eq!(selection.endpoint, endpoint.parse().ok());
            assert_eq!(selection.ip, selection.endpoint.map(|e| e.ip()));
            assert_eq!(selection.region.as_deref(), Some(expected));
            assert_eq!(selection.time_zone(), Some(zone));
            assert_eq!(selection.host(), "mirror.test");
        }
    }

    #[test]
    fn looks_up_again_when_the_mirror_table_was_unreadable() {
        let address = Address {
            ip: "114.114.114.114".parse().ok(),
            endpoint: "114.114.114.114:51821".parse().ok(),
            country_code: Some("CN".into()),
            stun_server: None,
        };
        let mut selection = select(address, 7, MirrorTable::default(), false);
        assert_eq!(selection.time_zone(), Some("Asia/Shanghai"));
        assert_eq!(selection.host(), "gizlet.io");
        assert_eq!(selection.origin(), "https://gizlet.io");
        assert!(selection.holds_on(7));
        selection.checked -= RETRY;
        assert!(!selection.holds_on(7));
    }

    #[test]
    fn retries_an_unknown_region_without_losing_the_ip_or_endpoint() {
        let res = crate::stun::ProbeResult {
            endpoint: "192.0.2.1:54321".parse().unwrap(),
            server: "stun.test:3478".into(),
        };
        let mut selection = select(address_from_stun(res), 7, mirrors("us: mirror.test"), true);
        assert_eq!(selection.ip, "192.0.2.1".parse().ok());
        assert_eq!(selection.endpoint, "192.0.2.1:54321".parse().ok());
        assert_eq!(selection.region, None);
        assert_eq!(selection.time_zone(), None);
        assert_eq!(selection.host(), DEFAULT_HOST);
        assert!(!selection.complete);
        assert!(selection.holds_on(7));
        selection.checked -= RETRY;
        assert!(!selection.holds_on(7));
    }

    #[test]
    fn matches_country_in_a_single_txt_table() {
        let response: DnsResponse = serde_json::from_str(r#"{
            "Status":0,"Answer":[{"type":16,"name":"sites.gizlet.io.","data":"\"cn: giz\" \"let.cc, jp: jp.gizlet.io\""}]
        }"#).unwrap();
        let table = response.mirrors().unwrap();
        assert_eq!(table.host(Some("cn")), "gizlet.cc");
        assert_eq!(table.host(Some("jp")), "jp.gizlet.io");
        assert_eq!(table.host(Some("hk")), DEFAULT_HOST);
        assert_eq!(table.host(None), DEFAULT_HOST);
    }

    #[test]
    fn ignores_foreign_names_and_invalid_or_ambiguous_mappings() {
        let mut response = DnsResponse {
            status: 0,
            truncated: false,
            answers: vec![Answer { name: "other.example".into(), kind: 16, data: "cn: other.example".into() }],
        };
        assert!(response.mirrors().is_none());
        response.answers[0].name = TXT_HOST.into();
        response.answers[0].data = "cn: user@mirror.example".into();
        assert!(response.mirrors().is_none());
        response.answers[0].data = "cn: mirror.example, CN: other.example".into();
        assert!(response.mirrors().is_none());
    }

    #[test]
    fn reuses_the_cached_table_for_new_regions_and_keeps_it_when_refresh_fails() {
        let prefix = crate::testing::temp("mirror-catalog");
        let (table, fresh) = MirrorTable::refresh(&prefix, false, || {
            Some(mirrors("CN: Gizlet.CC, jp: jp.gizlet.io, hk: JP.GIZLET.IO, us: gizlet.io"))
        });
        assert!(fresh);
        assert_eq!(table.hosts(), [DEFAULT_HOST, "gizlet.cc", "jp.gizlet.io"]);

        let source = |country: &str, table, fresh| select(
            Address {
                ip: "203.0.113.42".parse().ok(),
                endpoint: None,
                country_code: Some(country.into()),
                stun_server: None,
            },
            7, table, fresh,
        );
        assert_eq!(source("CN", table, fresh).host(), "gizlet.cc");
        let (table, fresh) = MirrorTable::refresh(&prefix, false, || panic!("should use disk cache"));
        assert!(fresh);
        assert_eq!(source("JP", table, fresh).host(), "jp.gizlet.io");
        let (table, fresh) = MirrorTable::refresh(&prefix, true, || None);
        assert!(!fresh);
        assert_eq!(table.host(Some("jp")), "jp.gizlet.io");

        let path = MirrorTable::path(&prefix);
        fs::File::options().write(true).open(&path).unwrap().set_modified(SystemTime::now() - MIRRORS_MAX_AGE).unwrap();
        let (table, fresh) = MirrorTable::refresh(&prefix, false, || Some(mirrors("jp: new.example")));
        assert!(fresh);
        assert_eq!(table.host(Some("jp")), "new.example");
        assert_eq!(MirrorTable::cached(&prefix).hosts(), [DEFAULT_HOST, "new.example"]);
        let _ = fs::remove_dir_all(prefix);
    }

    #[test]
    fn site_cache_validity_respects_retry_max_age_and_mirror_expiry() {
        let base = SystemTime::UNIX_EPOCH + Duration::from_secs(10_000);
        let incomplete = Selection {
            ip: None,
            endpoint: None,
            region: None,
            stun_server: None,
            mirrors: MirrorTable::default(),
            network: 7,
            complete: false,
            checked: base,
        };
        let win = selection_valid_window(Some(&incomplete), Some((base, 10))).unwrap();
        let entry = CachedSite {
            prefix: PathBuf::from("/tmp/p"),
            env_override: None,
            online: true,
            network: 7,
            epoch: 1,
            stamps: [None, None, None],
            checked_at: network::BootInstant::now(),
            valid_window: Some(win),
            site: OfficialSite { origin: CANONICAL.into(), mirrors: MirrorTable::default() },
        };
        assert!(entry.within_validity(base + RETRY - Duration::from_secs(1)));
        assert!(!entry.within_validity(base + RETRY), "incomplete lookup must expire at RETRY");

        let complete = Selection { complete: true, ..incomplete };
        let mirror_mtime = base - Duration::from_secs(600);
        let win_complete = selection_valid_window(Some(&complete), Some((mirror_mtime, 10))).unwrap();
        let entry_complete = CachedSite { valid_window: Some(win_complete), ..entry };
        assert!(entry_complete.within_validity(base + MAX_AGE - Duration::from_secs(1)));
        assert!(!entry_complete.within_validity(base + MAX_AGE), "complete lookup must expire at MAX_AGE (10 min)");

        // Even before MAX_AGE elapses, an expiring mirror table forces revalidation.
        let expiring_mirror = base - (MIRRORS_MAX_AGE - Duration::from_secs(120));
        let win_mirror = selection_valid_window(Some(&complete), Some((expiring_mirror, 10))).unwrap();
        let entry_mirror = CachedSite { valid_window: Some(win_mirror), ..entry_complete };
        assert!(entry_mirror.within_validity(expiring_mirror + MIRRORS_MAX_AGE - Duration::from_secs(1)));
        assert!(!entry_mirror.within_validity(expiring_mirror + MIRRORS_MAX_AGE), "complete lookup must expire when mirrors expire");
    }

    #[test]
    fn published_endpoint_expires_at_max_age() {
        let base_secs = 1_700_000_000u64;
        let base = UNIX_EPOCH + Duration::from_secs(base_secs);
        let ep = PublishedEndpoint {
            endpoint: "202.12.27.33:54321".parse().unwrap(),
            ip: "202.12.27.33".parse().unwrap(),
            port: 54321,
            region: Some("jp".into()),
            server: Some("stun.cloudflare.com:3478".into()),
            network: 7,
            checked_at: base_secs,
        };
        assert!(ep.is_fresh(base));
        assert!(ep.is_fresh(base + MAX_AGE - Duration::from_secs(1)));
        assert!(!ep.is_fresh(base + MAX_AGE), "published endpoint must expire at MAX_AGE");
        assert!(!ep.is_fresh(base - Duration::from_secs(1)), "future timestamp must not be treated as fresh");
    }

    #[test]
    fn races_ip_doh_resolvers_in_parallel_and_falls_back_on_error() {
        assert_eq!(
            RESOLVERS,
            [
                "https://223.5.5.5/resolve?name=sites.gizlet.io&type=TXT",
                "https://1.1.1.1/dns-query?name=sites.gizlet.io&type=TXT",
            ]
        );
        let cancelled = AtomicBool::new(false);
        let started = std::time::Instant::now();
        let winner = race_mirrors(
            &RESOLVERS,
            |url| {
                if url.contains("223.5.5.5") {
                    for _ in 0..50 {
                        if cancelled.load(Ordering::Acquire) {
                            return None;
                        }
                        thread::sleep(Duration::from_millis(20));
                    }
                    Some(mirrors("cn: slow.example"))
                } else {
                    Some(mirrors("cn: gizlet.cc"))
                }
            },
            || cancelled.store(true, Ordering::Release),
        )
        .unwrap();
        assert_eq!(winner.host(Some("cn")), "gizlet.cc");
        assert!(cancelled.load(Ordering::Acquire));
        assert!(started.elapsed() < Duration::from_millis(500));

        // When one resolver fails immediately, the remaining resolver still succeeds.
        let fallback = race_mirrors(
            &RESOLVERS,
            |url| {
                if url.contains("1.1.1.1") {
                    None
                } else {
                    thread::sleep(Duration::from_millis(20));
                    Some(mirrors("cn: gizlet.cc"))
                }
            },
            || {},
        )
        .unwrap();
        assert_eq!(fallback.host(Some("cn")), "gizlet.cc");
    }

    #[test]
    fn preserves_last_known_region_across_failed_probes_and_network_switches() {
        let prefix = crate::testing::temp("preserve-region");
        let first = selection_on_with(
            &prefix,
            100,
            Refresh::Mirrors,
            || Some(mirrors("cn: gizlet.cc, jp: jp.gizlet.io")),
            || Address {
                ip: "114.114.114.114".parse().ok(),
                endpoint: "114.114.114.114:54321".parse().ok(),
                country_code: Some("CN".into()),
                stun_server: Some("stun.miwifi.com:3478".into()),
            },
        );
        assert!(first.complete);
        assert_eq!(first.region.as_deref(), Some("cn"));
        assert_eq!(first.host(), "gizlet.cc");

        // Offline / cold-boot helper carries only region and mirrors, never a stale endpoint.
        let saved = last_known_region_selection(&prefix).unwrap();
        assert_eq!(saved.region.as_deref(), Some("cn"));
        assert_eq!(saved.host(), "gizlet.cc");
        assert!(saved.ip.is_none() && saved.endpoint.is_none());
        assert!(!saved.holds_on(100) && !saved.holds_on(200));

        // Switching to a new network where STUN fails keeps `cn` without carrying the old endpoint.
        let failed = selection_on_with(
            &prefix,
            200,
            Refresh::Cached,
            || None,
            Address::default,
        );
        assert!(!failed.complete);
        assert_eq!(failed.region.as_deref(), Some("cn"));
        assert_eq!(failed.host(), "gizlet.cc");
        assert!(failed.ip.is_none() && failed.endpoint.is_none());
        assert_eq!(cached_endpoint_on(&prefix, 200), None);
        assert!(failed.holds_on(200));

        // Once STUN succeeds on the new network, the new region replaces the preserved one.
        let recovered = selection_on_with(
            &prefix,
            200,
            Refresh::Mirrors,
            || Some(mirrors("cn: gizlet.cc, jp: jp.gizlet.io")),
            || Address {
                ip: "202.12.27.33".parse().ok(),
                endpoint: "202.12.27.33:55555".parse().ok(),
                country_code: Some("JP".into()),
                stun_server: Some("stun.cloudflare.com:3478".into()),
            },
        );
        assert!(recovered.complete);
        assert_eq!(recovered.region.as_deref(), Some("jp"));
        assert_eq!(recovered.host(), "jp.gizlet.io");
        assert_eq!(recovered.endpoint, "202.12.27.33:55555".parse().ok());

        // Without any previously known region, a failed probe cleanly defaults to gizlet.io.
        let fresh_prefix = crate::testing::temp("no-prior-region");
        let cold_fail = selection_on_with(
            &fresh_prefix,
            300,
            Refresh::Mirrors,
            || Some(mirrors("cn: gizlet.cc")),
            Address::default,
        );
        assert!(!cold_fail.complete);
        assert_eq!(cold_fail.region, None);
        assert_eq!(cold_fail.host(), DEFAULT_HOST);

        let _ = fs::remove_dir_all(prefix);
        let _ = fs::remove_dir_all(fresh_prefix);
    }
}
