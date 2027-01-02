//! The Store pages' state: what gizlet.io lists for this device, the gizlet
//! open, a search, what is being installed, the art on its way, and the
//! account the device is signed in to. Every request runs on a worker thread
//! through [`Store`]; [`Storefront::poll_art`] and [`Storefront::poll_with_search_changes`] take in what they finished.
//! Browsing needs no account; signing in (Settings → Store) lets downloads
//! count toward one's Fame. The lists and search show apps and services. A
//! short link or GitHub address can also open an unlisted gizlet. Pages in
//! `ui::store` only draw this.

use crate::app::{grid_step_by, DenseListSearchState, PlatformFilter, StoreListRow, CANONICAL_TAGS, STORE_COLUMNS};
use crate::assets::{LAUNCHER_CARD, PLATFORMS};
use crate::i18n::T;
use crate::input::Action;
use gizlet_account::{Account, Device, DeviceCode};
use gizlet_base::settings::Language;
use gizlet_packages::apps::{Kind, Library};
use gizlet_packages::store::{
    self, Channel, Channels, Detail, Error, Featured, Minimum, Origin, Progress, Store, Summary,
    UpdateStatus,
};
use gizlet_packages::store_jobs::{Job, Operation, Request, Snapshot};
use gizlet_session::confirm::InstallRequest;
#[cfg(any(test, not(all(feature = "gizlet-os", target_os = "linux"))))]
use gizlet_packages::store_jobs::Queue;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Shared worker pool for Store API & artwork tasks so downloading images
/// or browsing tabs never spawns a fresh OS thread per request. Reserves 2
/// threads above [`ART_AT_ONCE`] so interactive API fetches never wait behind
/// concurrent artwork downloads.
const STORE_POOL_THREADS: usize = ART_AT_ONCE + 2;

struct StorePool {
    tx: Sender<Box<dyn FnOnce() + Send + 'static>>,
}

static STORE_POOL: OnceLock<Option<StorePool>> = OnceLock::new();

fn store_pool() -> Option<&'static StorePool> {
    STORE_POOL
        .get_or_init(|| {
            let (tx, rx) = mpsc::channel::<Box<dyn FnOnce() + Send + 'static>>();
            let rx = Arc::new(Mutex::new(rx));
            let mut spawned = 0usize;
            for i in 0..STORE_POOL_THREADS {
                let rx = Arc::clone(&rx);
                let ok = std::thread::Builder::new()
                    .name(format!("store-worker-{i}"))
                    .spawn(move || loop {
                        let task = {
                            let Ok(guard) = rx.lock() else { return };
                            guard.recv()
                        };
                        match task {
                            Ok(job) => job(),
                            Err(_) => return,
                        }
                    })
                    .is_ok();
                if ok {
                    spawned += 1;
                }
            }
            (spawned > 0).then_some(StorePool { tx })
        })
        .as_ref()
}

/// Art downloads at once: 2 on the handheld (saves CPU/TLS pressure), 4 on desktop.
const ART_AT_ONCE: usize = if cfg!(feature = "gizlet-os") { 2 } else { 4 };
/// Failed artwork is allowed to retry after an initial quiet period, backing off
/// exponentially up to `ART_RETRY_MAX_DELAY` so permanently missing/offline URLs
/// are not hammered on every horizontal tab switch.
const ART_RETRY_DELAY: f64 = 3.0;
const ART_RETRY_MAX_DELAY: f64 = 60.0;
/// After this many urgent requests, let an older adjacent request run so it cannot starve.
const ART_URGENT_BURST: usize = 3;
/// The home lists are read again when the Store opens this long after.
const HOME_FRESH: f64 = 300.0;
/// Automatic update checks are coalesced within this window (explicit refresh bypasses it).
const UPDATES_FRESH: f64 = 60.0;
/// Maximum recently opened Store detail pages kept in memory.
const DETAIL_CACHE_MAX: usize = 24;
/// Minimum visible spin duration for a manual `Y` Store refresh so fast replies never flicker.
const MANUAL_REFRESH_MIN_SECS: f64 = 0.90;
/// Default duration for a cooldown fake refresh before a real refresh has been measured.
const MANUAL_REFRESH_DEFAULT_SECS: f64 = 1.05;
/// Clamp bounds so fake refreshes match a realistic real-refresh duration.
const MANUAL_REFRESH_CLAMP_MIN: f64 = 0.90;
const MANUAL_REFRESH_CLAMP_MAX: f64 = 2.50;
/// Anti-spam cooldown per section: pressing `Y` again within this window runs an
/// indistinguishable client-side fake refresh with zero network traffic.
const MANUAL_REFRESH_COOLDOWN_SECS: f64 = 20.0;
/// Hard safety cap so a stalled socket can never leave the manual refresh spinner stuck.
const MANUAL_REFRESH_MAX_SECS: f64 = 15.0;

#[derive(Clone, Copy, Debug)]
struct ManualRefresh {
    section: StoreSection,
    started_at: f64,
    min_until: f64,
    real: bool,
    network_done_at: Option<f64>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub enum Load<T> {
    Loading,
    Ready(T),
    Failed(Error),
}

impl<T> Load<T> {
    pub fn ready(&self) -> Option<&T> {
        match self {
            Load::Ready(t) => Some(t),
            _ => None,
        }
    }
}

/// Store content destinations. The list sort also identifies its cache entry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum StoreSection {
    /// Primary tab 0: curated Featured 3D Coverflow (`hero = true`, padded with `awesome = true`).
    #[default]
    Featured,
    /// Primary category 1: curated games (`category = "game"`, `awesome = true`).
    Games,
    /// Primary category 2: curated apps (`category = "app"` excluding launcher, `awesome = true`).
    Apps,
    /// Primary category 3: curated services (`kind = "service"`, `awesome = true`).
    Services,
    /// Primary category 4: curated custom home launchers (`tag = "launcher"`, `awesome = true`).
    Launchers,
    Downloads,
    Fame,
    Platforms,
    /// `Select` global list (`awesome = None`, includes ROM shells and PortMaster).
    All,
    Newest,
    Updated,
    /// Footer entry in Store `Y` menu (excluded from `L2`/`R2` cycle).
    Updates,
}

impl StoreSection {
    /// The 6 Store tabs (`Featured`, `Games`, `Apps`, `Services`, `Launchers`, `Updates`), switched directly by `L2`/`R2`.
    pub const PRIMARY: [Self; 6] = [
        Self::Featured,
        Self::Games,
        Self::Apps,
        Self::Services,
        Self::Launchers,
        Self::Updates,
    ];

    /// These are the sort choices on one All list (`Select`). Each keeps independent cursors and cache.
    pub const LIST_SORTS: [Self; 5] = [Self::All, Self::Downloads, Self::Fame, Self::Updated, Self::Newest];

    pub fn is_primary(self) -> bool {
        Self::PRIMARY.contains(&self)
    }

    pub fn primary_label(self) -> T {
        match self {
            Self::Featured => T::StoreSecFeatured,
            Self::Games => T::StoreKindGame,
            Self::Apps => T::StoreKindApp,
            Self::Services => T::StoreKindService,
            Self::Launchers => T::TagLauncher,
            Self::Updates => T::HomeTabUpdates,
            _ => T::StoreSecFeatured,
        }
    }

    pub fn is_list(self) -> bool {
        Self::LIST_SORTS.contains(&self)
    }

    pub fn list_sort_label(self) -> T {
        match self {
            Self::Downloads => T::StoreSecDownloads,
            Self::Fame => T::StoreRankHot,
            Self::Updated => T::StoreSecUpdated,
            Self::Newest => T::StoreSecNewest,
            _ => T::StoreRankAll,
        }
    }

    pub fn has_hero(self) -> bool {
        false
    }
}

/// Top-level kind filter shared by Store's `X` filter drawer and Home's `X` filter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum StoreKind {
    #[default]
    All,
    Game,
    App,
    Service,
}

impl StoreKind {
    pub const ALL: [StoreKind; 4] = [Self::All, Self::Game, Self::App, Self::Service];

    /// Bitmask over [`CANONICAL_TAGS`] (0..13 games, 13..20 apps, 20..23 services).
    pub fn tag_mask(self) -> u32 {
        match self {
            Self::All => (1u32 << CANONICAL_TAGS.len()) - 1,
            Self::Game => (1u32 << 13) - 1,
            Self::App => ((1u32 << 7) - 1) << 13,
            Self::Service => ((1u32 << 3) - 1) << 20,
        }
    }

    pub fn matches_summary(self, g: &Summary) -> bool {
        match self {
            Self::All => true,
            Self::Game => g.kind == "app" && g.category.as_deref() == Some("game"),
            Self::App => g.kind == "app" && g.category.as_deref() != Some("game"),
            Self::Service => g.kind == "service",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BrowseKey {
    pub section: StoreSection,
    pub platform: Option<&'static str>,
    pub kind: StoreKind,
    pub tags_mask: u32,
}

/// One cached page list inside the redesigned Store.
#[derive(Clone, Debug)]
struct BrowseEntry {
    state: Load<Vec<Summary>>,
    next_cursors: Vec<Option<String>>,
    loading_more: bool,
    drain_pages: u8,
    fetched_at: f64,
    more_retry_after: f64,
}

/// The Store home's tabs, in the order L and R go through them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RowKind {
    /// Large cards in a gallery, one beside the next: listed gizlets in `default` rank order.
    Featured,
    Games,
    Apps,
    Services,
    /// Installed gizlets with an update, after an "Update all" button; shown with none.
    Updates,
}

impl RowKind {
    pub const ALL: [RowKind; 5] = [Self::Featured, Self::Games, Self::Apps, Self::Services, Self::Updates];

    /// Whether this tab shows the secondary runtime platform switcher (`All`, `Native`, `PortMaster`, `NES`, ...).
    pub fn has_platforms(self) -> bool {
        matches!(self, Self::Games | Self::Apps)
    }

    /// Whether this tab fetches a `default`-ranked paginated catalog from `GET /api/v1/gizlets`.
    pub fn uses_catalog(self) -> bool {
        matches!(self, Self::Games | Self::Apps | Self::Services)
    }

    /// The `category=` query parameter for `GET /api/v1/gizlets` on platform-filtered tabs.
    pub fn api_category(self) -> Option<&'static str> {
        match self {
            Self::Games => Some("game"),
            Self::Apps => Some("app"),
            _ => None,
        }
    }

    /// The category tab a gizlet belongs in by what it is.
    fn of(g: &Summary) -> RowKind {
        if g.kind == "service" {
            return Self::Services;
        }
        match g.category.as_deref() {
            Some("game") => Self::Games,
            _ => Self::Apps,
        }
    }
}

pub struct Row {
    pub kind: RowKind,
    pub cards: Vec<Summary>,
}

impl Row {
    /// Places focus can be in: Updates starts with "Update all" while it has any.
    pub fn slots(&self) -> usize {
        self.cards.len() + usize::from(self.kind == RowKind::Updates && !self.cards.is_empty())
    }

    /// The card in slot `col`; None for "Update all".
    pub fn card(&self, col: usize) -> Option<&Summary> {
        match self.kind {
            RowKind::Updates => col.checked_sub(1).and_then(|i| self.cards.get(i)),
            _ => self.cards.get(col),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DetailFocus {
    Actions(usize),
    /// The three interactive cells in the facts strip: 0 = Like, 1 = Rate, 2 = Comments.
    Community(usize),
    Shots(usize),
    About,
    /// The two-comment preview section between About and Developer.
    CommentsTeaser,
    /// A link to follow from a phone (`Detail::follow_links`), whose QR code the page shows.
    Links(usize),
}

pub struct DetailView {
    pub repo: String,
    /// What a list showed of it, drawn until its page arrives.
    pub preview: Option<Summary>,
    pub data: Load<Detail>,
    pub focus: DetailFocus,
    /// The screenshot shown full screen.
    pub viewer: Option<usize>,
    /// How far Down has scrolled through the description and controls while
    /// they are focused, a step at a time.
    pub about_step: usize,
    /// The steps the page needs to show the end of them, as last drawn.
    pub about_steps: std::cell::Cell<usize>,
    /// The link whose QR code is shown full screen.
    pub qr: Option<usize>,
    /// The channel Install installs from, chosen on the page before it is installed.
    pub channel: Option<Channel>,
    /// Signed-in user's 1–5 star rating for this gizlet (`None` = unrated or not loaded yet).
    pub my_rating: Option<u8>,
    /// True once `GET /api/v1/me/ratings/{repo}` has been requested or resolved for this view.
    pub my_rating_fetched: bool,
    /// True while a rating save or clear request is in flight.
    pub rating_pending: bool,
    /// True while a like or unlike request is in flight.
    pub like_pending: bool,
    /// First page of public comments for the detail page's teaser preview.
    pub comments_preview: Load<store::CommentsPage>,
    /// True once the initial comments page has been requested for this view.
    pub comments_preview_fetched: bool,
    /// Remembered column inside `Community(0..=2)` when returning vertically.
    pub community_col: usize,
}

impl DetailView {
    pub fn summary(&self) -> Option<&Summary> {
        self.data.ready().map(|d| &d.summary).or(self.preview.as_ref())
    }

    /// True when this gizlet can be liked, rated and commented on (`!unpublished && !blocked`).
    pub fn community_enabled(&self) -> bool {
        self.summary().is_some_and(|s| !s.is_web_hidden())
    }
}

/// One focusable entry in `Page::StoreComments`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommentRow {
    Compose,
    Comment {
        thread_idx: usize,
        reply_idx: Option<usize>,
        id: u64,
        own: bool,
    },
    ExpandReplies {
        thread_idx: usize,
        thread_id: u64,
        hidden: usize,
    },
}

/// Replies beyond this count inside a thread stay collapsed until expanded.
pub const COLLAPSED_REPLIES_VISIBLE: usize = 2;

/// Dedicated comments page state (`Page::StoreComments`).
pub struct CommentsView {
    pub repo: String,
    pub title: String,
    pub icon_url: Option<String>,
    pub comments: Load<Vec<store::Comment>>,
    pub total_count: u64,
    pub next_cursor: Option<String>,
    pub loading_more: bool,
    /// IDs of the signed-in account's own comments/replies on this repo.
    pub my_ids: HashSet<u64>,
    /// Top-level thread IDs whose replies (> 2) are expanded.
    pub expanded_threads: HashSet<u64>,
    /// Focused index into [`Self::rows`].
    pub focus: usize,
    /// Current scroll step inside a focused comment taller than the viewport.
    pub body_step: usize,
    /// Total intra-comment scroll steps computed by the UI for the focused row.
    pub body_steps: std::cell::Cell<usize>,
    /// Whether pressing B returns focus to `DetailFocus::CommentsTeaser` instead of `Community(2)`.
    pub from_teaser: bool,
    /// True while posting a new comment or reply.
    pub posting: bool,
}

impl CommentsView {
    /// Flattened focusable rows for D-pad navigation and rendering.
    pub fn rows(&self, signed_in: bool) -> Vec<CommentRow> {
        let mut out = vec![CommentRow::Compose];
        let Some(threads) = self.comments.ready() else {
            return out;
        };
        for (ti, thread) in threads.iter().enumerate() {
            if !thread.deleted {
                out.push(CommentRow::Comment {
                    thread_idx: ti,
                    reply_idx: None,
                    id: thread.id,
                    own: signed_in && self.my_ids.contains(&thread.id),
                });
            }
            let expanded =
                self.expanded_threads.contains(&thread.id) || thread.replies.len() <= COLLAPSED_REPLIES_VISIBLE;
            let visible = if expanded { thread.replies.len() } else { COLLAPSED_REPLIES_VISIBLE };
            for (ri, reply) in thread.replies.iter().take(visible).enumerate() {
                out.push(CommentRow::Comment {
                    thread_idx: ti,
                    reply_idx: Some(ri),
                    id: reply.id,
                    own: signed_in && self.my_ids.contains(&reply.id),
                });
            }
            if !expanded && thread.replies.len() > COLLAPSED_REPLIES_VISIBLE {
                out.push(CommentRow::ExpandReplies {
                    thread_idx: ti,
                    thread_id: thread.id,
                    hidden: thread.replies.len() - COLLAPSED_REPLIES_VISIBLE,
                });
            }
        }
        out
    }

    /// Returns the comment referenced by `row`, if any.
    pub fn comment_at(&self, row: CommentRow) -> Option<&store::Comment> {
        let CommentRow::Comment { thread_idx, reply_idx, .. } = row else {
            return None;
        };
        let thread = self.comments.ready()?.get(thread_idx)?;
        match reply_idx {
            Some(ri) => thread.replies.get(ri),
            None => Some(thread),
        }
    }
}

pub struct SearchView {
    pub query: String,
    pub results: Option<Load<Vec<Summary>>>,
    pub focus: usize,
}

/// Cache key for a Store `(Games | Apps, PlatformFilter)` catalog bucket.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CatalogKey {
    pub kind: RowKind,
    pub platform: PlatformFilter,
}

/// Cached listing fetched from `GET /api/v1/gizlets` for one `(category, platform)` bucket.
#[derive(Clone, Debug)]
struct CatalogEntry {
    state: Load<Vec<Summary>>,
    next_cursors: Vec<Option<String>>,
    loading_more: bool,
    fetched_at: f64,
    more_retry_after: f64,
}

/// Render status of the active `Games` or `Apps` platform bucket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CatalogStatus<'a> {
    Ready { offline_fallback: bool },
    Loading,
    Failed(&'a Error),
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum ReturnHome {
    List(Load<Vec<Summary>>),
    Legacy(Load<Featured>),
}

fn deserialize_return_home<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Load<Vec<Summary>>, D::Error> {
    match <ReturnHome as serde::Deserialize>::deserialize(deserializer)? {
        ReturnHome::List(load) => Ok(load),
        ReturnHome::Legacy(Load::Loading) => Ok(Load::Loading),
        ReturnHome::Legacy(Load::Failed(err)) => Ok(Load::Failed(err)),
        ReturnHome::Legacy(Load::Ready(featured)) => Ok(Load::Ready(store::extract_legacy_featured(&featured))),
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct ReturnStore {
    #[serde(deserialize_with = "deserialize_return_home")]
    home: Load<Vec<Summary>>,
    updates: Vec<UpdateStatus>,
    cols: Vec<usize>,
    tab: usize,
    detail: Option<ReturnDetail>,
    search: Option<ReturnSearch>,
    #[serde(default)]
    games_platform: PlatformFilter,
    #[serde(default)]
    apps_platform: PlatformFilter,
    #[serde(default)]
    bar_focused: bool,
    #[serde(default)]
    section: StoreSection,
    #[serde(default)]
    store_platform: Option<usize>,
    #[serde(default)]
    plat_sel: usize,
    #[serde(default)]
    store_kind: StoreKind,
    #[serde(default)]
    store_tags: u32,
    #[serde(default)]
    store_sel: usize,
    #[serde(default)]
    carousel: usize,
    #[serde(default)]
    browsing: bool,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ReturnDetail {
    repo: String,
    preview: Option<Summary>,
    data: Load<Detail>,
    focus: DetailFocus,
    about_step: usize,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ReturnSearch {
    query: String,
    results: Option<Load<Vec<Summary>>>,
    focus: usize,
}

/// What the gizlet page offers, by what is installed and what the Store does.
#[derive(Clone, Debug, PartialEq)]
pub enum Offer {
    /// Installs it from this channel.
    Install(Channel),
    /// Updates it to this version; back to an older stable one when the flag says so.
    Update(String, bool),
    Open,
    Manage,
    Uninstall,
    CancelDownload(String),
    /// The update channel the Store follows for it: A switches it. None for a gizlet that has
    /// only development releases, which nothing can switch.
    Channel(Option<Channel>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobStatus {
    Queued,
    UnpackQueued,
    Preparing,
    Downloading(u64, u64),
    Unpacking(u64, u64),
    Cancelling,
    Installing,
    Removing,
}

impl JobStatus {
    fn active(job: &Job) -> Self {
        if job.cancelling {
            return Self::Cancelling;
        }
        if job.removing {
            return Self::Removing;
        }
        if job.unpacking {
            return match job.progress {
                Some(Progress::Downloading(bytes, total)) => Self::Downloading(bytes, total),
                Some(Progress::Unpacking(bytes, total)) => Self::Unpacking(bytes, total),
                Some(Progress::Installing) | None => Self::Unpacking(0, 0),
            };
        }
        match job.progress {
            Some(Progress::Downloading(bytes, total)) => Self::Downloading(bytes, total),
            Some(Progress::Unpacking(bytes, total)) => Self::Unpacking(bytes, total),
            Some(Progress::Installing) => Self::Installing,
            None => Self::Preparing,
        }
    }

    pub fn is_unpacking(self) -> bool {
        matches!(self, Self::UnpackQueued | Self::Unpacking(_, _))
    }

    pub fn label(self, lang: Language) -> String {
        let key = match self {
            Self::Queued => T::StoreQueued,
            Self::UnpackQueued => T::StoreUnpackQueued,
            Self::Preparing => T::StorePreparing,
            Self::Downloading(bytes, total) => {
                return T::StoreDownloading.fmt(lang, &[&Self::percent(bytes, total).to_string()]);
            }
            Self::Unpacking(bytes, total) if total > 0 => {
                return T::StoreUnpackingPct.fmt(lang, &[&Self::percent(bytes, total).to_string()]);
            }
            Self::Unpacking(_, _) => T::StoreUnpacking,
            Self::Cancelling => T::StoreCancelling,
            Self::Installing => T::StoreInstalling,
            Self::Removing => T::StoreRemoving,
        };
        key.get(lang).into()
    }

    pub fn percent(bytes: u64, total: u64) -> u64 {
        (u128::from(bytes.min(total)) * 100 / u128::from(total.max(1))) as u64
    }

    pub fn fraction(self) -> Option<f32> {
        match self {
            Self::Downloading(bytes, total) if total > 0 => Some(bytes.min(total) as f32 / total as f32),
            Self::Unpacking(bytes, total) if total > 0 => Some(bytes.min(total) as f32 / total as f32),
            _ => None,
        }
    }

    /// Busy without a share to show: a spinner stands in for progress.
    pub fn spinning(self) -> bool {
        matches!(
            self,
            Self::Preparing | Self::Unpacking(_, 0) | Self::Cancelling | Self::Installing | Self::Removing
        )
    }
}

#[cfg(all(feature = "gizlet-os", target_os = "linux"))]
enum RemoteCmd {
    Snapshot,
    Submit(Vec<Request>),
    Cancel(String),
}

#[cfg(all(feature = "gizlet-os", target_os = "linux"))]
#[cfg_attr(test, allow(dead_code))]
enum RemoteReply {
    Snapshot(Result<(Snapshot, Option<BTreeMap<String, Origin>>), Error>),
    Submitted(Result<Vec<Job>, Error>),
    Cancelled(Result<(), Error>),
}

/// Non-blocking IPC worker around [`gizlet_packages::store_jobs::Remote`] so
/// Unix socket connect/read/write and `systemd-run` never stall the UI thread.
#[cfg(all(feature = "gizlet-os", target_os = "linux"))]
struct RemoteWorker {
    cmd_tx: Sender<RemoteCmd>,
    reply_rx: Receiver<RemoteReply>,
    reply_ready: Arc<std::sync::atomic::AtomicUsize>,
    snapshot_in_flight: bool,
}

#[cfg(all(feature = "gizlet-os", target_os = "linux"))]
impl RemoteWorker {
    #[cfg_attr(test, allow(dead_code))]
    fn start(remote: gizlet_packages::store_jobs::Remote, store: Store, prefix: PathBuf) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (reply_tx, reply_rx) = mpsc::channel();
        let reply_ready = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let reply_ready_bg = Arc::clone(&reply_ready);
        let _ = std::thread::Builder::new().name("store-jobs-ipc".into()).spawn(move || {
            let library = Library::new(prefix);
            while let Ok(cmd) = cmd_rx.recv() {
                let reply = match cmd {
                    RemoteCmd::Snapshot => RemoteReply::Snapshot(remote.snapshot().map(|snap| {
                        let origins = (!snap.finished.is_empty()).then(|| store.all_origins(&library));
                        (snap, origins)
                    })),
                    RemoteCmd::Submit(requests) => RemoteReply::Submitted(remote.submit(requests)),
                    RemoteCmd::Cancel(id) => RemoteReply::Cancelled(remote.cancel(&id)),
                };
                reply_ready_bg.fetch_add(1, Ordering::Release);
                if reply_tx.send(reply).is_err() {
                    reply_ready_bg.fetch_sub(1, Ordering::AcqRel);
                    break;
                }
            }
        });
        Self { cmd_tx, reply_rx, reply_ready, snapshot_in_flight: false }
    }
}

enum Jobs {
    #[cfg(any(test, not(all(feature = "gizlet-os", target_os = "linux"))))]
    Local(Queue),
    #[cfg(all(feature = "gizlet-os", target_os = "linux"))]
    #[cfg_attr(test, allow(dead_code))]
    Remote(RemoteWorker),
}

impl Jobs {
    fn submit(&self, requests: Vec<Request>, active: Option<&Job>, queue: &[Job]) -> Result<Vec<Job>, Error> {
        match self {
            #[cfg(any(test, not(all(feature = "gizlet-os", target_os = "linux"))))]
            Self::Local(local) => {
                let _ = (active, queue);
                Ok(local.submit(requests))
            }
            #[cfg(all(feature = "gizlet-os", target_os = "linux"))]
            Self::Remote(worker) => {
                let mut accepted = Vec::new();
                for request in &requests {
                    if active.is_some_and(|job| job.id == request.id)
                        || queue.iter().any(|job| job.id == request.id)
                        || accepted.iter().any(|job: &Job| job.id == request.id)
                    {
                        continue;
                    }
                    accepted.push(Job::from(request));
                }
                if !accepted.is_empty() {
                    worker
                        .cmd_tx
                        .send(RemoteCmd::Submit(requests))
                        .map_err(|_| Error::Other("Store service worker stopped".into()))?;
                }
                Ok(accepted)
            }
        }
    }

    fn cancel(&self, id: &str) -> Result<(), Error> {
        match self {
            #[cfg(any(test, not(all(feature = "gizlet-os", target_os = "linux"))))]
            Self::Local(local) => Ok(local.cancel(id)),
            #[cfg(all(feature = "gizlet-os", target_os = "linux"))]
            Self::Remote(worker) => worker
                .cmd_tx
                .send(RemoteCmd::Cancel(id.into()))
                .map_err(|_| Error::Other("Store service worker stopped".into())),
        }
    }

    fn has_pending_reply(&self) -> bool {
        match self {
            #[cfg(any(test, not(all(feature = "gizlet-os", target_os = "linux"))))]
            Self::Local(_) => false,
            #[cfg(all(feature = "gizlet-os", target_os = "linux"))]
            Self::Remote(worker) => worker.reply_ready.load(Ordering::Acquire) > 0,
        }
    }
}

pub enum Art {
    Loading,
    Ready(PathBuf),
    Failed,
}

#[derive(Clone, Copy, Debug)]
struct ArtRequest {
    priority: u8,
    order: u64,
    queued: bool,
    in_flight: bool,
    retry_after: Option<f64>,
    failures: u8,
}

/// What a worker finished.
enum Done {
    Preloaded {
        featured: Option<Vec<Summary>>,
        cache: HashSet<PathBuf>,
        video_cache: HashSet<PathBuf>,
        browse_featured: Option<store::CatalogPage>,
        hero_items: Option<Vec<Summary>>,
        platform_counts: Option<BTreeMap<String, usize>>,
        runtimes_stable: Option<Vec<store::RuntimeCatalogEntry>>,
        runtimes_dev: Option<Vec<store::RuntimeCatalogEntry>>,
    },
    Origins(BTreeMap<String, Origin>),
    Home(Result<Vec<Summary>, Error>),
    /// One page of listed gizlets for a `(Games | Apps, PlatformFilter)` bucket.
    Catalog {
        seq: u64,
        key: CatalogKey,
        append: bool,
        result: Result<store::CatalogPage, Error>,
    },
    HomeScreen { seq: u64, key: BrowseKey, home: Box<store::StoreHome> },
    BrowseCached {
        seq: u64,
        key: BrowseKey,
        page: store::CatalogPage,
    },
    Browse {
        seq: u64,
        key: BrowseKey,
        append: bool,
        result: Result<store::CatalogPage, Error>,
    },
    HeroCached {
        seq: u64,
        items: Vec<Summary>,
    },
    Hero {
        seq: u64,
        result: Result<Vec<Summary>, Error>,
    },
    PlatformCounts {
        seq: u64,
        result: Result<BTreeMap<String, usize>, Error>,
    },
    RuntimeCatalog {
        seq: u64,
        channel: Channel,
        result: Result<Vec<store::RuntimeCatalogEntry>, Error>,
    },
    /// Which check, what it found, and fresh origins read off-thread.
    Updates(u64, Result<Vec<UpdateStatus>, Error>, Option<BTreeMap<String, Origin>>),
    /// What installing the gizlet an app asked for would install, for its request in `file`.
    Requested { file: PathBuf, name: String, result: Result<(store::Offer, Channel), Error> },
    Detail { seq: u64, community_rev: u64, repo: String, result: Result<Box<Detail>, Error> },
    /// Cached liked repositories for the signed-in account.
    LikesList { seq: u64, like_seq: u64, result: Result<Vec<String>, Error> },
    /// Result of an optimistic like/unlike toggle, carrying rollback state.
    Liked {
        community_seq: u64,
        seq: u64,
        repo: String,
        prev_liked: bool,
        prev_likes: u64,
        result: Result<store::LikeState, Error>,
    },
    /// Signed-in account's rating of `repo`.
    MyRating { seq: u64, rating_seq: u64, repo: String, result: Result<store::MyRating, Error> },
    /// Saved or cleared rating of `repo`.
    RatingSaved {
        seq: u64,
        repo: String,
        stars: Option<u8>,
        result: Result<store::MyRating, Error>,
    },
    /// Public comments page (preview or pagination).
    CommentsPage {
        seq: u64,
        repo: String,
        append: bool,
        result: Result<store::CommentsPage, Error>,
    },
    /// IDs of the signed-in account's comments on `repo`.
    MyComments { seq: u64, repo: String, result: Result<Vec<u64>, Error> },
    /// Result of posting a top-level comment or reply.
    CommentPosted {
        seq: u64,
        repo: String,
        parent_id: Option<u64>,
        result: Result<store::Comment, Error>,
    },
    /// Result of deleting one of the account's own comments.
    CommentDeleted { seq: u64, repo: String, id: u64, result: Result<(), Error> },
    /// What each channel offers of the gizlet from this repository, for its menu.
    Channels(String, Result<Option<Channels>, Error>),
    Search(String, Result<Vec<Summary>, Error>),
    /// A link looked up: which lookup, and the repository it leads to.
    Resolved(u64, Result<String, Error>),
    Art(String, Result<PathBuf, Error>),
    /// A Store preview MP4 video finished downloading.
    Video(String, Result<PathBuf, Error>),
    /// The site was asked whether the session is still good, with the updated account snapshot.
    AccountChecked(u64, Option<Account>),
    /// The account was told what the device is now.
    DeviceReported,
    /// The code a sign-in shows, by which sign-in.
    SignInCode(u64, DeviceCode),
    /// A sign-in that ended, approved or not, plus the current account on disk.
    SignedIn(u64, Result<Account, Error>, Option<Account>),
    SignedOut,
}

/// A sign-in waiting for its code, then for someone to approve it.
pub struct SigningIn {
    /// The code to show and where to enter it; None while it is asked for.
    pub code: Option<DeviceCode>,
    /// Whether the full-screen QR code overlay is open for this sign-in.
    pub qr: bool,
    seq: u64,
    cancel: Arc<AtomicBool>,
}

/// What the launcher should do or say about what finished.
pub enum Note {
    Cancelled { id: String, name: String },
    Installed { id: String, name: String, kind: Kind, updated: bool },
    Unpacked { id: String, name: String },
    UnpackMissingRuntime { id: String, name: String, runtimes: Vec<String> },
    UnpackFailed { name: String, message: String },
    /// The Store follows this channel for it now; its updates are being checked.
    ChannelSet { name: String, channel: Channel },
    Removed(String),
    JobFailed { id: String, error: Error },
    Failed(Error),
    /// A link led to this repository: open its page.
    Open(String),
    /// The device signed in, as this name or email.
    SignedIn(String),
    SignInFailed(Error),
    SignedOut,
    /// A community request returned 401; the expired session has been forgotten.
    SessionExpired,
    /// A community like/rating/delete call failed (non-401).
    CommunityFailed(Error),
    /// A rating was saved (`Some(stars)`) or cleared (`None`).
    RatingUpdated(Option<u8>),
    /// A comment or reply was posted.
    CommentPosted { is_reply: bool },
    /// Posting a comment or reply failed; keep the keyboard open with this error.
    CommentPostFailed(Error),
    /// One of the account's comments/replies was deleted.
    CommentDeleted,
    /// An install an app asked for, accepted in the Launcher, is queued; its request in `file` is answered.
    RequestQueued { file: PathBuf, name: String },
    /// It turned out not to be an app, which is all apps may ask for.
    RequestRefused { file: PathBuf, name: String },
    RequestFailed { file: PathBuf, error: Error },
}

/// Categorized changes observed during a Store poll tick so pure artwork
/// completions and download progress ticks never trigger unrelated catalog rebuilds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PollChanges {
    /// Any visible Store or artwork state changed (caller should bump `revision`).
    pub any: bool,
    /// Non-artwork Store state changed (lists, details, updates, jobs, origins, account).
    pub state: bool,
    /// Active/queued install job IDs or package origins changed (affects `Page::Roms`).
    pub roms_affected: bool,
}

type ArtDone = (String, Result<PathBuf, Error>);

#[derive(Clone)]
struct WorkSender {
    tx: Sender<Done>,
    ready: Arc<std::sync::atomic::AtomicUsize>,
    art_tx: Sender<ArtDone>,
    art_ready: Arc<std::sync::atomic::AtomicUsize>,
}

impl WorkSender {
    fn send(&self, done: Done) -> Result<(), mpsc::SendError<Done>> {
        match done {
            Done::Art(url, result) => {
                self.art_ready.fetch_add(1, Ordering::Release);
                match self.art_tx.send((url, result)) {
                    Ok(()) => Ok(()),
                    Err(mpsc::SendError((url, result))) => {
                        self.art_ready.fetch_sub(1, Ordering::AcqRel);
                        Err(mpsc::SendError(Done::Art(url, result)))
                    }
                }
            }
            other => {
                self.ready.fetch_add(1, Ordering::Release);
                let res = self.tx.send(other);
                if res.is_err() {
                    self.ready.fetch_sub(1, Ordering::AcqRel);
                }
                res
            }
        }
    }
}

/// Per-repo community summary counts updated after an in-flight detail GET started,
/// tagged with the monotonic `community_summary_rev` at the time of each update so
/// an older `Done::Detail` response cannot clobber newer counts in the view or cache.
#[derive(Clone, Default)]
struct CommunitySummaryPatch {
    likes: Option<(u64, u64)>,
    rating: Option<(u64, store::Rating)>,
    comments: Option<(u64, u64)>,
}

pub struct Storefront {
    store: Store,
    prefix: PathBuf,
    send: WorkSender,
    work: Receiver<Done>,
    work_ready: Arc<std::sync::atomic::AtomicUsize>,
    art_rx: Receiver<ArtDone>,
    art_ready: Arc<std::sync::atomic::AtomicUsize>,
    preload_pending: bool,
    pub home: Load<Vec<Summary>>,
    /// The lists shown are the ones saved last time, as the Store cannot be reached.
    pub saved: bool,
    home_asked: f64,
    /// The lists are being read: one request at a time writes the saved copy.
    home_pending: bool,
    pub updates: Vec<UpdateStatus>,
    /// The lowest version of each installed gizlet that runs without root, as the last update
    /// check named them; kept on the device, so the tiles say Needs update offline too.
    pub minimums: BTreeMap<String, Minimum>,
    /// An update check has succeeded since the Launcher started.
    pub checked: bool,
    /// Updates are being checked.
    pub checking: bool,
    pub update_error: Option<Error>,
    /// The last update check asked for; one that finishes after a newer was asked is dropped.
    updates_asked: u64,
    pub origins: BTreeMap<String, Origin>,
    /// What each channel offers of installed gizlets, by repository, as their menus ask.
    pub channels: HashMap<String, Load<Option<Channels>>>,
    /// The tabs, every one of [`RowKind::ALL`] once the lists are read.
    pub rows: Vec<Row>,
    /// The focused slot in each tab.
    pub cols: Vec<usize>,
    /// The tab shown: L and R go through them.
    pub tab: usize,
    /// The tab to show once the lists are read: one asked for before they were, as
    /// `store/updates` asks, or the one shown when they went away, as a change of site makes them.
    pub wanted_tab: Option<RowKind>,
    /// Selected platform filter under the Store's Games tab.
    pub games_platform: PlatformFilter,
    /// Selected platform filter under the Store's Apps tab.
    pub apps_platform: PlatformFilter,
    /// Whether D-pad focus currently sits on the Games/Apps secondary platform bar.
    pub bar_focused: bool,
    /// Cached `/api/v1/gizlets` listings per `(Games | Apps, PlatformFilter)`.
    catalog: HashMap<CatalogKey, CatalogEntry>,
    /// Remembered grid focus slot per `(Games | Apps, PlatformFilter)`.
    catalog_cols: HashMap<CatalogKey, usize>,
    /// Monotonic sequence incremented when the Store site changes so stale replies drop.
    catalog_seq: u64,
    /// Buckets with an active initial/refresh or load-more request in flight.
    in_flight_catalog: HashSet<CatalogKey>,
    /// Redesigned Store browse state (`L2`/`R2`, `Y` menu, `X` filter, 3D platform picker).
    pub section: StoreSection,
    pub store_platform: Option<usize>,
    pub plat_sel: usize,
    pub store_kind: StoreKind,
    pub store_tags: u32,
    /// Whether the active browse view is in zero-icon List mode (controlled by `Y` `ViewMode`).
    pub browse_list_mode: bool,
    /// Active Store grid column density (4..=6), synced from Launcher filter settings.
    pub grid_cols: usize,
    pub store_sel: usize,
    pub carousel: usize,
    pub carousel_prev: Option<usize>,
    pub carousel_t: f32,
    pub carousel_at: f64,
    browse_cache: HashMap<BrowseKey, BrowseEntry>,
    pub browse_rev: u64,
    browse_in_flight: HashSet<BrowseKey>,
    /// Independent `hero = true` non-emulated Gizlets in server order for `Featured`.
    hero_ranked: Vec<Summary>,
    /// Merged `StoreSection::Featured` 3D Coverflow shelf (`hero_ranked` first, padded
    /// up to 8 with `awesome = true` picks when fewer than 8 hero items are curated).
    featured_shelf: Vec<Summary>,
    home_etag: Option<String>,
    hero_downloads: Vec<Summary>,
    hero_asked: f64,
    hero_pending: bool,
    pub platform_counts: BTreeMap<String, usize>,
    platform_counts_asked: f64,
    platform_counts_pending: bool,
    pub runtime_catalog: Load<Vec<store::RuntimeCatalogEntry>>,
    runtime_catalog_asked: f64,
    runtime_catalog_pending: bool,
    pub runtime_catalog_channel: Channel,
    /// Preloaded / previously fetched runtime catalogs per channel for instant channel switches.
    runtime_catalog_saved: HashMap<Channel, Vec<store::RuntimeCatalogEntry>>,
    /// Timestamp of the last completed `check_updates` run for coalescing automatic checks.
    updates_checked_at: f64,
    /// In-memory cache of recently opened Store detail pages (`lowercase(repo) -> (Detail, fetched_at)`).
    detail_cache: HashMap<String, (Detail, f64)>,
    /// Monotonic generation bumped on sign-out / site switch so in-flight private detail replies drop.
    detail_seq: u64,
    /// Invalidates wrapped text and links even on a Ready → Ready refresh.
    pub detail_revision: u64,
    /// Lowercase repo keys with an in-flight detail fetch (dedupes rapid SWR re-opens).
    detail_in_flight: HashSet<String>,
    /// Cached `UpdateStatus` cards filtered to `!is_runtime()` (for `StoreSection::Updates`).
    pub app_update_cards: Vec<Summary>,
    /// Active manual `Y` refresh indicator (real network fetch or cooldown fake spin).
    manual_refresh: Option<ManualRefresh>,
    /// Last real manual refresh completion timestamp per section (for anti-spam cooldown).
    manual_refresh_last_real: HashMap<StoreSection, f64>,
    /// Last measured real refresh duration so cooldown fake refreshes spin identically.
    manual_refresh_last_duration: f64,
    /// Sequence counter adding tiny organic jitter to repeated fake refreshes.
    manual_refresh_fake_seq: u32,
    /// Current launcher clock (seconds) for catalog freshness and pagination backoff.
    clock: f64,
    pub detail: Option<DetailView>,
    pub comments: Option<CommentsView>,
    pub search: Option<SearchView>,
    /// Cached lowercase repositories liked by the signed-in account.
    liked_repos: Option<HashSet<String>>,
    likes_loading: bool,
    /// Monotonic generation bumped on account change / sign-out / site change so stale community replies drop.
    community_seq: u64,
    like_seq: u64,
    /// Per-repo in-flight like mutation generation (`lowercase(repo) -> seq`) so toggling
    /// gizlet B never discards gizlet A's pending rollback or count reconciliation.
    like_seqs: HashMap<String, u64>,
    rating_seq: u64,
    comments_seq: u64,
    /// Monotonic counter incremented whenever a community aggregate (likes, rating,
    /// comment count) is updated locally so an older detail GET cannot overwrite it.
    community_summary_rev: u64,
    community_summary_patches: HashMap<String, CommunitySummaryPatch>,
    /// The link lookup waited for; an older one finishing is dropped.
    pub resolving: Option<u64>,
    links: u64,
    jobs: Jobs,
    next_job_poll: Option<Instant>,
    jobs_error: Option<Error>,
    pub job: Option<Job>,
    pub queue: Vec<Job>,
    /// Cached Store summaries for active/queued jobs (keeps icon URL, color, localized
    /// name, category, and platform available on Home / All Apps after leaving Store).
    pub job_summaries: HashMap<String, Summary>,
    /// The single IPC worker replies in order. A snapshot received before the
    /// corresponding Submitted reply predates this batch, even on a slow device.
    pending_submissions: VecDeque<Vec<Job>>,
    /// Confirm queue files paired 1:1 with `pending_submissions` for host-proxy batch requests.
    #[cfg(all(feature = "gizlet-os", target_os = "linux"))]
    confirm_submissions: VecDeque<Option<(PathBuf, String)>>,
    pub art: HashMap<String, Art>,
    art_queue: VecDeque<String>,
    art_running: usize,
    /// Artwork requests are kept in one scheduling record so priority, ordering,
    /// in-flight state and retry backoff cannot drift apart.
    art_requests: HashMap<String, ArtRequest>,
    next_art_order: u64,
    /// Consecutive urgent selections, used to give adjacent work a turn.
    art_urgent_streak: usize,
    /// True while an external page (e.g. `Page::Roms`) owns `art_queue`, preventing
    /// background Store updates/preloads from clobbering its queued cover downloads.
    external_art: bool,
    /// In-memory index of PNG files currently cached under `<prefix>/device/store/cache`.
    disk_cache: HashSet<PathBuf>,
    /// Cached Store preview MP4 clips by URL (`Loading` / `Ready(PathBuf)` / `Failed`).
    videos: HashMap<String, Art>,
    video_queue: VecDeque<String>,
    video_in_flight: HashSet<String>,
    video_retry: HashMap<String, (f64, u8)>,
    video_disk_cache: HashSet<PathBuf>,
    /// Cached `featured-list.json` (or legacy cache) loaded in the background at startup
    /// so opening Store never reads disk.
    saved_featured: Option<Vec<Summary>>,
    /// True once the Store has been entered, so background preload can populate an empty loading home.
    browsing: bool,
    /// The account downloads count for, if the device is signed in.
    pub account: Option<Account>,
    pub signing_in: Option<SigningIn>,
    sign_ins: u64,
    account_seq: u64,
    /// When the site was last asked whether the session is still good.
    account_asked: f64,
    #[cfg(test)]
    pub last_install_kind: Option<Kind>,
    #[cfg(test)]
    network_disabled: bool,
}

impl Storefront {
    pub fn return_state(&self) -> ReturnStore {
        ReturnStore {
            home: self.home.clone(),
            updates: self.updates.clone(),
            cols: self.cols.clone(),
            tab: self.tab,
            detail: self.detail.as_ref().map(|detail| ReturnDetail {
                repo: detail.repo.clone(),
                preview: detail.preview.clone(),
                data: detail.data.clone(),
                focus: detail.focus,
                about_step: detail.about_step,
            }),
            search: self.search.as_ref().map(|search| ReturnSearch {
                query: search.query.clone(),
                results: search.results.clone(),
                focus: search.focus,
            }),
            games_platform: self.games_platform,
            apps_platform: self.apps_platform,
            bar_focused: self.bar_focused,
            section: self.section,
            store_platform: self.store_platform,
            plat_sel: self.plat_sel,
            store_kind: self.store_kind,
            store_tags: self.store_tags,
            store_sel: self.store_sel,
            carousel: self.carousel,
            browsing: self.browsing,
        }
    }

    pub fn ensure_browsing(&mut self) {
        if !self.browsing {
            self.browsing = true;
            if self.section == StoreSection::Updates {
                self.check_updates();
            } else if self.on_platform_picker() {
                self.ensure_platform_counts(false);
            } else {
                self.ensure_browse(false);
            }
        }
    }

    pub fn restore_state(&mut self, saved: ReturnStore) {
        self.home = saved.home;
        self.origins = self.store.all_origins(&Library::new(self.prefix.clone()));
        self.updates = saved.updates;
        self.games_platform = saved.games_platform;
        self.apps_platform = saved.apps_platform;
        self.section = saved.section;
        self.store_platform = saved.store_platform.filter(|&i| i < crate::assets::PLATFORMS.len());
        self.plat_sel = saved.plat_sel.min(crate::assets::PLATFORMS.len().saturating_sub(1));
        // Older sessions may have stopped on the removed 3D picker.
        if self.on_platform_picker() {
            self.store_platform = Some(self.plat_sel);
        }
        self.store_kind = saved.store_kind;
        self.store_tags = saved.store_tags;
        self.browsing = saved.browsing;
        self.rebuild();
        self.store_sel = saved.store_sel;
        self.carousel = saved.carousel;
        if matches!(self.home, Load::Loading) {
            self.reload(0.0);
        }
        let (games_platform, apps_platform) = (self.games_platform, self.apps_platform);
        for (row, (column, saved)) in self.rows.iter().zip(self.cols.iter_mut().zip(saved.cols)) {
            if row.kind.uses_catalog() {
                let platform = match row.kind {
                    RowKind::Games => games_platform,
                    RowKind::Apps => apps_platform,
                    _ => PlatformFilter::All,
                };
                self.catalog_cols.insert(CatalogKey { kind: row.kind, platform }, saved);
            }
            *column = saved.min(row.slots().saturating_sub(1));
        }
        self.tab = saved.tab.min(self.rows.len().saturating_sub(1));
        self.bar_focused = saved.bar_focused && self.shown().is_some_and(|row| row.kind.has_platforms());
        if self.shown().is_some_and(|row| row.kind.uses_catalog()) && !matches!(self.home, Load::Loading) {
            self.ensure_active_catalog(false);
        }
        if let Some(search) = saved.search {
            if matches!(search.results, Some(Load::Loading)) {
                self.search(search.query);
            } else {
                let count = search.results.as_ref().and_then(Load::ready).map_or(0, Vec::len);
                let focus = search.focus.min(count.saturating_sub(1));
                self.search = Some(SearchView { query: search.query, results: search.results, focus });
            }
        }
        if let Some(detail) = saved.detail {
            if matches!(detail.data, Load::Loading) {
                self.open(&detail.repo, detail.preview);
            } else {
                let repo = detail.repo.clone();
                let community_ok = detail
                    .data
                    .ready()
                    .map(|d| &d.summary)
                    .or(detail.preview.as_ref())
                    .is_some_and(|s| !s.is_web_hidden());
                self.detail = Some(DetailView {
                    repo: detail.repo,
                    preview: detail.preview,
                    data: detail.data,
                    focus: detail.focus,
                    viewer: None,
                    qr: None,
                    about_step: detail.about_step,
                    about_steps: std::cell::Cell::new(0),
                    channel: None,
                    my_rating: None,
                    my_rating_fetched: false,
                    rating_pending: false,
                    like_pending: false,
                    comments_preview: Load::Loading,
                    comments_preview_fetched: false,
                    community_col: 0,
                });
                if community_ok {
                    self.ensure_likes_loaded();
                    self.fetch_comments_preview(&repo);
                    self.fetch_my_rating(&repo);
                }
            }
        }
        if self.browsing {
            if self.section == StoreSection::Updates {
                self.check_updates();
            } else if self.on_platform_picker() {
                self.ensure_platform_counts(false);
            } else {
                self.ensure_browse(false);
            }
        }
        self.want_shown();
    }

    /// The Store of the library at `prefix`, which its workers open again.
    pub fn new(library: &Library, prefix: PathBuf) -> Storefront {
        #[cfg(not(test))]
        let store = Store::new(library);
        // Unit tests run outside the offline CI sandbox on developer machines:
        // pin Store to an unreachable loopback endpoint so background Storefront
        // work never triggers public STUN/DoH or live gizlet.io/gizlet.cc traffic.
        #[cfg(test)]
        let store = Store::with_api(library, "http://127.0.0.1:9");
        // Tests have no systemd to run the Store's service: like a computer, they queue jobs here.
        #[cfg(all(feature = "gizlet-os", target_os = "linux", not(test)))]
        let jobs = Jobs::Remote(RemoteWorker::start(gizlet_packages::store_jobs::Remote::new(library), store.clone(), prefix.clone()));
        #[cfg(any(test, not(all(feature = "gizlet-os", target_os = "linux"))))]
        let jobs = Jobs::Local(Queue::new(prefix.clone(), Some(store.clone())));
        Storefront::with_store(library, store, prefix, jobs)
    }

    fn with_store(library: &Library, store: Store, prefix: PathBuf, jobs: Jobs) -> Storefront {
        let (tx, work) = mpsc::channel();
        let work_ready = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (art_tx, art_rx) = mpsc::channel();
        let art_ready = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let send = WorkSender {
            tx,
            ready: Arc::clone(&work_ready),
            art_tx,
            art_ready: Arc::clone(&art_ready),
        };
        Storefront {
            origins: store.all_origins(library),
            account: store.device().account(),
            minimums: store.minimums(),
            store,
            prefix,
            send,
            work,
            work_ready,
            art_rx,
            art_ready,
            preload_pending: false,
            home: Load::Loading,
            saved: false,
            home_asked: f64::NEG_INFINITY,
            home_pending: false,
            updates: Vec::new(),
            checked: false,
            checking: false,
            update_error: None,
            updates_asked: 0,
            channels: HashMap::new(),
            rows: Vec::new(),
            cols: Vec::new(),
            tab: 0,
            wanted_tab: None,
            games_platform: PlatformFilter::All,
            apps_platform: PlatformFilter::All,
            bar_focused: false,
            catalog: HashMap::new(),
            catalog_cols: HashMap::new(),
            catalog_seq: 0,
            in_flight_catalog: HashSet::new(),
            section: StoreSection::Featured,
            store_platform: None,
            plat_sel: 0,
            store_kind: StoreKind::All,
            store_tags: 0,
            browse_list_mode: false,
            grid_cols: STORE_COLUMNS,
            store_sel: 0,
            carousel: 0,
            carousel_prev: None,
            carousel_t: 1.0,
            carousel_at: 0.0,
            browse_cache: HashMap::new(),
            browse_rev: 0,
            browse_in_flight: HashSet::new(),
            hero_ranked: Vec::new(),
            featured_shelf: Vec::new(),
            home_etag: None,
            hero_downloads: Vec::new(),
            hero_asked: f64::NEG_INFINITY,
            hero_pending: false,
            platform_counts: BTreeMap::new(),
            platform_counts_asked: f64::NEG_INFINITY,
            platform_counts_pending: false,
            runtime_catalog: Load::Loading,
            runtime_catalog_asked: f64::NEG_INFINITY,
            runtime_catalog_pending: false,
            runtime_catalog_channel: Channel::Stable,
            runtime_catalog_saved: HashMap::new(),
            updates_checked_at: f64::NEG_INFINITY,
            detail_cache: HashMap::new(),
            detail_seq: 0,
            detail_revision: 0,
            detail_in_flight: HashSet::new(),
            app_update_cards: Vec::new(),
            manual_refresh: None,
            manual_refresh_last_real: HashMap::new(),
            manual_refresh_last_duration: MANUAL_REFRESH_DEFAULT_SECS,
            manual_refresh_fake_seq: 0,
            clock: 0.0,
            detail: None,
            comments: None,
            search: None,
            liked_repos: None,
            likes_loading: false,
            community_seq: 0,
            like_seq: 0,
            like_seqs: HashMap::new(),
            rating_seq: 0,
            comments_seq: 0,
            community_summary_rev: 0,
            community_summary_patches: HashMap::new(),
            resolving: None,
            links: 0,
            jobs,
            next_job_poll: Some(Instant::now()),
            jobs_error: None,
            job: None,
            queue: Vec::new(),
            job_summaries: HashMap::new(),
            pending_submissions: VecDeque::new(),
            #[cfg(all(feature = "gizlet-os", target_os = "linux"))]
            confirm_submissions: VecDeque::new(),
            art: HashMap::new(),
            art_queue: VecDeque::new(),
            art_running: 0,
            art_requests: HashMap::new(),
            next_art_order: 0,
            art_urgent_streak: 0,
            external_art: false,
            disk_cache: HashSet::new(),
            videos: HashMap::new(),
            video_queue: VecDeque::new(),
            video_in_flight: HashSet::new(),
            video_retry: HashMap::new(),
            video_disk_cache: HashSet::new(),
            saved_featured: None,
            browsing: false,
            signing_in: None,
            sign_ins: 0,
            account_seq: 0,
            account_asked: f64::NEG_INFINITY,
            #[cfg(test)]
            last_install_kind: None,
            #[cfg(test)]
            network_disabled: false,
        }
    }

    /// Reads `featured-list.json`, persistent Store browse/platform/runtime caches,
    /// and the art cache directory on the shared Store worker right after startup
    /// so opening Store or Runtimes does zero main-thread disk I/O.
    pub fn preload(&mut self) {
        self.preload_pending = true;
        let featured_key = BrowseKey {
            section: StoreSection::Featured,
            platform: None,
            kind: StoreKind::All,
            tags_mask: 0,
        };
        let featured_query = Self::query_for(featured_key);
        let hero_query = Self::hero_query();
        let prefix = self.prefix.clone();
        self.spawn(move |store| {
            gizlet_base::platforms::load_into_current(&prefix);
            let browse_featured = store.load_browse_cache(&featured_query);
            let hero_items = store
                .load_browse_cache(&hero_query)
                .filter(|p| !p.has_more())
                .map(|p| p.gizlets)
                .or_else(|| store.cached_home().map(|h| h.hero.gizlets));
            let platform_counts = store
                .load_platform_counts_cache()
                .or_else(|| store.cached_home().map(|h| h.counts));
            Done::Preloaded {
                featured: store.featured_saved(),
                cache: store.scan_cache(),
                video_cache: store.scan_video_cache(),
                browse_featured,
                hero_items,
                platform_counts,
                runtimes_stable: store.load_runtimes_cache(Channel::Stable),
                runtimes_dev: store.load_runtimes_cache(Channel::Dev),
            }
        });
    }

    /// Refreshes package origins (apps, services, and runtimes) off the UI thread.
    pub fn refresh_origins_async(&self) {
        let prefix = self.prefix.clone();
        self.spawn(move |store| Done::Origins(store.all_origins(&Library::new(prefix))));
    }

    /// Drops cache entries whose files were removed from disk (reported by the decode pool),
    /// and re-queues visible Store artwork when Store owns the art queue. Returns `true`
    /// when any tracked entry was invalidated (allowing external callers like `Page::Roms`
    /// to re-queue their visible icons).
    pub fn evict_missing(&mut self, paths: &[PathBuf]) -> bool {
        if paths.is_empty() {
            return false;
        }
        let mut affected = false;
        for path in paths {
            if self.disk_cache.remove(path) {
                affected = true;
            }
            for state in self.art.values_mut() {
                if matches!(state, Art::Ready(existing) if existing == path) {
                    *state = Art::Failed;
                    affected = true;
                }
            }
        }
        if affected && !self.external_art {
            self.want_shown();
        }
        affected
    }

    /// The Store and its files, as the device's account lives beside them.
    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Starts signing the device in: asks for a code, then waits until it is
    /// approved, it expires or [`Storefront::cancel_sign_in`].
    pub fn sign_in(&mut self) {
        self.start_sign_in(|device, show, cancelled| {
            let code = device.sign_in_code()?;
            show(code.clone());
            // Sessions a sign-out set aside while the site could not be reached end now.
            let leftovers = device.clone();
            std::thread::spawn(move || leftovers.end_detached_sessions());
            device.sign_in(&code, cancelled)
        });
    }

    /// Runs a sign-in on a worker: `work` shows its code, and stops once cancelled.
    fn start_sign_in<W>(&mut self, work: W)
    where
        W: FnOnce(&Device, &dyn Fn(DeviceCode), &dyn Fn() -> bool) -> Result<Account, Error> + Send + 'static,
    {
        if self.signing_in.is_some() {
            return;
        }
        self.sign_ins += 1;
        self.account_seq += 1;
        let seq = self.sign_ins;
        let cancel = Arc::new(AtomicBool::new(false));
        self.signing_in = Some(SigningIn { code: None, qr: false, seq, cancel: cancel.clone() });
        let (device, send) = (self.store.device().clone(), self.send.clone());
        std::thread::spawn(move || {
            let show = |code: DeviceCode| {
                let _ = send.send(Done::SignInCode(seq, code));
            };
            let result = work(&device, &show, &|| cancel.load(Ordering::Acquire));
            let disk_account = if result.is_ok() { device.account() } else { None };
            let _ = send.send(Done::SignedIn(seq, result, disk_account));
        });
    }

    #[cfg(test)]
    pub fn sign_in_with<W>(&mut self, work: W)
    where
        W: FnOnce(&Device, &dyn Fn(DeviceCode), &dyn Fn() -> bool) -> Result<Account, Error> + Send + 'static,
    {
        self.start_sign_in(work);
    }

    pub fn cancel_sign_in(&mut self) {
        if let Some(signing_in) = self.signing_in.take() {
            signing_in.cancel.store(true, Ordering::Release);
        }
    }

    /// The site no longer knows the device's session, as another part of the
    /// Launcher found: it is signed out, with nothing to end.
    pub fn forget_account(&mut self) {
        self.account_seq += 1;
        self.account = None;
        self.reset_account_community();
        self.invalidate_account_details();
    }

    fn reset_account_community(&mut self) {
        self.community_seq = self.community_seq.wrapping_add(1);
        self.like_seq = self.like_seq.wrapping_add(1);
        self.like_seqs.clear();
        self.rating_seq = self.rating_seq.wrapping_add(1);
        self.community_summary_patches.clear();
        self.liked_repos = None;
        self.likes_loading = false;
        if let Some(detail) = self.detail.as_mut() {
            detail.my_rating = None;
            detail.my_rating_fetched = false;
            detail.rating_pending = false;
            detail.like_pending = false;
        }
        if let Some(comments) = self.comments.as_mut() {
            comments.my_ids.clear();
            comments.posting = false;
        }
    }

    fn invalidate_account_details(&mut self) {
        self.detail_seq = self.detail_seq.wrapping_add(1);
        self.detail_cache.clear();
        self.detail_in_flight.clear();
        // A session can expire while viewing a private page. Drop the old
        // preview as well and fetch again with the current access rights.
        if let Some(view) = self.detail.take() {
            self.open(&view.repo, None);
        }
    }

    fn set_account(&mut self, account: Option<Account>) {
        let identity = |a: &Account| (a.origin.clone(), a.user_id.clone(), a.email.clone());
        let changed = self.account.as_ref().map(identity) != account.as_ref().map(identity);
        self.account = account;
        if changed {
            self.reset_account_community();
            if self.account.is_some() {
                self.ensure_likes_loaded();
                if let Some(repo) = self.comments.as_ref().map(|c| c.repo.clone()) {
                    self.fetch_my_comments(&repo);
                }
            }
            self.invalidate_account_details();
        }
    }

    /// Forgets the session at once, then ends it on the site in the background.
    pub fn sign_out(&mut self) {
        self.cancel_sign_in();
        self.store.device().detach_session();
        self.forget_account();
        self.spawn(|store| {
            store.device().end_detached_sessions();
            Done::SignedOut
        });
    }

    fn spawn(&self, work: impl FnOnce(&Store) -> Done + Send + 'static) {
        self.spawn_multi(move |store, send| {
            let _ = send.send(work(store));
        });
    }

    fn spawn_multi(&self, work: impl FnOnce(&Store, &WorkSender) + Send + 'static) {
        #[cfg(test)]
        if self.network_disabled {
            return;
        }
        let (store, send) = (self.store.clone(), self.send.clone());
        let job = Box::new(move || work(&store, &send));
        if let Some(pool) = store_pool() {
            match pool.tx.send(job) {
                Ok(()) => return,
                Err(mpsc::SendError(job)) => {
                    std::thread::spawn(job);
                    return;
                }
            }
        }
        std::thread::spawn(job);
    }

    pub fn site_changed(&mut self, browsing: Option<f64>) {
        // A sign-in asks the site it started with: start it again on the new one.
        self.cancel_sign_in();
        let (tx, work) = mpsc::channel();
        self.work_ready = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (art_tx, art_rx) = mpsc::channel();
        self.art_ready = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        self.send = WorkSender {
            tx,
            ready: Arc::clone(&self.work_ready),
            art_tx,
            art_ready: Arc::clone(&self.art_ready),
        };
        self.work = work;
        self.art_rx = art_rx;
        self.preload_pending = false;
        self.home = Load::Loading;
        self.saved = false;
        self.home_asked = f64::NEG_INFINITY;
        self.home_pending = false;
        self.catalog_seq += 1;
        self.catalog.clear();
        self.in_flight_catalog.clear();
        self.browse_cache.clear();
        self.browse_rev = self.browse_rev.wrapping_add(1);
        self.browse_in_flight.clear();
        self.hero_ranked.clear();
        self.featured_shelf.clear();
        self.home_etag = None;
        self.hero_downloads.clear();
        self.hero_asked = f64::NEG_INFINITY;
        self.hero_pending = false;
        self.platform_counts.clear();
        self.platform_counts_asked = f64::NEG_INFINITY;
        self.platform_counts_pending = false;
        self.runtime_catalog = Load::Loading;
        self.runtime_catalog_asked = f64::NEG_INFINITY;
        self.runtime_catalog_pending = false;
        self.runtime_catalog_saved.clear();
        self.updates_checked_at = f64::NEG_INFINITY;
        self.manual_refresh = None;
        self.manual_refresh_last_real.clear();
        self.detail_seq = self.detail_seq.wrapping_add(1);
        self.detail_cache.clear();
        self.detail_in_flight.clear();
        let comments = self.comments.take();
        self.comments_seq = self.comments_seq.wrapping_add(1);
        self.reset_account_community();
        self.app_update_cards.clear();
        self.updates.clear();
        // The updates found are gone: Update All checks again before queueing.
        self.checked = false;
        self.checking = false;
        self.update_error = None;
        self.channels.clear();
        self.resolving = None;
        self.art.clear();
        self.art_queue.clear();
        self.art_running = 0;
        self.art_requests.clear();
        self.next_art_order = 0;
        self.art_urgent_streak = 0;
        self.external_art = false;
        self.videos.clear();
        self.video_queue.clear();
        self.video_in_flight.clear();
        self.video_retry.clear();
        let active_job_icons: Vec<String> = self
            .jobs()
            .into_iter()
            .filter(|(job, _)| Self::is_download_job(job))
            .filter_map(|(job, _)| self.summary_for_job(job)?.device_icon_url.clone())
            .collect();
        for url in active_job_icons {
            self.want(&url);
        }
        if self.saved_featured.is_none() {
            self.preload();
        }
        let search = self.search.take();
        let detail = self.detail.take();
        self.rebuild();
        if let Some(now) = browsing {
            self.enter(now);
            if let Some(search) = search {
                if search.results.is_some() {
                    self.search(search.query);
                } else {
                    self.search = Some(search);
                }
            }
            if let Some(detail) = detail {
                self.open(&detail.repo, None);
            }
            if let Some(prev) = comments {
                let repo = prev.repo;
                self.comments = Some(CommentsView {
                    repo: repo.clone(),
                    title: prev.title,
                    icon_url: None,
                    comments: Load::Loading,
                    total_count: 0,
                    next_cursor: None,
                    loading_more: false,
                    my_ids: HashSet::new(),
                    expanded_threads: HashSet::new(),
                    focus: 0,
                    body_step: 0,
                    body_steps: std::cell::Cell::new(0),
                    from_teaser: prev.from_teaser,
                    posting: false,
                });
                if let Some(d) = self.detail.as_mut().filter(|d| d.repo.eq_ignore_ascii_case(&repo)) {
                    d.comments_preview_fetched = true;
                }
                self.comments_seq = self.comments_seq.wrapping_add(1);
                let seq = self.comments_seq;
                let repo_c = repo.clone();
                self.spawn(move |store| Done::CommentsPage {
                    seq,
                    repo: repo_c.clone(),
                    append: false,
                    result: store.comments(&repo_c, None),
                });
                if self.account.is_some() {
                    self.fetch_my_comments(&repo);
                }
            }
        }
    }

    pub fn cancel(&mut self, id: &str) -> Result<(), Error> {
        if let Some(job) = self.job.as_mut().filter(|job| job.id == id && job.can_cancel) {
            job.cancelling = true;
        }
        self.next_job_poll = Some(Instant::now());
        self.jobs.cancel(id)
    }

    pub fn jobs(&self) -> impl Iterator<Item = (&Job, JobStatus)> {
        self.job
            .iter()
            .map(|job| (job, JobStatus::active(job)))
            .chain(self.queue.iter().map(|job| {
                (job, if job.unpacking { JobStatus::UnpackQueued } else { JobStatus::Queued })
            }))
    }

    pub fn job_for(&self, repo: &str) -> Option<(&Job, JobStatus)> {
        self.jobs().find(|(job, _)| job.repo.eq_ignore_ascii_case(repo))
    }

    /// True for jobs that download or install Store packages/assets (not removals, channel switches, or local `.gzl` unpacks).
    pub fn is_download_job(job: &Job) -> bool {
        !job.removing && !job.unpacking && job.switching.is_none()
    }

    /// True for background jobs unpacking a `.gzl` archive dropped into `/media/tf1/apps/`.
    pub fn is_unpack_job(job: &Job) -> bool {
        job.unpacking
    }

    /// Active + queued download/install/upgrade jobs.
    pub fn active_download_count(&self) -> usize {
        self.jobs().filter(|(job, _)| Self::is_download_job(job)).count()
    }

    /// Active + queued dropped `.gzl` unpack jobs.
    pub fn active_unpack_count(&self) -> usize {
        self.jobs().filter(|(job, _)| Self::is_unpack_job(job)).count()
    }

    /// Total active + queued jobs of any kind.
    pub fn active_jobs_count(&self) -> usize {
        usize::from(self.job.is_some()) + self.queue.len()
    }

    /// Percentage (`0..=100`) of the currently running download job when bytes/total are known.
    pub fn active_download_percent(&self) -> Option<u64> {
        let job = self.job.as_ref().filter(|j| Self::is_download_job(j))?;
        match JobStatus::active(job) {
            JobStatus::Downloading(bytes, total) if total > 0 => Some(JobStatus::percent(bytes, total)),
            _ => None,
        }
    }

    /// Percentage (`0..=100`) of the currently running dropped `.gzl` unpack job when known.
    pub fn active_unpack_percent(&self) -> Option<u64> {
        let job = self.job.as_ref().filter(|j| Self::is_unpack_job(j))?;
        match JobStatus::active(job) {
            JobStatus::Unpacking(bytes, total) | JobStatus::Downloading(bytes, total) if total > 0 => {
                Some(JobStatus::percent(bytes, total))
            }
            _ => None,
        }
    }

    /// True while the active job displays an animated spinner (`Preparing` / `Installing` / `Unpacking(_, 0)` / `Cancelling` / `Removing`).
    pub fn job_spinning(&self) -> bool {
        self.job.as_ref().is_some_and(|job| JobStatus::active(job).spinning())
    }

    /// Active or queued download/install/upgrade job matching `repo` (when non-empty) or `id`.
    pub fn download_job_for(&self, repo: &str, id: &str) -> Option<(&Job, JobStatus)> {
        let found = if !repo.is_empty() {
            self.job_for(repo).or_else(|| self.job_for_id(id))
        } else {
            self.job_for_id(id)
        };
        found.filter(|(job, _)| Self::is_download_job(job))
    }

    /// Active or queued dropped `.gzl` unpack job for `id`.
    pub fn unpack_job_for(&self, id: &str) -> Option<(&Job, JobStatus)> {
        self.job_for_id(id).filter(|(job, _)| Self::is_unpack_job(job))
    }

    /// Looks up a cached Store [`Summary`] for an active/queued job across `job_summaries`,
    /// open detail view, browse caches, updates, featured list, and search results.
    pub fn summary_for_job_id(&self, id: &str, repo: &str) -> Option<&Summary> {
        if let Some(s) = self.job_summaries.get(id) {
            return Some(s);
        }
        let matches = |s: &Summary| s.id == id || (!repo.is_empty() && s.repo.eq_ignore_ascii_case(repo));
        if let Some(s) = self.detail.as_ref().and_then(|d| d.summary()).filter(|s| matches(s)) {
            return Some(s);
        }
        if let Some(s) = self.app_update_cards.iter().find(|s| matches(s)) {
            return Some(s);
        }
        for entry in self.browse_cache.values() {
            if let Some(list) = entry.state.ready() {
                if let Some(s) = list.iter().find(|s| matches(s)) {
                    return Some(s);
                }
            }
        }
        if let Some(list) = self.home.ready() {
            if let Some(s) = list.iter().find(|s| matches(s)) {
                return Some(s);
            }
        }
        if let Some(list) = self.saved_featured.as_deref() {
            if let Some(s) = list.iter().find(|s| matches(s)) {
                return Some(s);
            }
        }
        if let Some(list) = self.search.as_ref().and_then(|s| s.results.as_ref()).and_then(Load::ready) {
            if let Some(s) = list.iter().find(|s| matches(s)) {
                return Some(s);
            }
        }
        None
    }

    /// Looks up a cached Store [`Summary`] for `job`.
    pub fn summary_for_job(&self, job: &Job) -> Option<&Summary> {
        self.summary_for_job_id(&job.id, &job.repo)
    }

    /// The queued or active job for the gizlet with this ID, wherever it was asked for.
    pub fn job_for_id(&self, id: &str) -> Option<(&Job, JobStatus)> {
        self.jobs().find(|(job, _)| job.id == id)
    }

    /// Updates the launcher clock used for catalog freshness and pagination backoff.
    pub fn set_clock(&mut self, now: f64) {
        self.clock = now;
    }

    /// Selected platform filter for `RowKind::Games` or `RowKind::Apps`.
    pub fn platform_for(&self, kind: RowKind) -> PlatformFilter {
        match kind {
            RowKind::Games => self.games_platform,
            RowKind::Apps => self.apps_platform,
            _ => PlatformFilter::All,
        }
    }

    /// Selected platform filter for the currently shown tab, if it supports platforms.
    pub fn active_platform(&self) -> Option<PlatformFilter> {
        let kind = self.shown()?.kind;
        kind.has_platforms().then(|| self.platform_for(kind))
    }

    /// Render status of the active catalog tab (`Games`, `Apps`, or `Services`).
    pub fn active_catalog_status(&self) -> CatalogStatus<'_> {
        let Some(row) = self.shown().filter(|r| r.kind.uses_catalog()) else {
            return CatalogStatus::Ready { offline_fallback: false };
        };
        let key = CatalogKey { kind: row.kind, platform: self.platform_for(row.kind) };
        match self.catalog.get(&key) {
            Some(CatalogEntry { state: Load::Ready(_), .. }) => CatalogStatus::Ready { offline_fallback: false },
            Some(CatalogEntry { state: Load::Loading, .. })
                if key.platform != PlatformFilter::All || row.slots() == 0 =>
            {
                CatalogStatus::Loading
            }
            Some(CatalogEntry { state: Load::Loading, .. }) => CatalogStatus::Ready { offline_fallback: false },
            Some(CatalogEntry { state: Load::Failed(err), .. }) => {
                if row.slots() > 0 {
                    CatalogStatus::Ready { offline_fallback: true }
                } else {
                    CatalogStatus::Failed(err)
                }
            }
            None => CatalogStatus::Ready { offline_fallback: self.saved },
        }
    }

    /// True while the active catalog tab is showing an offline `featured-list.json` fallback.
    pub fn active_catalog_offline_fallback(&self) -> bool {
        matches!(self.active_catalog_status(), CatalogStatus::Ready { offline_fallback: true })
    }

    /// True while the active catalog tab is loading another page of results.
    pub fn active_catalog_loading_more(&self) -> bool {
        let Some(row) = self.shown().filter(|r| r.kind.uses_catalog()) else { return false };
        let key = CatalogKey { kind: row.kind, platform: self.platform_for(row.kind) };
        self.catalog.get(&key).is_some_and(|entry| entry.loading_more)
    }

    /// Re-fetches the currently shown catalog tab (`Games`, `Apps`, or `Services`).
    pub fn retry_active_catalog(&mut self) {
        self.ensure_active_catalog(true);
    }

    /// Retries any Store view currently stuck in a failed state when the device
    /// transitions from offline to online (e.g. Wi-Fi obtains an IP or USB
    /// reverse internet sharing comes online).
    pub fn retry_failed_on_reconnect(&mut self, now: f64) -> bool {
        self.clock = now;
        let mut retried = false;
        if self.update_error.is_some() && !self.checking {
            self.check_updates();
            retried = true;
        }
        if self.section == StoreSection::Platforms
            && self.on_platform_picker()
            && self.platform_counts.is_empty()
            && self.platform_counts_asked.is_finite()
            && !self.platform_counts_pending
        {
            self.ensure_platform_counts(true);
            retried = true;
        }
        if matches!(self.browse_status(), CatalogStatus::Failed(_)) {
            self.ensure_browse(true);
            retried = true;
        }
        if matches!(self.home, Load::Failed(_)) && !self.home_pending {
            self.reload(now);
            retried = true;
        }
        if matches!(self.active_catalog_status(), CatalogStatus::Failed(_)) {
            self.retry_active_catalog();
            retried = true;
        }
        retried
    }

    /// Ensures the active `Games`, `Apps`, or `Services` catalog bucket is populated and fresh.
    fn ensure_active_catalog(&mut self, force: bool) {
        let Some(row) = self.shown().filter(|r| r.kind.uses_catalog()) else { return };
        let kind = row.kind;
        let platform = self.platform_for(kind);
        let key = CatalogKey { kind, platform };
        if self.in_flight_catalog.contains(&key) {
            return;
        }
        let fresh = !force
            && self
                .catalog
                .get(&key)
                .is_some_and(|entry| matches!(entry.state, Load::Ready(_)) && self.clock - entry.fetched_at < HOME_FRESH);
        if fresh {
            return;
        }
        let has_ready = self.catalog.get(&key).is_some_and(|entry| matches!(entry.state, Load::Ready(_)));
        if !has_ready {
            self.catalog.insert(
                key,
                CatalogEntry {
                    state: Load::Loading,
                    next_cursors: Vec::new(),
                    loading_more: false,
                    fetched_at: f64::NEG_INFINITY,
                    more_retry_after: f64::NEG_INFINITY,
                },
            );
            self.rebuild_platform_row(kind, false);
        }
        self.in_flight_catalog.insert(key);
        let seq = self.catalog_seq;
        let category = kind.api_category();
        let slug = platform.api_slug();
        self.spawn(move |store| Done::Catalog {
            seq,
            key,
            append: false,
            result: match category {
                Some(category) => store.list_catalog(category, slug, None),
                None => store.list_services_catalog(None),
            },
        });
    }

    /// Triggers pagination when focus reaches the last two rows of a catalog tab.
    fn maybe_load_more(&mut self, columns: usize) {
        let Some(row) = self.shown().filter(|r| r.kind.uses_catalog()) else { return };
        let kind = row.kind;
        let platform = self.platform_for(kind);
        let key = CatalogKey { kind, platform };
        if self.in_flight_catalog.contains(&key) {
            return;
        }
        let focus_row = self.col() / columns.max(1);
        let Some(entry) = self.catalog.get_mut(&key) else { return };
        let Load::Ready(items) = &entry.state else { return };
        if entry.loading_more
            || self.clock < entry.more_retry_after
            || !entry.next_cursors.iter().any(|c| c.as_deref().is_some_and(|s| !s.is_empty()))
        {
            return;
        }
        let total_rows = items.len().div_ceil(columns.max(1));
        if focus_row + 2 < total_rows {
            return;
        }
        entry.loading_more = true;
        let cursors = entry.next_cursors.clone();
        self.in_flight_catalog.insert(key);
        let seq = self.catalog_seq;
        let category = kind.api_category();
        let slug = platform.api_slug();
        self.spawn(move |store| Done::Catalog {
            seq,
            key,
            append: true,
            result: match category {
                Some(category) => store.list_catalog(category, slug, Some(&cursors)),
                None => store.list_services_catalog(Some(&cursors)),
            },
        });
    }

    /// The Store opens: the lists, unless read a moment ago, and the updates.
    pub fn enter(&mut self, now: f64) {
        self.clock = now;
        self.browsing = true;
        self.refresh_origins_async();
        if now - self.account_asked >= HOME_FRESH {
            self.check_account(now);
        }
        if self.account.is_some() {
            self.ensure_likes_loaded();
        }
        if self.rows.is_empty() {
            if let Some(saved) = self.saved_featured.clone() {
                self.home = Load::Ready(saved);
                self.saved = true;
                self.rebuild();
            }
        }
        self.ensure_browse(false);
        if self.on_platform_picker() {
            self.ensure_platform_counts(false);
        }
        self.check_updates_if_stale();
        // Art that failed last time, offline say, is asked for again.
        self.want_shown();
    }

    /// Asks the site in the background whether the session is still good, and
    /// ends sessions a sign-out could not end while offline.
    pub fn check_account(&mut self, now: f64) {
        self.account_asked = now;
        self.account_seq += 1;
        let seq = self.account_seq;
        self.spawn(move |store| {
            store.device().check_account();
            Done::AccountChecked(seq, store.device().account())
        });
    }

    /// Tells the account in the background what the device is now, after its
    /// hostname changed; nothing while signed out.
    pub fn report_device(&mut self) {
        self.spawn(|store| {
            store.device().report();
            Done::DeviceReported
        });
    }

    /// Reads the lists again; the saved ones show meanwhile, as when offline.
    pub fn reload(&mut self, now: f64) {
        self.clock = now;
        if self.home_pending {
            return;
        }
        self.home_pending = true;
        self.home_asked = now;
        if self.rows.is_empty() {
            if let Some(saved) = self.saved_featured.clone() {
                self.home = Load::Ready(saved);
                self.saved = true;
                self.rebuild();
            } else {
                self.home = Load::Loading;
            }
        }
        self.spawn(|store| {
            let _ = store.sync_platforms();
            Done::Home(store.featured())
        });
    }

    #[cfg(test)]
    pub fn refresh_origins(&mut self) {
        self.origins = self.store.all_origins(&Library::new(self.prefix.clone()));
    }

    /// Checks every installed gizlet from the Store for an update on its channel.
    pub fn check_updates(&mut self) {
        self.checking = true;
        self.update_error = None;
        self.updates_asked += 1;
        let (seq, prefix) = (self.updates_asked, self.prefix.clone());
        self.spawn(move |store| {
            let library = Library::new(prefix);
            let result = store.updates(&library);
            let origins = result.is_ok().then(|| store.all_origins(&library));
            Done::Updates(seq, result, origins)
        });
    }

    /// Checks for updates unless one is already running or succeeded within [`UPDATES_FRESH`].
    pub fn check_updates_if_stale(&mut self) {
        if self.checking {
            return;
        }
        if self.checked && self.clock - self.updates_checked_at < UPDATES_FRESH {
            return;
        }
        self.check_updates();
    }

    /// Asks what each channel offers of the gizlet from `repo`, unless that is on its way; what
    /// was known shows meanwhile.
    pub fn want_channels(&mut self, repo: &str) {
        match self.channels.get(repo) {
            Some(Load::Loading) => return,
            Some(Load::Ready(_)) => {}
            _ => {
                self.channels.insert(repo.to_string(), Load::Loading);
            }
        }
        let repo = repo.to_string();
        self.spawn(move |store| {
            let got = store.detail(&repo).map(|d| d.summary.channels);
            Done::Channels(repo, got)
        });
    }

    pub fn loading(&self) -> bool {
        self.is_manual_refreshing()
            || (self.home_pending && matches!(self.home, Load::Loading))
            || matches!(self.active_catalog_status(), CatalogStatus::Loading)
            || self.active_catalog_loading_more()
            || (!self.on_platform_picker()
                && self.section != StoreSection::Updates
                && self.active_browse_key().is_some_and(|k| self.browse_in_flight.contains(&k))
                && matches!(self.browse_status(), CatalogStatus::Loading))
            || (self.section == StoreSection::Updates && self.checking && self.app_update_cards.is_empty())
            || self.browse_loading_more()
            || self.resolving.is_some()
            || self.job.as_ref().is_some_and(|job| JobStatus::active(job).spinning())
            || self.detail.as_ref().is_some_and(|d| {
                matches!(d.data, Load::Loading)
                    || d.rating_pending
                    || d.like_pending
                    || self.likes_loading()
                    || d.data.ready().is_some_and(|data| {
                        data.device_screenshots.iter().any(|url| matches!(self.art.get(url), Some(Art::Loading)))
                            || data.mp4_videos().iter().any(|v| matches!(self.videos.get(&v.url), Some(Art::Loading)))
                    })
            })
            || self.comments.as_ref().is_some_and(|c| {
                matches!(c.comments, Load::Loading) || c.loading_more || c.posting
            })
            || self.search.as_ref().is_some_and(|s| matches!(s.results, Some(Load::Loading)))
    }

    /// True while a manual `Y` Store refresh (real or anti-spam cooldown fake) is visibly spinning.
    pub fn is_manual_refreshing(&self) -> bool {
        self.manual_refresh.is_some_and(|mr| mr.section == self.section)
    }

    fn section_network_busy(&self, section: StoreSection) -> bool {
        match section {
            StoreSection::Updates => self.checking,
            StoreSection::Platforms if self.on_platform_picker() => self.platform_counts_pending,
            StoreSection::Featured => {
                self.hero_pending
                    || self
                        .active_browse_key()
                        .is_some_and(|k| k.section == section && self.browse_in_flight.contains(&k))
            }
            _ => self
                .active_browse_key()
                .is_some_and(|k| k.section == section && self.browse_in_flight.contains(&k)),
        }
    }

    /// Triggered by pressing `Y` in Store browsing:
    /// - If already refreshing (or network refresh already in flight), ignored (`false`).
    /// - If outside the 20 s per-section cooldown, performs a real forced refresh while guaranteeing
    ///   at least `MANUAL_REFRESH_MIN_SECS` of spinner feedback.
    /// - If within the 20 s cooldown, runs an indistinguishable client-side fake refresh for the
    ///   exact same duration as the last real refresh (with tiny natural jitter) and zero network I/O.
    pub fn trigger_manual_refresh(&mut self) -> bool {
        let section = self.section;
        if self.manual_refresh.is_some() || self.section_network_busy(section) {
            return false;
        }
        let now = self.clock;
        let in_cooldown = self
            .manual_refresh_last_real
            .get(&section)
            .is_some_and(|&last| now - last < MANUAL_REFRESH_COOLDOWN_SECS);
        if in_cooldown {
            const JITTER: [f64; 4] = [0.0, 0.05, -0.04, 0.03];
            let seq = self.manual_refresh_fake_seq;
            self.manual_refresh_fake_seq = seq.wrapping_add(1);
            let base = self
                .manual_refresh_last_duration
                .clamp(MANUAL_REFRESH_CLAMP_MIN, MANUAL_REFRESH_CLAMP_MAX);
            let dur = (base + JITTER[(seq as usize) % JITTER.len()])
                .clamp(MANUAL_REFRESH_CLAMP_MIN, MANUAL_REFRESH_CLAMP_MAX);
            self.manual_refresh = Some(ManualRefresh {
                section,
                started_at: now,
                min_until: now + dur,
                real: false,
                network_done_at: Some(now),
            });
            return true;
        }

        self.manual_refresh = Some(ManualRefresh {
            section,
            started_at: now,
            min_until: now + MANUAL_REFRESH_MIN_SECS,
            real: true,
            network_done_at: None,
        });
        match section {
            StoreSection::Updates => self.check_updates(),
            StoreSection::Platforms if self.on_platform_picker() => self.ensure_platform_counts(true),
            _ => self.ensure_browse(true),
        }
        true
    }

    /// Advances active manual `Y` refresh state; returns `true` when the spinner finishes.
    fn tick_manual_refresh(&mut self) -> bool {
        let Some(mut mr) = self.manual_refresh else {
            return false;
        };
        if mr.section != self.section {
            self.manual_refresh = None;
            return true;
        }
        let now = self.clock;
        if mr.real && mr.network_done_at.is_none() {
            let timed_out = now - mr.started_at >= MANUAL_REFRESH_MAX_SECS;
            if !self.section_network_busy(mr.section) || timed_out {
                mr.network_done_at = Some(now);
                let measured = (now.max(mr.min_until) - mr.started_at)
                    .clamp(MANUAL_REFRESH_CLAMP_MIN, MANUAL_REFRESH_CLAMP_MAX);
                self.manual_refresh_last_duration = measured;
                self.manual_refresh_last_real.insert(mr.section, now);
            }
        }
        let done = mr.network_done_at.is_some() && now >= mr.min_until;
        if done {
            self.manual_refresh = None;
            true
        } else {
            self.manual_refresh = Some(mr);
            false
        }
    }

    /// Drop abandoned subpages before pruning queued art. A late direct lookup
    /// must not open a details page on a subsequent visit to the Store.
    pub fn leave(&mut self) {
        self.browsing = false;
        self.manual_refresh = None;
        self.detail = None;
        self.comments = None;
        self.comments_seq = self.comments_seq.wrapping_add(1);
        self.search = None;
        self.resolving = None;
        self.want_shown();
    }

    /// True if completed artwork replies or queued artwork downloads need pumping.
    pub fn has_art_poll_work(&self) -> bool {
        self.art_ready.load(Ordering::Acquire) > 0
            || (!self.art_queue.is_empty() && self.art_running < ART_AT_ONCE)
            || (!self.video_queue.is_empty() && self.video_in_flight.is_empty())
    }

    /// True if non-artwork Store worker messages, manual refresh, or job-status polls are due.
    pub fn has_state_poll_work(&self) -> bool {
        self.work_ready.load(Ordering::Acquire) > 0
            || self.manual_refresh.is_some()
            || self.jobs.has_pending_reply()
            || self.next_job_poll.is_some_and(|at| Instant::now() >= at)
    }

    /// True if `poll()` has queued worker messages, unpumped artwork requests, or a due job-status poll.
    pub fn has_poll_work(&self) -> bool {
        self.has_art_poll_work() || self.has_state_poll_work()
    }

    /// Drains completed artwork downloads on the dedicated art channel and pumps the next
    /// queued requests without touching Store lists, jobs, or focus state.
    pub fn poll_art(&mut self) -> bool {
        let mut changed = false;
        while let Ok((url, result)) = self.art_rx.try_recv() {
            self.art_ready.fetch_sub(1, Ordering::AcqRel);
            changed = true;
            self.apply_art_done(url, result);
        }
        self.pump_art();
        self.pump_videos();
        changed
    }

    fn apply_art_done(&mut self, url: String, result: Result<PathBuf, Error>) {
        self.art_running = self.art_running.saturating_sub(1);
        let prior = self.art_requests.remove(&url);
        // A completed URL must not occupy a pending slot as well. Otherwise
        // pump_art can bypass the failure backoff or download a cache hit again.
        if prior.as_ref().is_some_and(|request| request.queued) {
            self.art_queue.retain(|queued| queued != &url);
        }
        match result {
            Ok(path) => {
                self.disk_cache.insert(path.clone());
                self.art.insert(url, Art::Ready(path));
            }
            Err(_) => {
                let (priority, order, failures) = prior.map_or((4, self.next_art_order, 1), |request| {
                    (request.priority, request.order, request.failures.saturating_add(1))
                });
                let delay = (ART_RETRY_DELAY * f64::from(1u32 << (failures - 1).min(5)))
                    .min(ART_RETRY_MAX_DELAY);
                self.art_requests.insert(
                    url.clone(),
                    ArtRequest {
                        priority,
                        order,
                        queued: false,
                        in_flight: false,
                        retry_after: Some(self.clock + delay),
                        failures,
                    },
                );
                self.art.insert(url.clone(), Art::Failed);
                // A failed Featured cover unlocks its fallback icon without re-queuing the failed URL.
                if self.browsing && !self.external_art {
                    self.want_featured_fallback_icons(&url);
                }
            }
        }
    }

    #[cfg(test)]
    pub fn poll(&mut self) -> (Vec<Note>, bool) {
        let (notes, changes) = self.poll_with_search_changes(&DenseListSearchState::default(), Language::En);
        (notes, changes.any)
    }

    /// Apply completed requests. Only actual page appends need to rebuild the displayed row order.
    pub fn poll_with_search_changes(&mut self, search: &DenseListSearchState, lang: Language) -> (Vec<Note>, PollChanges) {
        let mut notes = Vec::new();
        let mut changes = PollChanges::default();
        if self.poll_art() {
            changes.any = true;
        }
        while let Ok(done) = self.work.try_recv() {
            self.work_ready.fetch_sub(1, Ordering::AcqRel);
            if let Done::Art(url, result) = done {
                changes.any = true;
                self.apply_art_done(url, result);
                continue;
            }
            changes.any = true;
            changes.state = true;
            match done {
                Done::Preloaded {
                    featured,
                    cache,
                    video_cache,
                    browse_featured,
                    hero_items,
                    platform_counts,
                    runtimes_stable,
                    runtimes_dev,
                } => {
                    self.preload_pending = false;
                    self.disk_cache.extend(cache);
                    self.video_disk_cache.extend(video_cache);
                    if let Some(saved) = featured {
                        if self.saved_featured.is_none() {
                            self.saved_featured = Some(saved.clone());
                        }
                        if self.browsing
                            && self.rows.is_empty()
                            && !matches!(self.home, Load::Ready(_))
                        {
                            self.home = Load::Ready(saved);
                            self.saved = true;
                            self.rebuild();
                        }
                    }
                    if let Some(mut page) = browse_featured {
                        let key = BrowseKey {
                            section: StoreSection::Featured,
                            platform: None,
                            kind: StoreKind::All,
                            tags_mask: 0,
                        };
                        Self::filter_gizlets(key, &mut page);
                        if !self.browse_cache.get(&key).is_some_and(|e| matches!(e.state, Load::Ready(_))) {
                            self.browse_cache.insert(
                                key,
                                BrowseEntry {
                                    state: Load::Ready(page.gizlets),
                                    next_cursors: page.next_cursors,
                                    loading_more: false,
                                    drain_pages: 0,
                                    fetched_at: f64::NEG_INFINITY,
                                    more_retry_after: f64::NEG_INFINITY,
                                },
                            );
                            self.rebuild_featured_shelf();
                            if self.browsing && !self.external_art && self.active_browse_key() == Some(key) {
                                self.clamp_browse_sel();
                                self.want_shown();
                            }
                        }
                    }
                    if let Some(items) = hero_items {
                        if self.hero_ranked.is_empty() && self.hero_asked == f64::NEG_INFINITY {
                            self.set_hero_items(items);
                        }
                    }
                    if let Some(counts) = platform_counts {
                        if self.platform_counts.is_empty() {
                            self.platform_counts = counts;
                        }
                    }
                    for (channel, saved) in [(Channel::Stable, runtimes_stable), (Channel::Dev, runtimes_dev)] {
                        if let Some(list) = saved {
                            self.runtime_catalog_saved.entry(channel).or_insert_with(|| list.clone());
                            if channel == self.runtime_catalog_channel && !matches!(self.runtime_catalog, Load::Ready(_)) {
                                self.runtime_catalog = Load::Ready(list);
                            }
                        }
                    }
                }
                Done::Origins(origins) => {
                    self.origins = origins;
                    changes.roms_affected = true;
                }
                Done::Home(Ok(featured)) => {
                    self.home_pending = false;
                    self.saved_featured = Some(featured.clone());
                    self.home = Load::Ready(featured);
                    self.saved = false;
                    self.rebuild();
                    self.ensure_active_catalog(false);
                }
                Done::Home(Err(error)) => {
                    self.home_pending = false;
                    // The saved lists stay; without them, the page says why.
                    if !matches!(self.home, Load::Ready(_)) {
                        self.home = Load::Failed(error);
                    }
                }
                Done::Catalog { seq, .. } if seq != self.catalog_seq => {}
                Done::BrowseCached { seq, .. } if seq != self.catalog_seq => {}
                Done::BrowseCached { key, mut page, .. } => {
                    Self::filter_gizlets(key, &mut page);
                    if !self.browse_cache.get(&key).is_some_and(|e| matches!(e.state, Load::Ready(_))) {
                        self.browse_cache.insert(
                            key,
                            BrowseEntry {
                                state: Load::Ready(page.gizlets),
                                next_cursors: page.next_cursors,
                                loading_more: false,
                                drain_pages: 0,
                                fetched_at: f64::NEG_INFINITY,
                                more_retry_after: f64::NEG_INFINITY,
                            },
                        );
                        self.browse_rev = self.browse_rev.wrapping_add(1);
                        if key.section == StoreSection::Featured {
                            self.rebuild_featured_shelf();
                        }
                        if self.browsing && !self.external_art && self.active_browse_key() == Some(key) {
                            self.clamp_browse_sel();
                            self.want_shown();
                        }
                    }
                }
                Done::HomeScreen { seq, .. } if seq != self.catalog_seq => {}
                Done::HomeScreen { key, mut home, .. } => {
                    Self::filter_gizlets(key, &mut home.featured);
                    self.browse_in_flight.remove(&key);
                    self.platform_counts_pending = false;
                    self.platform_counts_asked = self.clock;
                    self.hero_pending = false;
                    self.hero_asked = self.clock;
                    // Keep appended pages and focus only if the visible snapshot, not
                    // just the copy on disk, matches the response validator.
                    if home.etag.is_some() && self.home_etag == home.etag {
                        if let Some(entry) = self.browse_cache.get_mut(&key).filter(|e| matches!(e.state, Load::Ready(_))) {
                            entry.fetched_at = self.clock;
                            continue;
                        }
                    }
                    self.home_etag = home.etag;
                    self.platform_counts = home.counts;
                    self.browse_cache.insert(key, BrowseEntry {
                        state: Load::Ready(home.featured.gizlets),
                        next_cursors: home.featured.next_cursors,
                        loading_more: false,
                        drain_pages: 0,
                        fetched_at: self.clock,
                        more_retry_after: f64::NEG_INFINITY,
                    });
                    self.browse_rev = self.browse_rev.wrapping_add(1);
                    self.set_hero_items(home.hero.gizlets);
                }
                Done::Browse { seq, .. } if seq != self.catalog_seq => {}
                Done::Browse { key, append, mut result, .. } => {
                    if let Ok(page) = &mut result { Self::filter_gizlets(key, page); }
                    self.browse_in_flight.remove(&key);
                    let active = self.active_browse_key() == Some(key);
                    if append && matches!(&result, Err(Error::Api { code, .. }) if code == "stale_cursor") {
                        if let Some(entry) = self.browse_cache.get_mut(&key) {
                            entry.loading_more = false;
                            entry.next_cursors.clear();
                            entry.fetched_at = f64::NEG_INFINITY;
                        }
                        if active { self.ensure_browse(true); }
                        continue;
                    }
                    if append {
                        // Store All indexes the displayed list, which can have a pinned direct
                        // lookup, a search ranking or an A–Z order unrelated to catalog order.
                        let displayed = key.section.is_list()
                            && (search.store_az_sort || !search.store_query.trim().is_empty());
                        let focused_repo = if !active || !result.as_ref().is_ok_and(|page| !page.gizlets.is_empty()) {
                            None
                        } else if displayed {
                            let rows = search.store_rows(self.browse_items(), lang);
                            match rows.get(self.store_sel.min(rows.len().saturating_sub(1))) {
                                Some(StoreListRow::Item { summary, .. }) => Some(summary.repo.clone()),
                                Some(StoreListRow::Direct(_)) | None => None,
                            }
                        } else {
                            self.browse_focused_summary().map(|s| s.repo.clone())
                        };
                        if let Some(entry) = self.browse_cache.get_mut(&key) {
                            entry.loading_more = false;
                            match result {
                                Ok(page) => {
                                    let prev_cursors = std::mem::replace(&mut entry.next_cursors, page.next_cursors);
                                    let mut added_any = false;
                                    if let Load::Ready(items) = &mut entry.state {
                                        let mut seen: HashSet<String> =
                                            items.iter().map(|g| g.repo.to_ascii_lowercase()).collect();
                                        for g in page.gizlets {
                                            if !g.is_runtime() && seen.insert(g.repo.to_ascii_lowercase()) {
                                                items.push(g);
                                                added_any = true;
                                            }
                                        }
                                        if added_any && prev_cursors.len() > 1 {
                                            store::sort_by_catalog_sort(items, Self::query_for(key).sort);
                                        }
                                    }
                                    let has_more_cursors = entry
                                        .next_cursors
                                        .iter()
                                        .any(|c| c.as_deref().is_some_and(|s| !s.is_empty()));
                                    let cursors_advanced = has_more_cursors && entry.next_cursors != prev_cursors;
                                    if !added_any && !cursors_advanced {
                                        entry.next_cursors.clear();
                                    }
                                    self.browse_rev = self.browse_rev.wrapping_add(1);
                                    if key.section == StoreSection::Featured {
                                        self.rebuild_featured_shelf();
                                    }
                                    if active {
                                        if displayed {
                                            if added_any {
                                                self.store_sel = focused_repo.as_deref().and_then(|repo| {
                                                    search.store_rows(self.browse_items(), lang).iter().position(|row| {
                                                        matches!(row, StoreListRow::Item { summary, .. } if summary.repo == repo)
                                                    })
                                                }).unwrap_or(0);
                                            }
                                        } else if let Some(repo) = focused_repo {
                                            let items = self.browse_items();
                                            let has_hero = self.browse_shows_hero(items.len());
                                            if !(has_hero && self.store_sel == 0) {
                                                if let Some(pos) = items.iter().position(|g| g.repo == repo) {
                                                    self.store_sel = pos + usize::from(has_hero);
                                                }
                                            }
                                        }
                                        if self.browsing && !self.external_art {
                                            self.want_shown();
                                        }
                                    }
                                    if cursors_advanced {
                                        self.prefetch_browse_pages(key);
                                    }
                                }
                                Err(_) => entry.more_retry_after = self.clock + 5.0,
                            }
                        }
                    } else {
                        match result {
                            Ok(page) => {
                                if key.section == StoreSection::Games && key.kind == StoreKind::All && key.tags_mask == 0 {
                                    self.home_etag = None;
                                }
                                self.browse_cache.insert(
                                    key,
                                    BrowseEntry {
                                        state: Load::Ready(page.gizlets),
                                        next_cursors: page.next_cursors,
                                        loading_more: false,
                                        drain_pages: 0,
                                        fetched_at: self.clock,
                                        more_retry_after: f64::NEG_INFINITY,
                                    },
                                );
                                self.browse_rev = self.browse_rev.wrapping_add(1);
                                if key.section == StoreSection::Featured {
                                    self.rebuild_featured_shelf();
                                }
                                self.prefetch_browse_pages(key);
                            }
                            Err(err) => {
                                if let Some(entry) =
                                    self.browse_cache.get_mut(&key).filter(|e| matches!(e.state, Load::Ready(_)))
                                {
                                    entry.fetched_at = self.clock - HOME_FRESH + 30.0;
                                } else {
                                    self.browse_cache.insert(
                                        key,
                                        BrowseEntry {
                                            state: Load::Failed(err),
                                            next_cursors: Vec::new(),
                                            loading_more: false,
                                            drain_pages: 0,
                                            fetched_at: f64::NEG_INFINITY,
                                            more_retry_after: f64::NEG_INFINITY,
                                        },
                                    );
                                }
                            }
                        }
                        if active && self.browsing && !self.external_art {
                            self.clamp_browse_sel();
                            self.want_shown();
                        } else if active {
                            self.clamp_browse_sel();
                        }
                    }
                }
                Done::HeroCached { seq, .. } if seq != self.catalog_seq => {}
                Done::HeroCached { items, .. } => {
                    if self.hero_ranked.is_empty() && self.hero_asked == f64::NEG_INFINITY {
                        self.set_hero_items(items);
                    }
                }
                Done::Hero { seq, .. } if seq != self.catalog_seq => {}
                Done::Hero { result, .. } => {
                    self.hero_pending = false;
                    match result {
                        Ok(items) => {
                            self.hero_asked = self.clock;
                            self.set_hero_items(items);
                        }
                        Err(_) => {
                            self.hero_asked = self.clock - HOME_FRESH + 30.0;
                        }
                    }
                }
                Done::PlatformCounts { seq, .. } if seq != self.catalog_seq => {}
                Done::PlatformCounts { result, .. } => {
                    self.platform_counts_pending = false;
                    if let Ok(counts) = result {
                        self.platform_counts_asked = self.clock;
                        self.platform_counts = counts;
                    }
                }
                Done::RuntimeCatalog { seq, .. } if seq != self.catalog_seq => {}
                Done::RuntimeCatalog { channel, result, .. } => {
                    if let Ok(list) = &result {
                        self.runtime_catalog_saved.insert(channel, list.clone());
                    }
                    if channel != self.runtime_catalog_channel {
                        continue;
                    }
                    self.runtime_catalog_pending = false;
                    match result {
                        Ok(list) => self.runtime_catalog = Load::Ready(list),
                        Err(_) if matches!(self.runtime_catalog, Load::Ready(_)) => {}
                        Err(err) => self.runtime_catalog = Load::Failed(err),
                    }
                }
                Done::Catalog { key, append, result, .. } => {
                    self.in_flight_catalog.remove(&key);
                    let shown_for_kind = self.platform_for(key.kind) == key.platform;
                    let active = self.shown().is_some_and(|row| row.kind == key.kind) && shown_for_kind;
                    if append {
                        if let Some(entry) = self.catalog.get_mut(&key) {
                            entry.loading_more = false;
                            match result {
                                Ok(page) => {
                                    entry.next_cursors = page.next_cursors;
                                    if let Load::Ready(items) = &mut entry.state {
                                        let mut seen: HashSet<String> =
                                            items.iter().map(|g| g.repo.to_ascii_lowercase()).collect();
                                        for g in page.gizlets {
                                            if seen.insert(g.repo.to_ascii_lowercase()) {
                                                items.push(g);
                                            }
                                        }
                                        if entry.next_cursors.len() > 1 {
                                            // Only a legacy server returns independent per-target pages.
                                            store::sort_by_default(items);
                                        }
                                    }
                                    if active {
                                        self.rebuild();
                                    } else if shown_for_kind {
                                        self.rebuild_platform_row(key.kind, true);
                                    }
                                }
                                Err(_) => {
                                    entry.more_retry_after = self.clock + 5.0;
                                }
                            }
                        }
                    } else {
                        match result {
                            Ok(page) => {
                                self.catalog.insert(
                                    key,
                                    CatalogEntry {
                                        state: Load::Ready(page.gizlets),
                                        next_cursors: page.next_cursors,
                                        loading_more: false,
                                        fetched_at: self.clock,
                                        more_retry_after: f64::NEG_INFINITY,
                                    },
                                );
                            }
                            Err(error) => {
                                if let Some(entry) = self.catalog.get_mut(&key).filter(|e| matches!(e.state, Load::Ready(_))) {
                                    // Keep the already-loaded catalog on transient refresh errors; retry in 30 s.
                                    entry.fetched_at = self.clock - HOME_FRESH + 30.0;
                                } else {
                                    self.catalog.insert(
                                        key,
                                        CatalogEntry {
                                            state: Load::Failed(error),
                                            next_cursors: Vec::new(),
                                            loading_more: false,
                                            fetched_at: f64::NEG_INFINITY,
                                            more_retry_after: f64::NEG_INFINITY,
                                        },
                                    );
                                }
                            }
                        }
                        if active {
                            self.rebuild();
                        } else if shown_for_kind {
                            self.rebuild_platform_row(key.kind, true);
                        }
                    }
                }
                // A check asked before a channel switch answers for the channel followed then.
                Done::Updates(seq, ..) if seq != self.updates_asked => {}
                Done::Updates(_, Ok(updates), origins) => {
                    self.checking = false;
                    self.checked = true;
                    self.updates_checked_at = self.clock;
                    if let Some(origins) = origins {
                        self.origins = origins;
                    }
                    self.minimums = store::minimums_of(&updates);
                    self.updates = updates;
                    self.rebuild();
                }
                Done::Updates(_, Err(error), _) => {
                    self.checking = false;
                    self.update_error = Some(error);
                    self.updates_checked_at = f64::NEG_INFINITY;
                }
                Done::Channels(repo, result) => match result {
                    Ok(channels) => {
                        self.channels.insert(repo, Load::Ready(channels));
                    }
                    Err(_) if matches!(self.channels.get(&repo), Some(Load::Ready(_))) => {}
                    Err(error) => {
                        self.channels.insert(repo, Load::Failed(error));
                    }
                },
                Done::Detail { seq, .. } if seq != self.detail_seq => {}
                Done::Detail { repo, community_rev, mut result, .. } => {
                    let key = repo.to_ascii_lowercase();
                    self.detail_in_flight.remove(&key);
                    if let Ok(data) = &mut result {
                        self.reconcile_detail_community_summary(&key, community_rev, &mut data.summary);
                        if self.detail_cache.len() >= DETAIL_CACHE_MAX && !self.detail_cache.contains_key(&key) {
                            if let Some(oldest) = self
                                .detail_cache
                                .iter()
                                .min_by(|a, b| a.1 .1.total_cmp(&b.1 .1))
                                .map(|(k, _)| k.clone())
                            {
                                self.detail_cache.remove(&oldest);
                            }
                        }
                        self.detail_cache.insert(key, ((**data).clone(), self.clock));
                    }
                    if let Some(detail) = self.detail.as_mut().filter(|d| d.repo.eq_ignore_ascii_case(&repo)) {
                        let mut need_likes = false;
                        let mut need_preview = false;
                        let mut need_rating = false;
                        match result {
                            Ok(data) => {
                                self.detail_revision = self.detail_revision.wrapping_add(1);
                                let shots = data.media_count();
                                let links = data.follow_links().len();
                                let web_hidden = data.summary.is_web_hidden();
                                detail.viewer = detail.viewer.filter(|&i| i < shots);
                                detail.qr = detail.qr.filter(|&i| i < links);
                                match detail.focus {
                                    DetailFocus::Shots(i) if i >= shots => detail.focus = DetailFocus::About,
                                    DetailFocus::Links(i) if i >= links => detail.focus = DetailFocus::About,
                                    DetailFocus::Community(_) | DetailFocus::CommentsTeaser if web_hidden => {
                                        detail.focus = DetailFocus::Actions(0);
                                    }
                                    _ => {}
                                }
                                need_likes = !web_hidden;
                                need_preview = !web_hidden
                                    && !detail.comments_preview_fetched
                                    && !matches!(detail.comments_preview, Load::Ready(_));
                                need_rating = !web_hidden && self.account.is_some() && !detail.my_rating_fetched;
                                detail.data = Load::Ready(*data);
                            }
                            Err(_) if matches!(detail.data, Load::Ready(_)) => {}
                            Err(error) => detail.data = Load::Failed(error),
                        }
                        self.want_shown();
                        if need_likes {
                            self.ensure_likes_loaded();
                        }
                        if need_preview {
                            self.fetch_comments_preview(&repo);
                        }
                        if need_rating {
                            self.fetch_my_rating(&repo);
                        }
                    }
                }
                Done::LikesList { seq, like_seq, result } if seq == self.community_seq => {
                    self.likes_loading = false;
                    match result {
                        Ok(repos) if like_seq == self.like_seq => {
                            self.liked_repos = Some(repos.into_iter().map(|r| r.to_ascii_lowercase()).collect());
                        }
                        Ok(_) => {
                            // A like toggle happened while this list was in flight; re-fetch so we never clobber it.
                            self.likes_loading = true;
                            let next_like_seq = self.like_seq;
                            self.spawn(move |store| Done::LikesList {
                                seq,
                                like_seq: next_like_seq,
                                result: store.liked_repos(),
                            });
                        }
                        Err(Error::Api { status: 401, .. }) => {
                            self.forget_account();
                            notes.push(Note::SessionExpired);
                        }
                        Err(_) => {}
                    }
                }
                Done::LikesList { .. } => {}
                Done::Liked { community_seq, seq, repo, prev_liked, prev_likes, result }
                    if community_seq == self.community_seq
                        && self.like_seqs.get(&repo.to_ascii_lowercase()) == Some(&seq) =>
                {
                    self.like_seqs.remove(&repo.to_ascii_lowercase());
                    if let Some(detail) = self.detail.as_mut().filter(|d| d.repo.eq_ignore_ascii_case(&repo)) {
                        detail.like_pending = false;
                    }
                    match result {
                        Ok(state) => {
                            self.apply_like_state(&repo, state.liked, state.likes, true);
                        }
                        Err(error) => {
                            self.apply_like_state(&repo, prev_liked, prev_likes, false);
                            if matches!(error, Error::Api { status: 401, .. }) {
                                self.forget_account();
                                notes.push(Note::SessionExpired);
                            } else {
                                notes.push(Note::CommunityFailed(error));
                            }
                        }
                    }
                }
                Done::Liked { .. } => {}
                Done::MyRating { seq, rating_seq, repo, result }
                    if seq == self.community_seq && rating_seq == self.rating_seq =>
                {
                    match result {
                        Ok(my) => {
                            if let Some(detail) = self.detail.as_mut().filter(|d| d.repo.eq_ignore_ascii_case(&repo)) {
                                detail.my_rating = my.stars;
                                detail.my_rating_fetched = true;
                            }
                            if let Some(rating) = my.rating {
                                self.sync_rating_summary(&repo, rating);
                            }
                        }
                        Err(Error::Api { status: 401, .. }) => {
                            self.forget_account();
                            notes.push(Note::SessionExpired);
                        }
                        Err(_) => {}
                    }
                }
                Done::MyRating { .. } => {}
                Done::RatingSaved { seq, repo, stars, result } if seq == self.rating_seq => {
                    if let Some(detail) = self.detail.as_mut().filter(|d| d.repo.eq_ignore_ascii_case(&repo)) {
                        detail.rating_pending = false;
                    }
                    match result {
                        Ok(my) => {
                            if let Some(detail) = self.detail.as_mut().filter(|d| d.repo.eq_ignore_ascii_case(&repo)) {
                                detail.my_rating = my.stars;
                                detail.my_rating_fetched = true;
                            }
                            if let Some(rating) = my.rating {
                                self.sync_rating_summary(&repo, rating);
                            }
                            notes.push(Note::RatingUpdated(stars));
                        }
                        Err(Error::Api { status: 401, .. }) => {
                            self.forget_account();
                            notes.push(Note::SessionExpired);
                        }
                        Err(error) => notes.push(Note::CommunityFailed(error)),
                    }
                }
                Done::RatingSaved { .. } => {}
                Done::CommentsPage { seq, repo, append, result } if seq == self.comments_seq => {
                    match result {
                        Ok(page) => {
                            if !append {
                                self.sync_comment_count(&repo, page.count);
                                if let Some(detail) = self.detail.as_mut().filter(|d| d.repo.eq_ignore_ascii_case(&repo)) {
                                    detail.comments_preview = Load::Ready(page.clone());
                                }
                            }
                            if let Some(view) = self.comments.as_mut().filter(|c| c.repo.eq_ignore_ascii_case(&repo)) {
                                view.loading_more = false;
                                view.total_count = page.count;
                                view.next_cursor = page.next_cursor;
                                if append {
                                    if let Load::Ready(existing) = &mut view.comments {
                                        for c in page.comments {
                                            if !existing.iter().any(|e| e.id == c.id) {
                                                existing.push(c);
                                            }
                                        }
                                    } else {
                                        view.comments = Load::Ready(page.comments);
                                    }
                                } else {
                                    view.comments = Load::Ready(page.comments);
                                    let rows_len = view.rows(self.account.is_some()).len();
                                    if view.focus == 0 && rows_len > 1 {
                                        view.focus = 1;
                                    } else {
                                        view.focus = view.focus.min(rows_len.saturating_sub(1));
                                    }
                                }
                            }
                        }
                        Err(error) => {
                            if !append {
                                if let Some(detail) = self.detail.as_mut().filter(|d| d.repo.eq_ignore_ascii_case(&repo)) {
                                    if !matches!(detail.comments_preview, Load::Ready(_)) {
                                        detail.comments_preview = Load::Failed(error.clone());
                                    }
                                }
                            }
                            if let Some(view) = self.comments.as_mut().filter(|c| c.repo.eq_ignore_ascii_case(&repo)) {
                                view.loading_more = false;
                                if !append && !matches!(view.comments, Load::Ready(_)) {
                                    view.comments = Load::Failed(error);
                                }
                            }
                        }
                    }
                }
                Done::CommentsPage { .. } => {}
                Done::MyComments { seq, repo, result } if seq == self.community_seq => match result {
                    Ok(ids) => {
                        if let Some(view) = self.comments.as_mut().filter(|c| c.repo.eq_ignore_ascii_case(&repo)) {
                            view.my_ids.extend(ids);
                        }
                    }
                    Err(Error::Api { status: 401, .. }) => {
                        self.forget_account();
                        notes.push(Note::SessionExpired);
                    }
                    Err(_) => {}
                },
                Done::MyComments { .. } => {}
                Done::CommentPosted { seq, repo, parent_id, result } if seq == self.community_seq => {
                    if let Some(view) = self.comments.as_mut().filter(|c| c.repo.eq_ignore_ascii_case(&repo)) {
                        view.posting = false;
                    }
                    match result {
                        Ok(comment) => {
                            self.insert_posted_comment(&repo, parent_id, comment);
                            notes.push(Note::CommentPosted { is_reply: parent_id.is_some() });
                        }
                        Err(Error::Api { status: 401, .. }) => {
                            self.forget_account();
                            notes.push(Note::SessionExpired);
                        }
                        Err(error) => notes.push(Note::CommentPostFailed(error)),
                    }
                }
                Done::CommentPosted { .. } => {}
                Done::CommentDeleted { seq, repo, id, result } if seq == self.community_seq => match result {
                    Ok(()) => {
                        self.remove_deleted_comment(&repo, id);
                        notes.push(Note::CommentDeleted);
                    }
                    Err(Error::Api { status: 401, .. }) => {
                        self.forget_account();
                        notes.push(Note::SessionExpired);
                    }
                    Err(error) => notes.push(Note::CommunityFailed(error)),
                },
                Done::CommentDeleted { .. } => {}
                Done::Search(query, result) => {
                    if let Some(search) = self.search.as_mut().filter(|s| s.query == query) {
                        search.focus = 0;
                        search.results = Some(match result {
                            Ok(mut found) => {
                                found.retain(|g| !g.is_runtime() && !Self::is_store_hidden_summary(g));
                                Load::Ready(found)
                            }
                            Err(error) => Load::Failed(error),
                        });
                        self.want_shown();
                    }
                }
                // Only the link still waited for: opening another page meanwhile drops it.
                Done::Resolved(seq, result) if self.resolving == Some(seq) => {
                    self.resolving = None;
                    notes.push(match result {
                        Ok(repo) => Note::Open(repo),
                        Err(error) => Note::Failed(error),
                    });
                }
                Done::Resolved(..) => {}
                Done::Art(..) => unreachable!("handled above"),
                Done::Video(url, result) => {
                    self.video_in_flight.remove(&url);
                    match result {
                        Ok(path) => {
                            self.video_disk_cache.insert(path.clone());
                            self.video_retry.remove(&url);
                            self.videos.insert(url, Art::Ready(path));
                        }
                        Err(_) => {
                            let failures = self
                                .video_retry
                                .get(&url)
                                .map_or(1, |&(_, f)| f.saturating_add(1));
                            let delay = (ART_RETRY_DELAY * f64::from(1u32 << (failures - 1).min(5)))
                                .min(ART_RETRY_MAX_DELAY);
                            self.video_retry.insert(url.clone(), (self.clock + delay, failures));
                            self.videos.insert(url, Art::Failed);
                        }
                    }
                    self.pump_videos();
                }
                Done::SignInCode(seq, code) => {
                    if let Some(signing_in) = self.signing_in.as_mut().filter(|s| s.seq == seq) {
                        signing_in.code = Some(code);
                        signing_in.qr = true;
                    }
                }
                Done::SignedIn(seq, result, disk_account) => {
                    let waited = self.signing_in.as_ref().is_some_and(|s| s.seq == seq);
                    if waited {
                        self.signing_in = None;
                    }
                    match result {
                        Ok(account) if waited => {
                            notes.push(Note::SignedIn(account.label().into()));
                            self.set_account(Some(account));
                        }
                        // Approved as it was cancelled: the device is signed in as the newest sign-in left it.
                        Ok(_) => self.set_account(disk_account),
                        Err(Error::Cancelled) => {}
                        Err(error) if waited => notes.push(Note::SignInFailed(error)),
                        Err(_) => {}
                    }
                }
                Done::SignedOut => notes.push(Note::SignedOut),
                Done::AccountChecked(seq, account) => {
                    if seq == self.account_seq && self.signing_in.is_none() {
                        self.set_account(account);
                    }
                }
                Done::DeviceReported => {}
                Done::Requested { file, name, result } => notes.push(match result {
                    Ok((offer, _)) if offer.kind != "app" => Note::RequestRefused { file, name },
                    Ok((offer, channel)) => match self.install(&offer.repo, &offer.id, &name, Kind::App, channel) {
                        Ok(_) => {
                            changes.roms_affected = true;
                            Note::RequestQueued { file, name }
                        }
                        Err(error) => Note::RequestFailed { file, error },
                    },
                    Err(error) => Note::RequestFailed { file, error },
                }),
            }
        }
        let job_changes = self.poll_jobs(&mut notes);
        changes.any |= job_changes.any;
        changes.state |= job_changes.state;
        changes.roms_affected |= job_changes.roms_affected;
        if self.tick_manual_refresh() {
            changes.any = true;
            changes.state = true;
        }
        self.pump_art();
        (notes, changes)
    }

    fn apply_snapshot(
        &mut self,
        snapshot: Snapshot,
        origins: Option<BTreeMap<String, Origin>>,
        now: Instant,
        notes: &mut Vec<Note>,
    ) -> PollChanges {
        let Snapshot { active, mut waiting, finished } = snapshot;
        let had_error = self.jobs_error.take().is_some();
        // Preserve locally queued jobs until their submissions are acknowledged.
        // Otherwise an old empty snapshot also turns off polling for the reply.
        for job in self.pending_submissions.iter().flatten() {
            if !active.as_ref().is_some_and(|a| a.id == job.id) && !waiting.iter().any(|j| j.id == job.id) {
                waiting.push(job.clone());
            }
        }
        let job_ids_changed = self.job.as_ref().map(|j| j.id.as_str()) != active.as_ref().map(|j| j.id.as_str())
            || self.queue.len() != waiting.len()
            || self.queue.iter().zip(&waiting).any(|(a, b)| a.id != b.id)
            || !finished.is_empty();
        let progress_changed = self.job != active || self.queue != waiting;
        let state_changed = job_ids_changed || origins.is_some() || had_error;
        let changes = PollChanges {
            any: state_changed || progress_changed,
            state: state_changed,
            roms_affected: job_ids_changed || origins.is_some(),
        };
        self.job = active;
        self.queue = waiting;
        self.job_summaries.retain(|id, _| {
            self.job.as_ref().is_some_and(|j| j.id == *id) || self.queue.iter().any(|j| j.id == *id)
        });
        self.next_job_poll = self.busy().then(|| now + Duration::from_millis(350));
        if !finished.is_empty() {
            for done in finished {
                if done.result.is_ok() {
                    self.updates.retain(|update| update.id != done.job.id);
                }
                notes.push(match done.result {
                    Ok(_) if done.job.removing => Note::Removed(done.job.name),
                    Ok(_) if done.job.unpacking => Note::Unpacked { id: done.job.id, name: done.job.name },
                    Ok(_) if done.job.switching.is_some() => {
                        Note::ChannelSet { name: done.job.name, channel: done.job.switching.unwrap_or_default() }
                    }
                    Ok(kind) => Note::Installed { id: done.job.id, name: done.job.name, kind, updated: done.updated },
                    Err(Error::Cancelled) => Note::Cancelled { id: done.job.id, name: done.job.name },
                    Err(Error::MissingRuntimeOffline { runtimes, .. }) if done.job.unpacking => {
                        Note::UnpackMissingRuntime { id: done.job.id, name: done.job.name, runtimes }
                    }
                    Err(error) if done.job.unpacking => {
                        Note::UnpackFailed { name: done.job.name, message: error.to_string() }
                    }
                    Err(error) => Note::JobFailed { id: done.job.id, error },
                });
            }
            if let Some(origins) = origins {
                self.origins = origins;
            } else {
                self.refresh_origins_async();
            }
            self.rebuild();
            if !self.busy() {
                self.check_updates();
            }
        }
        changes
    }

    fn poll_jobs(&mut self, notes: &mut Vec<Note>) -> PollChanges {
        let now = Instant::now();
        match &mut self.jobs {
            #[cfg(any(test, not(all(feature = "gizlet-os", target_os = "linux"))))]
            Jobs::Local(queue) => {
                if self.next_job_poll.is_none_or(|next| now < next) {
                    return PollChanges::default();
                }
                let snapshot = queue.snapshot();
                let origins = (!snapshot.finished.is_empty()).then(|| self.store.all_origins(&Library::new(self.prefix.clone())));
                self.apply_snapshot(snapshot, origins, now, notes)
            }
            #[cfg(all(feature = "gizlet-os", target_os = "linux"))]
            Jobs::Remote(_) => self.poll_remote_jobs(now, notes),
        }
    }

    #[cfg(all(feature = "gizlet-os", target_os = "linux"))]
    fn poll_remote_jobs(&mut self, now: Instant, notes: &mut Vec<Note>) -> PollChanges {
        let mut replies = Vec::new();
        match &mut self.jobs {
            Jobs::Remote(worker) => {
                while let Ok(reply) = worker.reply_rx.try_recv() {
                    worker.reply_ready.fetch_sub(1, Ordering::AcqRel);
                    if matches!(reply, RemoteReply::Snapshot(_)) {
                        worker.snapshot_in_flight = false;
                    }
                    replies.push(reply);
                }
            }
            #[cfg(test)]
            Jobs::Local(_) => return PollChanges::default(),
        }
        let mut changes = PollChanges::default();
        let mut schedule_snapshot = false;
        for reply in replies {
            match reply {
                RemoteReply::Snapshot(result) => match result {
                    Ok((snapshot, origins)) => {
                        let c = self.apply_snapshot(snapshot, origins, now, notes);
                        changes.any |= c.any;
                        changes.state |= c.state;
                        changes.roms_affected |= c.roms_affected;
                    }
                    Err(error) => {
                        self.next_job_poll = Some(now + Duration::from_secs(3));
                        if self.jobs_error.as_ref() != Some(&error) {
                            self.jobs_error = Some(error.clone());
                            notes.push(Note::Failed(error));
                            changes.any = true;
                            changes.state = true;
                        }
                    }
                },
                RemoteReply::Submitted(result) => {
                    let submitted = self.pending_submissions.pop_front();
                    let confirm = self.confirm_submissions.pop_front().flatten();
                    match (confirm, result) {
                        (Some((file, name)), Ok(_)) => {
                            notes.push(Note::RequestQueued { file, name });
                            changes.any = true;
                            changes.state = true;
                            changes.roms_affected = true;
                        }
                        (Some((file, _)), Err(error)) => {
                            notes.push(Note::RequestFailed { file, error });
                            changes.any = true;
                            changes.state = true;
                            changes.roms_affected = true;
                        }
                        (None, Ok(_)) => {}
                        (None, Err(error)) => {
                            notes.push(match submitted.and_then(|mut jobs| jobs.pop()) {
                                Some(job) => Note::JobFailed { id: job.id, error },
                                None => Note::Failed(error),
                            });
                            changes.any = true;
                            changes.state = true;
                            changes.roms_affected = true;
                        }
                    }
                    schedule_snapshot = true;
                }
                RemoteReply::Cancelled(Err(error)) => {
                    notes.push(Note::Failed(error));
                    changes.any = true;
                    changes.state = true;
                    schedule_snapshot = true;
                }
                RemoteReply::Cancelled(Ok(())) => {
                    schedule_snapshot = true;
                }
            }
        }
        let snapshot_in_flight = match &self.jobs {
            Jobs::Remote(worker) => worker.snapshot_in_flight,
            #[cfg(test)]
            Jobs::Local(_) => false,
        };
        if schedule_snapshot && !snapshot_in_flight {
            self.next_job_poll = Some(now);
        }
        if self.next_job_poll.is_some_and(|next| now >= next) {
            match &mut self.jobs {
                Jobs::Remote(worker) => {
                    if !worker.snapshot_in_flight {
                        if worker.cmd_tx.send(RemoteCmd::Snapshot).is_ok() {
                            worker.snapshot_in_flight = true;
                            self.next_job_poll = None;
                        } else {
                            self.next_job_poll = Some(now + Duration::from_secs(3));
                        }
                    } else {
                        self.next_job_poll = None;
                    }
                }
                #[cfg(test)]
                Jobs::Local(_) => {}
            }
        }
        changes
    }

    /// Cards currently displayed for a platform-filtered tab (`Games` or `Apps`).
    fn effective_platform_cards(&self, home: &[Summary], kind: RowKind, platform: PlatformFilter) -> Vec<Summary> {
        let key = CatalogKey { kind, platform };
        match self.catalog.get(&key) {
            Some(CatalogEntry { state: Load::Ready(items), .. }) => items.clone(),
            Some(CatalogEntry { state: Load::Loading, .. }) if platform != PlatformFilter::All => Vec::new(),
            Some(CatalogEntry { state: Load::Loading, .. }) => category_cards(home, kind),
            Some(CatalogEntry { state: Load::Failed(_), .. }) | None => {
                category_cards_for_platform(home, kind, platform)
            }
        }
    }

    /// Rebuilds just one platform tab (`Games` or `Apps`) in-place.
    /// When `preserve_repo` is true (refresh/pagination on the same platform),
    /// keeps focus on the same repository if still present; otherwise restores
    /// the platform's remembered slot from `catalog_cols`.
    fn rebuild_platform_row(&mut self, kind: RowKind, preserve_repo: bool) {
        let Some(home) = self.home.ready() else { return };
        let Some(pos) = self.rows.iter().position(|r| r.kind == kind) else { return };
        let platform = self.platform_for(kind);
        let old_repo = preserve_repo
            .then(|| {
                let col = self.cols.get(pos).copied().unwrap_or(0);
                self.rows[pos].card(col).map(|g| g.repo.clone())
            })
            .flatten();
        let cards = self.effective_platform_cards(home, kind, platform);
        self.rows[pos].cards = cards;
        let slots = self.rows[pos].slots();
        let key = CatalogKey { kind, platform };
        let saved_col = self.catalog_cols.get(&key).copied().unwrap_or(0);
        let next_col = old_repo
            .as_ref()
            .and_then(|repo| (0..slots).find(|&c| self.rows[pos].card(c).is_some_and(|g| &g.repo == repo)))
            .unwrap_or_else(|| saved_col.min(slots.saturating_sub(1)));
        if let Some(col) = self.cols.get_mut(pos) {
            *col = next_col;
        }
        if slots > 0 && self.catalog.get(&key).is_some_and(|e| matches!(e.state, Load::Ready(_))) {
            self.catalog_cols.insert(key, next_col);
        }
    }

    /// The tabs of the home page, once the lists are read: Featured, the
    /// categories, then Updates.
    fn rebuild(&mut self) {
        let before: Vec<(RowKind, Option<String>, usize)> =
            self.rows.iter().zip(&self.cols).map(|(row, &col)| (row.kind, row.card(col).map(|g| g.repo.clone()), col)).collect();
        let shown = self.wanted_tab.or_else(|| self.rows.get(self.tab).map(|r| r.kind));
        let updates: Vec<Summary> = self
            .updates
            .iter()
            .filter(|u| u.has_update() && !u.is_runtime() && !self.is_store_hidden_update(u))
            .map(update_card)
            .collect();
        self.app_update_cards = updates.clone();
        self.rows = match self.home.ready() {
            Some(home) => RowKind::ALL.iter().map(|&kind| {
                let cards = match kind {
                    RowKind::Featured => featured_cards(home),
                    RowKind::Updates => updates.clone(),
                    RowKind::Games | RowKind::Apps | RowKind::Services => {
                        self.effective_platform_cards(home, kind, self.platform_for(kind))
                    }
                };
                Row { kind, cards }
            }).collect(),
            None => Vec::new(),
        };
        // Each tab keeps focus on the same gizlet, else on the saved slot for its platform.
        self.cols = self.rows.iter().map(|row| {
            let slots = row.slots();
            let fallback = if row.kind.uses_catalog() {
                let key = CatalogKey { kind: row.kind, platform: self.platform_for(row.kind) };
                self.catalog_cols.get(&key).copied()
            } else {
                None
            };
            let Some((_, repo, col)) = before.iter().find(|(kind, ..)| *kind == row.kind) else {
                return fallback.unwrap_or(0).min(slots.saturating_sub(1));
            };
            let same = repo.as_ref().and_then(|repo| (0..slots).find(|&c| row.card(c).is_some_and(|g| &g.repo == repo)));
            same.unwrap_or_else(|| fallback.unwrap_or(*col).min(slots.saturating_sub(1)))
        }).collect();
        for (row, &col) in self.rows.iter().zip(&self.cols) {
            if row.kind.uses_catalog() && row.slots() > 0 {
                let key = CatalogKey { kind: row.kind, platform: self.platform_for(row.kind) };
                if self.catalog.get(&key).is_some_and(|e| matches!(e.state, Load::Ready(_))) {
                    self.catalog_cols.insert(key, col);
                }
            }
        }
        self.tab = shown.and_then(|kind| self.rows.iter().position(|r| r.kind == kind)).unwrap_or(0);
        // Without lists, the tab waits for them: a reload from another site keeps it.
        self.wanted_tab = if self.rows.is_empty() { shown } else { None };
        if !self.shown().is_some_and(|row| row.kind.has_platforms()) {
            self.bar_focused = false;
        }
        self.clamp_browse_sel();
        if !self.external_art {
            self.want_shown();
        }
    }

    /// Shows `kind`'s tab: now when the lists are read, else as soon as they are, whatever tab the
    /// Store showed before.
    pub fn show_tab(&mut self, kind: RowKind) {
        self.wanted_tab = Some(kind);
        if kind == RowKind::Updates {
            self.section = StoreSection::Updates;
            self.store_platform = None;
            self.store_sel = 0;
        }
        if !self.rows.is_empty() {
            self.rebuild();
        }
        if self.shown().is_some_and(|row| row.kind.uses_catalog()) {
            self.ensure_active_catalog(false);
        }
    }

    fn browse_hides_art(&self) -> bool {
        self.browse_list_mode
    }

    pub fn browse_display_items(&self) -> &[Summary] {
        if self.section == StoreSection::Updates {
            &self.app_update_cards
        } else {
            self.browse_items()
        }
    }

    /// Collects the artwork URLs needed for the currently visible Store view.
    /// The tuple priority keeps the current hero/grid row ahead of adjacent work.
    fn visible_art_requests(&self) -> Vec<(String, u8)> {
        let mut wanted: Vec<(String, u8)> = Vec::new();
        let mut push = |url: Option<&String>, priority: u8| {
            let Some(url) = url else { return };
            if let Some((_, existing)) = wanted.iter_mut().find(|(existing, _)| existing == url) {
                *existing = (*existing).min(priority);
            } else {
                wanted.push((url.clone(), priority));
            }
        };

        // A detail page covers the Store grid. Keep only the icon/cover and the
        // screenshot currently viewed with its two neighbors in the network queue.
        if let Some(detail) = &self.detail {
            if let Some(s) = detail.summary() {
                push(s.device_icon_url.as_ref(), 0);
                push(s.device_cover_url.as_ref(), 0);
            }
            if let Some(d) = detail.data.ready() {
                let video_count = d.mp4_videos().len();
                let current = detail
                    .viewer
                    .or(match detail.focus {
                        DetailFocus::Shots(index) => Some(index),
                        _ => None,
                    })
                    .unwrap_or(0);
                // Always keep screenshot 0 available as a crisp poster fallback for videos.
                if video_count > 0 {
                    push(d.device_screenshots.first(), 1);
                }
                let shot_current = current.saturating_sub(video_count);
                let mut indices = Vec::with_capacity(3);
                if let Some(index) = shot_current.checked_sub(1) {
                    indices.push(index);
                }
                indices.push(shot_current);
                if shot_current + 1 < d.device_screenshots.len() {
                    indices.push(shot_current + 1);
                }
                // The viewed image wins over its neighbors even though the
                // neighbors are inserted first for a stable left-to-right order.
                for index in indices {
                    if let Some(shot) = d.device_screenshots.get(index) {
                        push(Some(shot), if index == shot_current && current >= video_count { 0 } else { 1 });
                    }
                }
                if let Some(dev) = &d.developer {
                    push(dev.avatar_url.as_ref(), 2);
                }
            }
            return wanted;
        }

        if let Some(search) = &self.search {
            if let Some(found) = search.results.as_ref().and_then(Load::ready) {
                let focus = search.focus.min(found.len().saturating_sub(1));
                let focus_row = focus / STORE_COLUMNS;
                let start = focus_row.saturating_sub(1) * STORE_COLUMNS;
                let end = ((focus_row + 2) * STORE_COLUMNS).min(found.len());
                for (offset, g) in found[start..end].iter().enumerate() {
                    push(g.device_icon_url.as_ref(), if offset / STORE_COLUMNS == focus_row.saturating_sub(start / STORE_COLUMNS) { 0 } else { 1 });
                }
            }
        }
        if self.browsing && !self.browse_hides_art() && !self.on_platform_picker() {
            let items = self.browse_display_items();
            let hero = self.hero_items();
            let has_hero = !hero.is_empty();
            if has_hero {
                let n = hero.len();
                let cur = self.carousel.min(n - 1);
                let indices = [
                    Some(cur),
                    (n > 1).then_some((cur + 1) % n),
                    (n > 2).then_some((cur + n - 1) % n),
                ];
                for (distance, idx) in indices.into_iter().flatten().enumerate() {
                    let g = &hero[idx];
                    let priority = if idx == cur { 0 } else { 2 };
                    // Current first is the important part. `distance` is used
                    // only to keep adjacent left/right ties deterministic.
                    let priority = priority + u8::from(distance == 2 && idx != cur);
                    if let Some(cover_url) = g.device_cover_url.as_ref() {
                        push(Some(cover_url), priority);
                        if matches!(self.art.get(cover_url), Some(Art::Failed)) {
                            push(g.device_icon_url.as_ref(), priority);
                        }
                    } else {
                        push(g.device_icon_url.as_ref(), priority);
                    }
                }
            }
            if self.section == StoreSection::Featured && !items.is_empty() {
                let n = items.len();
                let cur = self.store_sel.min(n - 1);
                let mut push_featured = |g: &Summary, priority: u8| {
                    if let Some(cover_url) = g.device_cover_url.as_ref() {
                        push(Some(cover_url), priority);
                        if matches!(self.art.get(cover_url), Some(Art::Failed)) {
                            push(g.device_icon_url.as_ref(), priority);
                        }
                    } else {
                        push(g.device_icon_url.as_ref(), priority);
                    }
                };
                push_featured(&items[cur], 0);
                for delta in [1isize, -1, 2, -2, 3, -3] {
                    let idx = (cur as isize + delta).rem_euclid(n as isize) as usize;
                    let priority = if delta.abs() <= 1 { 0 } else { 1 };
                    push_featured(&items[idx], priority);
                }
                for g in items.iter().take(12) {
                    push_featured(g, 2);
                }
            } else {
                let has_top = has_hero || (self.section == StoreSection::Updates && !items.is_empty());
                let grid_idx = self.store_sel.saturating_sub(usize::from(has_top));
                let cols = self.grid_cols.max(STORE_COLUMNS);
                let focus_row = grid_idx / cols;
                // The viewport shows the focused row and the following rows (up to 3 rows
                // at higher grid densities), with one preceding row retained for the short
                // slide when focus changes.
                let start = (focus_row.saturating_sub(1) * cols).min(items.len());
                let end = ((focus_row + 3) * cols).min(items.len());
                for (offset, g) in items[start..end].iter().enumerate() {
                    let row = offset / cols;
                    let priority = if row == focus_row.saturating_sub(start / cols) { 0 } else { 1 };
                    push(g.device_icon_url.as_ref(), priority);
                }
            }
        }

        // Queued downloads remain available while browsing, but their icons never
        // displace the currently focused Store content.
        for (job, _) in self.jobs() {
            if Self::is_download_job(job) {
                if let Some(s) = self.summary_for_job(job) {
                    push(s.device_icon_url.as_ref(), 4);
                }
            }
        }
        wanted
    }

    /// Kept as a small URL-only helper for callers and focused tests that only
    /// need to inspect the visible set.
    fn visible_art_urls(&self) -> Vec<String> {
        self.visible_art_requests().into_iter().map(|(url, _)| url).collect()
    }

    /// Queues fallback icons for any visible Gizlets hero card whose cover URL
    /// just failed, without re-queuing the failed cover URL itself.
    fn want_featured_fallback_icons(&mut self, failed_cover_url: &str) {
        let requests: Vec<(String, u8)> = self
            .visible_art_requests()
            .into_iter()
            .filter(|(url, _)| {
                self.featured_shelf
                    .iter()
                    .chain(self.hero_items().iter())
                    .any(|card| {
                        card.device_cover_url.as_deref() == Some(failed_cover_url)
                            && card.device_icon_url.as_deref() == Some(url.as_str())
                    })
            })
            .collect();
        for (url, priority) in requests {
            self.want_with_priority(&url, priority);
        }
    }

    /// Asks for the art of the currently visible Store view, dropping stale queued
    /// off-screen URLs while preserving requests already owned by a worker.
    pub fn want_shown(&mut self) {
        self.external_art = false;
        let requests = self.visible_art_requests();
        self.sync_art_queue(requests);
        self.sync_video_queue();
    }

    fn sync_video_queue(&mut self) {
        let wanted: Vec<String> = self
            .detail
            .as_ref()
            .and_then(|detail| {
                let d = detail.data.ready()?;
                let clips = d.mp4_videos();
                if clips.is_empty() {
                    return None;
                }
                let focus_idx = detail
                    .viewer
                    .or(match detail.focus {
                        DetailFocus::Shots(i) => Some(i),
                        _ => None,
                    })
                    .filter(|&i| i < clips.len())
                    .unwrap_or(0);
                let mut out = Vec::with_capacity(2);
                out.push(clips[focus_idx].url.clone());
                if focus_idx + 1 < clips.len() {
                    out.push(clips[focus_idx + 1].url.clone());
                } else if focus_idx > 0 {
                    out.push(clips[focus_idx - 1].url.clone());
                }
                Some(out)
            })
            .unwrap_or_default();

        let wanted_set: HashSet<&str> = wanted.iter().map(String::as_str).collect();
        let mut stale = Vec::new();
        self.video_queue.retain(|url| {
            let keep = wanted_set.contains(url.as_str());
            if !keep {
                stale.push(url.clone());
            }
            keep
        });
        for url in stale {
            if !self.video_in_flight.contains(&url) && matches!(self.videos.get(&url), Some(Art::Loading)) {
                self.videos.remove(&url);
            }
        }
        for url in wanted {
            self.want_video(&url);
        }
        self.pump_videos();
    }

    fn want_video(&mut self, url: &str) {
        if self
            .video_retry
            .get(url)
            .is_some_and(|&(until, _)| self.clock < until)
        {
            return;
        }
        match self.videos.get(url) {
            Some(Art::Loading) => {
                if !self.video_in_flight.contains(url) && !self.video_queue.iter().any(|u| u == url) {
                    self.video_queue.push_back(url.to_string());
                }
                return;
            }
            Some(Art::Ready(path)) if path.is_file() => {
                self.video_disk_cache.insert(path.clone());
                return;
            }
            Some(Art::Ready(path)) => {
                let evicted = path.clone();
                self.video_disk_cache.remove(&evicted);
            }
            _ => {}
        }
        let cached = self.store.video_cache_path(url);
        if cached.is_file() {
            self.video_disk_cache.insert(cached.clone());
            self.videos.insert(url.to_string(), Art::Ready(cached));
            return;
        }
        self.video_disk_cache.remove(&cached);
        self.videos.insert(url.to_string(), Art::Loading);
        if !self.video_queue.iter().any(|u| u == url) {
            self.video_queue.push_back(url.to_string());
        }
    }

    /// Drops a cached preview video entry whose on-disk file was evicted by LRU pruning
    /// and re-queues it if still visible in the open detail view.
    pub fn evict_missing_video(&mut self, path: &std::path::Path) -> bool {
        let mut affected = self.video_disk_cache.remove(path);
        self.videos.retain(|_, state| {
            let stale = matches!(state, Art::Ready(existing) if existing == path);
            if stale {
                affected = true;
            }
            !stale
        });
        if affected {
            self.sync_video_queue();
        }
        affected
    }

    fn pump_videos(&mut self) {
        #[cfg(test)]
        if self.network_disabled {
            return;
        }
        while self.video_in_flight.is_empty() {
            let Some(url) = self.video_queue.pop_front() else { break };
            if self.video_in_flight.contains(&url) {
                continue;
            }
            self.video_in_flight.insert(url.clone());
            self.spawn(move |store| {
                let got = store.video(&url);
                Done::Video(url, got)
            });
        }
    }

    /// Cached local MP4 file path for a Store preview video URL, once downloaded.
    pub fn video_path(&self, url: &str) -> Option<&PathBuf> {
        match self.videos.get(url) {
            Some(Art::Ready(path)) => Some(path),
            _ => None,
        }
    }

    /// True while the Store preview MP4 at `url` is queued or downloading.
    pub fn video_loading(&self, url: &str) -> bool {
        matches!(self.videos.get(url), Some(Art::Loading))
    }

    /// Replaces the pending artwork download queue with prioritized requests for an
    /// external page (such as `Page::Roms`), pruning stale off-screen URLs while
    /// preserving active Store download job icons and in-flight worker tasks.
    pub fn want_external_art(&mut self, mut requests: Vec<(String, u8)>) {
        self.external_art = !requests.is_empty();
        for (job, _) in self.jobs() {
            if Self::is_download_job(job) {
                if let Some(url) = self.summary_for_job(job).and_then(|s| s.device_icon_url.as_ref()) {
                    if let Some((_, existing)) = requests.iter_mut().find(|(u, _)| u == url) {
                        *existing = (*existing).min(4);
                    } else {
                        requests.push((url.clone(), 4));
                    }
                }
            }
        }
        self.sync_art_queue(requests);
    }

    fn sync_art_queue(&mut self, requests: Vec<(String, u8)>) {
        let wanted_set: HashSet<&str> = requests.iter().map(|(url, _)| url.as_str()).collect();
        let mut stale = Vec::new();
        self.art_queue.retain(|url| {
            let keep = wanted_set.contains(url.as_str());
            if !keep {
                stale.push(url.clone());
            }
            keep
        });
        for url in stale {
            let remove_request = if let Some(request) = self.art_requests.get_mut(&url) {
                request.queued = false;
                !request.in_flight && matches!(self.art.get(&url), Some(Art::Loading))
            } else {
                false
            };
            if remove_request {
                self.art_requests.remove(&url);
                self.art.remove(&url);
            }
        }
        for (url, priority) in requests {
            self.want_with_priority(&url, priority);
        }
    }

    /// The tab shown.
    pub fn shown(&self) -> Option<&Row> {
        self.rows.get(self.tab)
    }

    /// The focused slot of the tab shown.
    pub fn col(&self) -> usize {
        self.cols.get(self.tab).copied().unwrap_or(0)
    }

    /// The card focused on the home page.
    pub fn focused(&self) -> Option<&Summary> {
        self.shown().and_then(|row| row.card(self.col()))
    }

    /// "Update all" is focused.
    pub fn update_all_focused(&self) -> bool {
        self.shown().is_some_and(|row| row.kind == RowKind::Updates && row.slots() > 0 && self.col() == 0)
    }

    /// Steps the secondary platform filter on `Games` or `Apps` by `delta` (`-1` or `+1`).
    fn step_platform(&mut self, delta: isize) {
        let Some(kind) = self.shown().map(|r| r.kind).filter(|k| k.has_platforms()) else { return };
        let old = self.platform_for(kind);
        let next = old.step(delta);
        if next == old {
            return;
        }
        if self.rows[self.tab].slots() > 0 {
            self.catalog_cols.insert(CatalogKey { kind, platform: old }, self.cols[self.tab]);
        }
        match kind {
            RowKind::Games => self.games_platform = next,
            RowKind::Apps => self.apps_platform = next,
            _ => {}
        }
        self.rebuild_platform_row(kind, false);
        self.ensure_active_catalog(false);
    }

    /// The home page shows one tab: Featured as a row of large cards, the
    /// others as a grid of `columns` across. L and R change the primary tab;
    /// on Games and Apps, L2 and R2 switch the secondary platform filter directly,
    /// and Up from the first grid row moves focus into the platform bar so Left
    /// and Right switch platforms as well.
    pub fn move_home(&mut self, action: Action, columns: usize) {
        if self.rows.is_empty() {
            return;
        }
        let kind = self.rows[self.tab].kind;
        let has_platforms = kind.has_platforms();
        let uses_catalog = kind.uses_catalog();
        let before = (self.tab, self.active_platform(), self.bar_focused, self.col());
        match action {
            Action::L | Action::R => {
                if uses_catalog && self.rows[self.tab].slots() > 0 {
                    let key = CatalogKey { kind, platform: self.platform_for(kind) };
                    self.catalog_cols.insert(key, self.cols[self.tab]);
                }
                self.tab = match action {
                    Action::L => self.tab.saturating_sub(1),
                    _ => (self.tab + 1).min(self.rows.len() - 1),
                };
                if !self.rows[self.tab].kind.has_platforms() {
                    self.bar_focused = false;
                }
                if self.rows[self.tab].kind.uses_catalog() {
                    self.ensure_active_catalog(false);
                }
            }
            Action::L2 if has_platforms => self.step_platform(-1),
            Action::R2 if has_platforms => self.step_platform(1),
            Action::Up | Action::Down | Action::Left | Action::Right => {
                let slots = self.rows[self.tab].slots();
                if has_platforms && self.bar_focused {
                    match action {
                        Action::Left => self.step_platform(-1),
                        Action::Right => self.step_platform(1),
                        Action::Down if slots > 0 => self.bar_focused = false,
                        _ => {}
                    }
                } else if has_platforms && slots == 0 {
                    match action {
                        Action::Left => self.step_platform(-1),
                        Action::Right => self.step_platform(1),
                        Action::Up => self.bar_focused = true,
                        _ => {}
                    }
                } else if has_platforms && action == Action::Up && self.cols[self.tab] < columns {
                    self.bar_focused = true;
                } else if slots > 0 {
                    let cols = if kind == RowKind::Featured { slots } else { columns };
                    self.cols[self.tab] = grid_step_by(self.cols[self.tab], slots, action, cols, cols);
                    if uses_catalog {
                        let key = CatalogKey { kind, platform: self.platform_for(kind) };
                        self.catalog_cols.insert(key, self.cols[self.tab]);
                        self.maybe_load_more(columns);
                    }
                }
            }
            _ => {}
        }
        if (self.tab, self.active_platform(), self.bar_focused, self.col()) != before {
            self.want_shown();
        }
    }

    /// Asks for art not on hand: checks the in-memory `art` map FIRST (zero SHA-256 on hit),
    /// then checks the in-memory disk cache index with zero `stat()`, or queues a download.
    pub fn want(&mut self, url: &str) {
        self.want_with_priority(url, 4);
    }

    fn want_with_priority(&mut self, url: &str, priority: u8) {
        if let Some(request) = self.art_requests.get_mut(url) {
            if request.retry_after.is_some_and(|until| self.clock < until) {
                return;
            }
            request.retry_after = None;
        }
        match self.art.get(url) {
            Some(Art::Loading) => {
                let Some(request) = self.art_requests.get_mut(url) else {
                    // A caller may have seeded a Loading state in a test or from a
                    // restored frame. Treat it as already in flight and coalesce it.
                    return;
                };
                if request.in_flight {
                    return;
                }
                request.priority = request.priority.min(priority);
                if !request.queued {
                    request.queued = true;
                    if !self.art_queue.iter().any(|queued| queued == url) {
                        self.art_queue.push_back(url.to_string());
                    }
                }
                return;
            }
            Some(Art::Ready(path)) if self.disk_cache.contains(path) => return,
            _ => {}
        }
        let cached_path = self.store.cache_path(url);
        if self.disk_cache.contains(&cached_path) {
            self.art.insert(url.to_string(), Art::Ready(cached_path));
            self.art_requests.remove(url);
            return;
        }
        let prev_failures = self.art_requests.get(url).map_or(0, |r| r.failures);
        let order = self.next_art_order;
        self.next_art_order = self.next_art_order.wrapping_add(1);
        self.art.insert(url.to_string(), Art::Loading);
        self.art_requests.insert(
            url.to_string(),
            ArtRequest {
                priority,
                order,
                queued: true,
                in_flight: false,
                retry_after: None,
                failures: prev_failures,
            },
        );
        self.art_queue.push_back(url.to_string());
    }

    fn pump_art(&mut self) {
        #[cfg(test)]
        if self.network_disabled {
            return;
        }
        while self.art_running < ART_AT_ONCE {
            let Some(url) = self.next_art_url() else { break };
            self.art_running += 1;
            if let Some(request) = self.art_requests.get_mut(&url) {
                request.queued = false;
                request.in_flight = true;
            }
            self.spawn(move |store| {
                let got = store.image(&url);
                Done::Art(url, got)
            });
        }
    }

    /// Selects the highest-priority queued artwork, while giving an adjacent request
    /// a turn after a short run of urgent work. The latter keeps a stream of current
    /// hero/grid refreshes from starving neighboring slides forever.
    fn next_art_url(&mut self) -> Option<String> {
        if self.art_queue.is_empty() {
            return None;
        }
        let mut selected = None;
        if self.art_urgent_streak >= ART_URGENT_BURST {
            selected = self
                .art_queue
                .iter()
                .enumerate()
                .filter(|(_, url)| self.art_requests.get(*url).is_some_and(|request| request.priority > 0))
                .min_by_key(|(index, url)| (self.art_requests.get(*url).map_or(0, |request| request.order), *index))
                .map(|(index, _)| index);
        }
        let index = selected.unwrap_or_else(|| {
            self.art_queue
                .iter()
                .enumerate()
                .min_by_key(|(index, url)| {
                    let request = self.art_requests.get(*url);
                    (request.map_or(4, |request| request.priority), request.map_or(0, |request| request.order), *index)
                })
                .map(|(index, _)| index)
                .unwrap_or(0)
        });
        let url = self.art_queue.remove(index).expect("selected artwork queue index");
        if let Some(request) = self.art_requests.get_mut(&url) {
            request.queued = false;
        }
        if self.art_requests.get(&url).is_some_and(|request| request.priority == 0) {
            self.art_urgent_streak = self.art_urgent_streak.saturating_add(1);
        } else {
            self.art_urgent_streak = 0;
        }
        Some(url)
    }

    /// The art at `url` on the card, once downloaded.
    pub fn art_path(&self, url: Option<&str>) -> Option<&PathBuf> {
        match self.art.get(url?) {
            Some(Art::Ready(path)) => Some(path),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn art_queue_urls(&self) -> Vec<String> {
        self.art_queue.iter().cloned().collect()
    }

    #[cfg(test)]
    pub(crate) fn inject_art_done(&self, url: &str, path: PathBuf) {
        let _ = self.send.send(Done::Art(url.to_string(), Ok(path)));
    }

    /// Opens a gizlet's page; `preview` is what a list showed of it.
    pub fn open(&mut self, repo: &str, preview: Option<Summary>) {
        self.resolving = None;
        let key = repo.to_ascii_lowercase();
        let cached = self.detail_cache.get(&key).cloned();
        let very_recent = cached.as_ref().is_some_and(|(_, at)| self.clock - *at < 10.0);
        let data = match cached {
            Some((detail, _)) => Load::Ready(detail),
            None => Load::Loading,
        };
        self.detail_revision = self.detail_revision.wrapping_add(1);
        let community_ok = data
            .ready()
            .map(|d| &d.summary)
            .or(preview.as_ref())
            .is_some_and(|s| !s.is_web_hidden());
        self.detail = Some(DetailView {
            repo: repo.to_string(),
            preview,
            data,
            focus: DetailFocus::Actions(0),
            viewer: None,
            qr: None,
            about_step: 0,
            about_steps: std::cell::Cell::new(0),
            channel: None,
            my_rating: None,
            my_rating_fetched: false,
            rating_pending: false,
            like_pending: false,
            comments_preview: Load::Loading,
            comments_preview_fetched: false,
            community_col: 0,
        });
        if community_ok {
            self.ensure_likes_loaded();
            self.fetch_comments_preview(repo);
            self.fetch_my_rating(repo);
        } else if self.account.is_some() {
            self.ensure_likes_loaded();
        }
        self.want_shown();
        // Serve cached detail immediately (SWR), and revalidate in the background unless
        // fetched within the last 10s or already in flight.
        if very_recent || self.detail_in_flight.contains(&key) {
            return;
        }
        self.detail_in_flight.insert(key);
        let seq = self.detail_seq;
        let community_rev = self.community_summary_rev;
        let repo = repo.to_string();
        self.spawn(move |store| {
            let got = store.detail(&repo).map(Box::new);
            Done::Detail { seq, community_rev, repo, result: got }
        });
    }

    /// True if the signed-in account currently likes `repo` (according to the cached set).
    pub fn is_liked(&self, repo: &str) -> bool {
        self.account.is_some()
            && self.liked_repos.as_ref().is_some_and(|set| set.contains(&repo.to_ascii_lowercase()))
    }

    /// True while the initial `GET /api/v1/me/likes` list is still being fetched for the signed-in account.
    pub fn likes_loading(&self) -> bool {
        self.account.is_some() && self.liked_repos.is_none() && self.likes_loading
    }

    /// Loads `GET /api/v1/me/likes` once per sign-in session and caches it in memory.
    pub fn ensure_likes_loaded(&mut self) {
        if self.account.is_none() || self.liked_repos.is_some() || self.likes_loading {
            return;
        }
        self.likes_loading = true;
        let seq = self.community_seq;
        let like_seq = self.like_seq;
        self.spawn(move |store| Done::LikesList { seq, like_seq, result: store.liked_repos() });
    }

    /// Fetches the first page of public comments for `repo` (independent of `my_rating`
    /// so a late detail response never invalidates pagination or clobbers loaded discussion).
    fn fetch_comments_preview(&mut self, repo: &str) {
        if let Some(detail) = self.detail.as_mut().filter(|d| d.repo.eq_ignore_ascii_case(repo)) {
            detail.comments_preview_fetched = true;
        }
        self.comments_seq = self.comments_seq.wrapping_add(1);
        let cseq = self.comments_seq;
        let repo_c = repo.to_string();
        self.spawn(move |store| Done::CommentsPage {
            seq: cseq,
            repo: repo_c.clone(),
            append: false,
            result: store.comments(&repo_c, None),
        });
    }

    /// Fetches the signed-in account's rating for `repo` independently of comments.
    fn fetch_my_rating(&mut self, repo: &str) {
        if self.account.is_none() {
            return;
        }
        if let Some(detail) = self.detail.as_mut().filter(|d| d.repo.eq_ignore_ascii_case(repo)) {
            detail.my_rating_fetched = true;
        }
        let seq = self.community_seq;
        let rating_seq = self.rating_seq;
        let repo_r = repo.to_string();
        self.spawn(move |store| Done::MyRating {
            seq,
            rating_seq,
            repo: repo_r.clone(),
            result: store.my_rating(&repo_r),
        });
    }

    fn next_community_summary_rev(&mut self) -> u64 {
        self.community_summary_rev = self.community_summary_rev.wrapping_add(1);
        self.community_summary_rev
    }

    fn reconcile_detail_community_summary(&mut self, key: &str, community_rev: u64, summary: &mut Summary) {
        let Some(patch) = self.community_summary_patches.get_mut(key) else {
            return;
        };
        if let Some((rev, likes)) = patch.likes {
            if rev > community_rev {
                summary.likes = likes;
            } else {
                patch.likes = None;
            }
        }
        if let Some((rev, ref rating)) = patch.rating {
            if rev > community_rev {
                summary.rating = rating.clone();
            } else {
                patch.rating = None;
            }
        }
        if let Some((rev, comments)) = patch.comments {
            if rev > community_rev {
                summary.comments = comments;
            } else {
                patch.comments = None;
            }
        }
        if patch.likes.is_none() && patch.rating.is_none() && patch.comments.is_none() {
            self.community_summary_patches.remove(key);
        }
    }

    fn fetch_my_comments(&mut self, repo: &str) {
        if self.account.is_none() {
            return;
        }
        let seq = self.community_seq;
        let repo = repo.to_string();
        self.spawn(move |store| Done::MyComments {
            seq,
            repo: repo.clone(),
            result: store.my_comments(&repo),
        });
    }

    fn apply_like_state(&mut self, repo: &str, liked: bool, likes: u64, record_patch: bool) {
        let key = repo.to_ascii_lowercase();
        if record_patch {
            let rev = self.next_community_summary_rev();
            self.community_summary_patches.entry(key.clone()).or_default().likes = Some((rev, likes));
        } else if let Some(patch) = self.community_summary_patches.get_mut(&key) {
            patch.likes = None;
            if patch.rating.is_none() && patch.comments.is_none() {
                self.community_summary_patches.remove(&key);
            }
        }
        let set = self.liked_repos.get_or_insert_with(HashSet::new);
        if liked {
            set.insert(key.clone());
        } else {
            set.remove(&key);
        }
        if let Some((cached, _)) = self.detail_cache.get_mut(&key) {
            cached.summary.likes = likes;
        }
        if let Some(detail) = self.detail.as_mut().filter(|d| d.repo.eq_ignore_ascii_case(repo)) {
            if let Some(preview) = detail.preview.as_mut() {
                preview.likes = likes;
            }
            if let Load::Ready(data) = &mut detail.data {
                data.summary.likes = likes;
            }
        }
    }

    fn sync_rating_summary(&mut self, repo: &str, rating: store::Rating) {
        let key = repo.to_ascii_lowercase();
        let rev = self.next_community_summary_rev();
        self.community_summary_patches.entry(key.clone()).or_default().rating = Some((rev, rating.clone()));
        if let Some((cached, _)) = self.detail_cache.get_mut(&key) {
            cached.summary.rating = rating.clone();
        }
        if let Some(detail) = self.detail.as_mut().filter(|d| d.repo.eq_ignore_ascii_case(repo)) {
            if let Some(preview) = detail.preview.as_mut() {
                preview.rating = rating.clone();
            }
            if let Load::Ready(data) = &mut detail.data {
                data.summary.rating = rating;
            }
        }
    }

    fn sync_comment_count(&mut self, repo: &str, count: u64) {
        let key = repo.to_ascii_lowercase();
        let rev = self.next_community_summary_rev();
        self.community_summary_patches.entry(key.clone()).or_default().comments = Some((rev, count));
        if let Some((cached, _)) = self.detail_cache.get_mut(&key) {
            cached.summary.comments = count;
        }
        if let Some(detail) = self.detail.as_mut().filter(|d| d.repo.eq_ignore_ascii_case(repo)) {
            if let Some(preview) = detail.preview.as_mut() {
                preview.comments = count;
            }
            if let Load::Ready(data) = &mut detail.data {
                data.summary.comments = count;
            }
        }
    }

    /// Optimistically toggles the signed-in account's like on the open detail page.
    /// Returns `Some(true)` if toggled to liked (so UI can trigger a heart pop), `Some(false)` if unliked.
    pub fn toggle_like(&mut self) -> Option<bool> {
        if self.account.is_none() {
            return None;
        }
        // Wait until the initial likes list has resolved so we never issue a duplicate PUT
        // when the user actually already liked this gizlet and intends to unlike it.
        if self.liked_repos.is_none() {
            self.ensure_likes_loaded();
            return None;
        }
        let (repo, prev_likes) = {
            let detail = self.detail.as_ref()?;
            if detail.like_pending || !detail.community_enabled() {
                return None;
            }
            (detail.repo.clone(), detail.summary().map_or(0, |s| s.likes))
        };
        let repo_key = repo.to_ascii_lowercase();
        if self.like_seqs.contains_key(&repo_key) {
            return None;
        }
        let prev_liked = self.is_liked(&repo);
        let want = !prev_liked;
        let next_likes = if want { prev_likes.saturating_add(1) } else { prev_likes.saturating_sub(1) };
        self.apply_like_state(&repo, want, next_likes, true);
        if let Some(detail) = self.detail.as_mut() {
            detail.like_pending = true;
        }
        self.like_seq = self.like_seq.wrapping_add(1);
        let seq = self.like_seq;
        let community_seq = self.community_seq;
        self.like_seqs.insert(repo_key, seq);
        self.spawn(move |store| Done::Liked {
            community_seq,
            seq,
            repo: repo.clone(),
            prev_liked,
            prev_likes,
            result: store.set_liked(&repo, want),
        });
        Some(want)
    }

    /// Saves a 1–5 star rating for the open detail page.
    pub fn set_rating(&mut self, stars: u8) -> bool {
        if self.account.is_none() || !(1..=5).contains(&stars) {
            return false;
        }
        let Some(detail) = self.detail.as_mut() else { return false };
        if detail.rating_pending || !detail.community_enabled() {
            return false;
        }
        detail.rating_pending = true;
        let repo = detail.repo.clone();
        self.rating_seq = self.rating_seq.wrapping_add(1);
        let seq = self.rating_seq;
        self.spawn(move |store| Done::RatingSaved {
            seq,
            repo: repo.clone(),
            stars: Some(stars),
            result: store.set_rating(&repo, stars),
        });
        true
    }

    /// Clears the signed-in account's rating on the open detail page.
    pub fn clear_rating(&mut self) -> bool {
        if self.account.is_none() {
            return false;
        }
        let Some(detail) = self.detail.as_mut() else { return false };
        if detail.rating_pending || !detail.community_enabled() || detail.my_rating.is_none() {
            return false;
        }
        detail.rating_pending = true;
        let repo = detail.repo.clone();
        self.rating_seq = self.rating_seq.wrapping_add(1);
        let seq = self.rating_seq;
        self.spawn(move |store| Done::RatingSaved {
            seq,
            repo: repo.clone(),
            stars: None,
            result: store.clear_rating(&repo),
        });
        true
    }

    /// Opens the dedicated comments page for the currently open detail view.
    pub fn open_comments(&mut self, title: String, from_teaser: bool) -> bool {
        let Some(detail) = self.detail.as_ref() else { return false };
        if !detail.community_enabled() {
            return false;
        }
        let repo = detail.repo.clone();
        let icon_url = detail.summary().and_then(|s| s.device_icon_url.clone());
        let summary_count = detail.summary().map_or(0, |s| s.comments);
        let (comments, total_count, next_cursor, need_fetch) = match &detail.comments_preview {
            Load::Ready(page) => (
                Load::Ready(page.comments.clone()),
                page.count.max(summary_count),
                page.next_cursor.clone(),
                false,
            ),
            _ => (Load::Loading, summary_count, None, true),
        };
        let mut view = CommentsView {
            repo: repo.clone(),
            title,
            icon_url,
            comments,
            total_count,
            next_cursor,
            loading_more: false,
            my_ids: HashSet::new(),
            expanded_threads: HashSet::new(),
            focus: 0,
            body_step: 0,
            body_steps: std::cell::Cell::new(0),
            from_teaser,
            posting: false,
        };
        if view.rows(self.account.is_some()).len() > 1 {
            view.focus = 1;
        }
        self.comments = Some(view);
        if need_fetch {
            self.fetch_comments_preview(&repo);
        }
        if self.account.is_some() {
            self.fetch_my_comments(&repo);
        }
        true
    }

    /// Closes the comments page and restores detail focus to the entry point that opened it.
    pub fn close_comments(&mut self) {
        if let Some(view) = self.comments.take() {
            if let Some(detail) = self.detail.as_mut() {
                detail.focus = if view.from_teaser && detail.data.ready().is_some() && detail.community_enabled() {
                    DetailFocus::CommentsTeaser
                } else if detail.community_enabled() {
                    detail.community_col = 2;
                    DetailFocus::Community(2)
                } else {
                    DetailFocus::Actions(0)
                };
            }
        }
    }

    /// Moves focus inside `Page::StoreComments`, stepping through long comments taller
    /// than the viewport before advancing rows and auto-paginating near the bottom.
    pub fn move_comments(&mut self, delta: isize) {
        let signed_in = self.account.is_some();
        let should_load_more = {
            let Some(view) = self.comments.as_mut() else { return };
            let len = view.rows(signed_in).len();
            if len == 0 {
                return;
            }
            if delta > 0 && view.body_step < view.body_steps.get() {
                view.body_step += 1;
                return;
            }
            if delta < 0 && view.body_step > 0 {
                view.body_step -= 1;
                return;
            }
            let prev_focus = view.focus;
            if delta < 0 {
                view.focus = view.focus.saturating_sub(delta.unsigned_abs());
            } else if delta > 0 {
                view.focus = (view.focus + delta as usize).min(len - 1);
            }
            if view.focus != prev_focus {
                view.body_step = 0;
                view.body_steps.set(0);
            }
            !view.loading_more && view.next_cursor.is_some() && view.focus + 2 >= len
        };
        if should_load_more {
            self.load_more_comments();
        }
    }

    /// Loads the next page of comments when `next_cursor` is available.
    pub fn load_more_comments(&mut self) {
        let Some(view) = self.comments.as_mut() else { return };
        if view.loading_more {
            return;
        }
        let Some(cursor) = view.next_cursor.clone() else { return };
        view.loading_more = true;
        let repo = view.repo.clone();
        let seq = self.comments_seq;
        self.spawn(move |store| Done::CommentsPage {
            seq,
            repo: repo.clone(),
            append: true,
            result: store.comments(&repo, Some(&cursor)),
        });
    }

    /// Expands all hidden replies in `thread_id`.
    pub fn expand_comment_thread(&mut self, thread_id: u64) {
        if let Some(view) = self.comments.as_mut() {
            view.expanded_threads.insert(thread_id);
        }
    }

    /// Posts a new top-level comment (`parent_id = None`) or reply (`parent_id = Some(id)`).
    pub fn post_comment(&mut self, repo: &str, body: String, parent_id: Option<u64>) -> bool {
        if self.account.is_none() {
            return false;
        }
        if let Some(view) = self.comments.as_mut().filter(|c| c.repo.eq_ignore_ascii_case(repo)) {
            if view.posting {
                return false;
            }
            view.posting = true;
        }
        let seq = self.community_seq;
        let repo = repo.to_string();
        self.spawn(move |store| Done::CommentPosted {
            seq,
            repo: repo.clone(),
            parent_id,
            result: store.post_comment(&repo, &body, parent_id),
        });
        true
    }

    /// Deletes one of the signed-in account's own comments or replies.
    pub fn delete_comment(&mut self, id: u64) -> bool {
        if self.account.is_none() {
            return false;
        }
        let Some(repo) = self.comments.as_ref().map(|c| c.repo.clone()) else { return false };
        let seq = self.community_seq;
        self.spawn(move |store| Done::CommentDeleted {
            seq,
            repo,
            id,
            result: store.delete_comment(id),
        });
        true
    }

    fn insert_posted_comment(&mut self, repo: &str, parent_id: Option<u64>, comment: store::Comment) {
        fn has_comment_id(threads: &[store::Comment], id: u64) -> bool {
            threads.iter().any(|t| t.id == id || t.replies.iter().any(|r| r.id == id))
        }
        let affects_open = self.comments.as_ref().is_some_and(|c| c.repo.eq_ignore_ascii_case(repo))
            || self.detail.as_ref().is_some_and(|d| d.repo.eq_ignore_ascii_case(repo));
        if affects_open {
            // Invalidate any older in-flight comments GET for the open repo so it cannot overwrite the post.
            self.comments_seq = self.comments_seq.wrapping_add(1);
        }
        let new_id = comment.id;
        let resolved_parent = comment.parent_id.or(parent_id);
        let mut updated_count = None;
        let mut refetch_initial = false;
        if let Some(view) = self.comments.as_mut().filter(|c| c.repo.eq_ignore_ascii_case(repo)) {
            refetch_initial = !matches!(view.comments, Load::Ready(_));
            view.loading_more = false;
            view.my_ids.insert(new_id);
            let already_present = matches!(&view.comments, Load::Ready(threads) if has_comment_id(threads, new_id));
            if !already_present {
                view.total_count = view.total_count.saturating_add(1);
            }
            updated_count = Some(view.total_count);
            if let Load::Ready(threads) = &mut view.comments {
                if already_present {
                    if let Some(thread) = threads.iter().find(|t| t.replies.iter().any(|r| r.id == new_id)) {
                        view.expanded_threads.insert(thread.id);
                    }
                } else if let Some(pid) = resolved_parent {
                    if let Some(thread) = threads
                        .iter_mut()
                        .find(|t| t.id == pid || t.replies.iter().any(|r| r.id == pid))
                    {
                        let tid = thread.id;
                        thread.replies.push(comment.clone());
                        view.expanded_threads.insert(tid);
                    } else {
                        threads.insert(0, comment.clone());
                    }
                } else {
                    threads.insert(0, comment.clone());
                }
            } else {
                view.comments = Load::Ready(vec![comment.clone()]);
            }
            let rows = view.rows(self.account.is_some());
            if let Some(idx) = rows.iter().position(|r| matches!(r, CommentRow::Comment { id, .. } if *id == new_id)) {
                view.focus = idx;
                view.body_step = 0;
                view.body_steps.set(0);
            }
        }
        let mut refetch_preview = false;
        if let Some(detail) = self.detail.as_mut().filter(|d| d.repo.eq_ignore_ascii_case(repo)) {
            let already_in_preview =
                matches!(&detail.comments_preview, Load::Ready(page) if has_comment_id(&page.comments, new_id));
            let next_count = updated_count.unwrap_or_else(|| {
                if already_in_preview {
                    match &detail.comments_preview {
                        Load::Ready(page) => page.count,
                        _ => detail.summary().map_or(0, |s| s.comments),
                    }
                } else {
                    detail.summary().map_or(0, |s| s.comments).saturating_add(1)
                }
            });
            updated_count = Some(next_count);
            if let Load::Ready(page) = &mut detail.comments_preview {
                page.count = next_count;
                if !already_in_preview {
                    if let Some(pid) = resolved_parent {
                        if let Some(thread) = page
                            .comments
                            .iter_mut()
                            .find(|t| t.id == pid || t.replies.iter().any(|r| r.id == pid))
                        {
                            thread.replies.push(comment);
                        }
                    } else {
                        page.comments.insert(0, comment);
                    }
                }
            } else if matches!(detail.comments_preview, Load::Loading) {
                refetch_preview = true;
            }
        }
        if let Some(count) = updated_count {
            self.sync_comment_count(repo, count);
        }
        // If posting finished before an in-flight initial GET returned, fetch a fresh full page now
        // so prior comments appear alongside the newly posted one.
        if affects_open && (refetch_initial || refetch_preview) {
            let seq = self.comments_seq;
            let repo_c = repo.to_string();
            self.spawn(move |store| Done::CommentsPage {
                seq,
                repo: repo_c.clone(),
                append: false,
                result: store.comments(&repo_c, None),
            });
        }
    }

    fn remove_deleted_comment(&mut self, repo: &str, id: u64) {
        let affects_open = self.comments.as_ref().is_some_and(|c| c.repo.eq_ignore_ascii_case(repo))
            || self.detail.as_ref().is_some_and(|d| d.repo.eq_ignore_ascii_case(repo));
        if affects_open {
            self.comments_seq = self.comments_seq.wrapping_add(1);
        }
        fn remove_from(threads: &mut Vec<store::Comment>, id: u64) {
            if let Some(pos) = threads.iter().position(|t| t.id == id) {
                if threads[pos].replies.is_empty() {
                    threads.remove(pos);
                } else {
                    let t = &mut threads[pos];
                    t.deleted = true;
                    t.body = None;
                    t.author = store::CommentAuthor::default();
                }
                return;
            }
            threads.retain_mut(|t| {
                t.replies.retain(|r| r.id != id);
                !(t.deleted && t.replies.is_empty())
            });
        }
        let mut updated_count = None;
        let mut refetch_initial = false;
        if let Some(view) = self.comments.as_mut().filter(|c| c.repo.eq_ignore_ascii_case(repo)) {
            refetch_initial = !matches!(view.comments, Load::Ready(_));
            view.loading_more = false;
            view.my_ids.remove(&id);
            view.total_count = view.total_count.saturating_sub(1);
            updated_count = Some(view.total_count);
            if let Load::Ready(threads) = &mut view.comments {
                remove_from(threads, id);
            }
            let len = view.rows(self.account.is_some()).len();
            view.focus = view.focus.min(len.saturating_sub(1));
            view.body_step = 0;
            view.body_steps.set(0);
        }
        let mut refetch_preview = false;
        if let Some(detail) = self.detail.as_mut().filter(|d| d.repo.eq_ignore_ascii_case(repo)) {
            let next_count = updated_count.unwrap_or_else(|| detail.summary().map_or(0, |s| s.comments).saturating_sub(1));
            updated_count = Some(next_count);
            if let Load::Ready(page) = &mut detail.comments_preview {
                page.count = next_count;
                remove_from(&mut page.comments, id);
            } else if matches!(detail.comments_preview, Load::Loading) {
                refetch_preview = true;
            }
        }
        if let Some(count) = updated_count {
            self.sync_comment_count(repo, count);
        }
        if affects_open && (refetch_initial || refetch_preview) {
            let seq = self.comments_seq;
            let repo_c = repo.to_string();
            self.spawn(move |store| Done::CommentsPage {
                seq,
                repo: repo_c.clone(),
                append: false,
                result: store.comments(&repo_c, None),
            });
        }
    }

    /// What the open page offers, given what kind of gizlet with its ID is installed.
    pub fn offers(&self, installed: Option<Kind>) -> Vec<Offer> {
        let Some(detail) = &self.detail else { return Vec::new() };
        if let Some((job, _)) = self.job_for(&detail.repo) {
            return if job.can_cancel && !job.cancelling {
                vec![Offer::CancelDownload(job.id.clone())]
            } else {
                Vec::new()
            };
        }
        let Some(summary) = detail.summary() else { return Vec::new() };
        // Servers from before channels do not say what each offers: the page then offers none.
        let channels = detail.data.ready().and_then(|d| d.summary.channels.as_ref());
        let dev_only = channels.is_some_and(|c| c.dev_only());
        // The page describes the newest stable release, else the newest dev one: a newer dev
        // release may have a package for this device when that one does not, so the channel
        // can still be chosen and Install asks the Store on dev.
        let available = detail.data.ready().is_none_or(|d| d.package_here().is_some());
        let dev_newer = channels.is_some_and(|c| c.dev.is_some() && !c.dev_only());
        let channel = self.detail_channel();
        let installable = available || (dev_newer && channel == Channel::Dev);
        let Some(kind) = installed else {
            let mut offers = Vec::new();
            if installable {
                offers.push(Offer::Install(channel));
            }
            if channels.is_some() && (available || dev_newer) {
                offers.push(Offer::Channel((!dev_only).then_some(channel)));
            }
            return offers;
        };
        let mut offers = Vec::new();
        let origin = self.origins.get(&summary.id).filter(|o| o.repo.eq_ignore_ascii_case(&detail.repo));
        if let Some(update) = self.updates.iter().find(|u| u.id == summary.id && u.has_update()).filter(|_| origin.is_some()) {
            offers.push(Offer::Update(update.version.clone().unwrap_or_default(), update.is_downgrade()));
        }
        // Installed from a file or another repository: installing from here replaces it, saves kept,
        // from the channel chosen here, as before installing.
        let replaceable = origin.is_none()
            && summary.is_service() == (kind == Kind::Service)
            && summary.is_runtime() == (kind == Kind::Runtime);
        if replaceable && installable {
            offers.push(Offer::Install(channel));
        }
        match kind {
            Kind::Service => offers.push(Offer::Manage),
            Kind::App => offers.push(Offer::Open),
            Kind::Runtime => {}
        }
        offers.push(Offer::Uninstall);
        if let Some(origin) = origin.filter(|_| channels.is_some()) {
            // One that has only development releases still switches: to wait for its first stable one.
            offers.push(Offer::Channel(Some(origin.channel)));
        } else if replaceable && channels.is_some() && (available || dev_newer) {
            offers.push(Offer::Channel((!dev_only).then_some(channel)));
        }
        offers
    }

    /// The channel Install on the open page installs from: the one chosen there, else dev for a
    /// gizlet that has only development releases, else stable.
    pub fn detail_channel(&self) -> Channel {
        let Some(detail) = &self.detail else { return Channel::Stable };
        // The list's card says so too, before the page arrives.
        let dev_only = detail.summary().is_some_and(Summary::dev_only);
        if dev_only {
            return Channel::Dev;
        }
        detail.channel.unwrap_or_default()
    }

    /// Switches the channel on the open page: before installing from it (nothing installed with its
    /// ID, or a copy from a file or another repository, which Install replaces), what Install
    /// installs; once installed from it, the channel the Store follows for it.
    pub fn switch_detail_channel(&mut self, installed: Option<Kind>, name: &str) -> Result<usize, Error> {
        let Some(detail) = &self.detail else { return Ok(0) };
        let Some(summary) = detail.summary().cloned() else { return Ok(0) };
        let repo = detail.repo.clone();
        if let Some(kind) = installed {
            if let Some(origin) = self.origins.get(&summary.id).filter(|o| o.repo.eq_ignore_ascii_case(&repo)) {
                let to = other_channel(origin.channel);
                return self.set_channel(&repo, &summary.id, name, to);
            }
            if summary.is_service() != (kind == Kind::Service) || summary.is_runtime() != (kind == Kind::Runtime) {
                return Ok(0);
            }
        }
        if summary.dev_only() {
            return Ok(0);
        }
        let to = other_channel(self.detail_channel());
        if let Some(detail) = self.detail.as_mut() {
            detail.channel = Some(to);
        }
        Ok(0)
    }

    /// The gizlet on the open page is installed from somewhere else than its repository.
    pub fn other_source(&self, installed: Option<Kind>) -> bool {
        let (Some(detail), Some(_)) = (&self.detail, installed) else { return false };
        detail.summary().is_some_and(|s| self.origins.get(&s.id).is_none_or(|o| !o.repo.eq_ignore_ascii_case(&detail.repo)))
    }

    /// Keeps focus on a button the page still has, after an install or removal changes them.
    pub fn clamp_detail(&mut self, offers: usize) {
        if let Some(DetailView { focus: DetailFocus::Actions(i), .. }) = self.detail.as_mut() {
            *i = (*i).min(offers.saturating_sub(1));
        }
    }

    pub fn move_detail(&mut self, action: Action, offers: usize) {
        let Some(detail) = self.detail.as_mut() else { return };
        let shots = detail.data.ready().map_or(0, |d| d.media_count());
        let links = detail.data.ready().map_or(0, |d| d.follow_links().len());
        let community = detail.community_enabled();
        let has_teaser = community && detail.data.ready().is_some();
        // Within the description and controls, Up and Down scroll before leaving
        // them; at their end, Down goes on to the comments teaser or developer links.
        match (detail.focus, action) {
            (DetailFocus::About, Action::Down)
                if (!has_teaser && links == 0) || detail.about_step < detail.about_steps.get() =>
            {
                detail.about_step = (detail.about_step + 1).min(detail.about_steps.get());
                return;
            }
            (DetailFocus::About, Action::Up) if detail.about_step > 0 => {
                detail.about_step -= 1;
                return;
            }
            _ => {}
        }
        if let DetailFocus::Community(i) = detail.focus {
            if matches!(action, Action::Up | Action::Down) {
                detail.community_col = i.min(2);
            }
        }
        detail.about_step = 0;
        let col = detail.community_col.min(2);
        detail.focus = match (detail.focus, action) {
            (DetailFocus::Actions(i), Action::Left) => DetailFocus::Actions(i.saturating_sub(1)),
            (DetailFocus::Actions(i), Action::Right) => DetailFocus::Actions((i + 1).min(offers.saturating_sub(1))),
            (DetailFocus::Actions(_), Action::Down) if community => DetailFocus::Community(col),
            (DetailFocus::Actions(_), Action::Down) if shots > 0 => DetailFocus::Shots(0),
            (DetailFocus::Actions(_), Action::Down) => DetailFocus::About,
            (DetailFocus::Community(i), Action::Left) => {
                let next = i.saturating_sub(1);
                detail.community_col = next;
                DetailFocus::Community(next)
            }
            (DetailFocus::Community(i), Action::Right) => {
                let next = (i + 1).min(2);
                detail.community_col = next;
                DetailFocus::Community(next)
            }
            (DetailFocus::Community(_), Action::Up) => DetailFocus::Actions(0),
            (DetailFocus::Community(_), Action::Down) if shots > 0 => DetailFocus::Shots(0),
            (DetailFocus::Community(_), Action::Down) => DetailFocus::About,
            (DetailFocus::Shots(i), Action::Left) => DetailFocus::Shots(i.saturating_sub(1)),
            (DetailFocus::Shots(i), Action::Right) => DetailFocus::Shots((i + 1).min(shots - 1)),
            (DetailFocus::Shots(_), Action::Up) if community => DetailFocus::Community(col),
            (DetailFocus::Shots(_), Action::Up) => DetailFocus::Actions(0),
            (DetailFocus::Shots(_), Action::Down) => DetailFocus::About,
            (DetailFocus::About, Action::Up) if shots > 0 => DetailFocus::Shots(0),
            (DetailFocus::About, Action::Up) if community => DetailFocus::Community(col),
            (DetailFocus::About, Action::Up) => DetailFocus::Actions(0),
            (DetailFocus::About, Action::Down) if has_teaser => DetailFocus::CommentsTeaser,
            (DetailFocus::About, Action::Down) if links > 0 => DetailFocus::Links(0),
            (DetailFocus::CommentsTeaser, Action::Up) => {
                detail.about_step = detail.about_steps.get();
                DetailFocus::About
            }
            (DetailFocus::CommentsTeaser, Action::Down) if links > 0 => DetailFocus::Links(0),
            (DetailFocus::Links(i), Action::Left) => DetailFocus::Links(i.saturating_sub(1)),
            (DetailFocus::Links(i), Action::Right) => DetailFocus::Links((i + 1).min(links.saturating_sub(1))),
            // Back up to the comments teaser, or the end of About when hidden.
            (DetailFocus::Links(_), Action::Up) if has_teaser => DetailFocus::CommentsTeaser,
            (DetailFocus::Links(_), Action::Up) => {
                detail.about_step = detail.about_steps.get();
                DetailFocus::About
            }
            (focus, _) => focus,
        };
        if matches!(detail.focus, DetailFocus::Community(_)) && !community {
            detail.focus = DetailFocus::Actions(0);
        }
        if matches!(detail.focus, DetailFocus::CommentsTeaser) && !has_teaser {
            detail.focus = DetailFocus::About;
        }
        if let DetailFocus::Actions(i) = detail.focus {
            detail.focus = DetailFocus::Actions(i.min(offers.saturating_sub(1)));
        }
        self.want_shown();
    }

    /// Closes the detail page and immediately restores artwork for the Store grid
    /// underneath it. The grid's tab and focused slot stay untouched.
    pub fn close_detail(&mut self) {
        self.detail = None;
        self.comments = None;
        self.want_shown();
    }

    pub fn search(&mut self, query: String) {
        let query = query.trim().to_string();
        self.search = Some(SearchView { query: query.clone(), results: Some(Load::Loading), focus: 0 });
        self.spawn(move |store| {
            let got = store.search(&query);
            Done::Search(query, got)
        });
    }

    pub fn resolve(&mut self, link: String) {
        self.links += 1;
        let seq = self.links;
        self.resolving = Some(seq);
        self.spawn(move |store| Done::Resolved(seq, store.resolve(&link)));
    }

    /// Installs the gizlet on the open page, after what is installing now: from dev when chosen,
    /// else as the Store decides, stable unless the gizlet has only development releases.
    pub fn install(&mut self, repo: &str, id: &str, name: &str, kind: Kind, channel: Channel) -> Result<usize, Error> {
        #[cfg(test)]
        {
            self.last_install_kind = Some(kind);
        }
        let channel = (channel == Channel::Dev).then_some(Channel::Dev);
        self.submit(vec![Request { repo: repo.into(), id: id.into(), name: name.into(), operation: Operation::Install(kind), channel }])
    }

    /// Makes the Store follow `channel` for the installed gizlet `id`; its updates are checked again once it does.
    pub fn set_channel(&mut self, repo: &str, id: &str, name: &str, channel: Channel) -> Result<usize, Error> {
        self.submit(vec![Request { repo: repo.into(), id: id.into(), name: name.into(), operation: Operation::Channel(channel), channel: None }])
    }

    /// The channel the Store follows for the installed gizlet `id`, when it came from the Store.
    pub fn channel_of(&self, id: &str) -> Option<Channel> {
        self.origins.get(id).map(|o| o.channel)
    }

    /// The channel the Store follows for `id` when the installed copy came from `repo`; none for a
    /// copy from a file or another repository, which installing from `repo` would replace.
    pub fn channel_from(&self, id: &str, repo: &str) -> Option<Channel> {
        self.origins.get(id).filter(|o| o.repo.eq_ignore_ascii_case(repo)).map(|o| o.channel)
    }

    /// Something is installing, updating or removing, or waits to.
    pub fn busy(&self) -> bool {
        self.job.is_some() || !self.queue.is_empty()
    }

    pub fn holds_launcher(&self) -> bool {
        match self.jobs {
            #[cfg(any(test, not(all(feature = "gizlet-os", target_os = "linux"))))]
            Jobs::Local(_) => self.busy(),
            #[cfg(all(feature = "gizlet-os", target_os = "linux"))]
            Jobs::Remote(_) => false,
        }
    }

    pub fn upgrade(&mut self, update: &UpdateStatus, name: &str) -> Result<usize, Error> {
        self.submit(vec![upgrade_request(update, name)])
    }

    pub fn remove(&mut self, repo: &str, id: &str, name: &str) -> Result<usize, Error> {
        self.submit(vec![Request { repo: repo.into(), id: id.into(), name: name.into(), operation: Operation::Remove, channel: None }])
    }

    pub fn install_asset(&mut self, repo: &str, id: &str, display_name: &str, slot: &str) -> Result<usize, Error> {
        self.submit(vec![Request {
            repo: repo.into(),
            id: id.into(),
            name: display_name.into(),
            operation: Operation::InstallAsset { name: slot.into() },
            channel: None,
        }])
    }

    pub fn remove_asset(&mut self, repo: &str, id: &str, display_name: &str, slot: &str) -> Result<usize, Error> {
        self.submit(vec![Request {
            repo: repo.into(),
            id: id.into(),
            name: display_name.into(),
            operation: Operation::RemoveAsset { name: slot.into() },
            channel: None,
        }])
    }

    /// Queues background unpacking of a `.gzl` archive dropped directly into `/media/tf1/apps/`.
    pub fn unpack_dropped_gzl(&mut self, id: &str, display_name: &str) -> Result<usize, Error> {
        self.submit(vec![Request {
            repo: String::new(),
            id: id.into(),
            name: display_name.into(),
            operation: Operation::UnpackDroppedGzl,
            channel: None,
        }])
    }

    /// Queues every non-runtime, Store-visible update not queued yet; how many were.
    pub fn upgrade_all(&mut self, lang: &str) -> Result<usize, Error> {
        let requests = self
            .updates
            .iter()
            .filter(|update| update.has_update() && !update.is_runtime() && !self.is_store_hidden_update(update))
            .map(|update| upgrade_request(update, update.name_for(lang)))
            .collect();
        self.submit(requests)
    }

    /// Queues every shared runtime update not queued yet; how many were.
    pub fn upgrade_all_runtimes(&mut self, lang: &str) -> Result<usize, Error> {
        let requests = self.updates.iter().filter(|update| update.has_update() && update.is_runtime())
            .map(|update| upgrade_request(update, update.name_for(lang))).collect();
        self.submit(requests)
    }

    pub fn app_updates_count(&self) -> usize {
        self.updates
            .iter()
            .filter(|u| u.has_update() && !u.is_runtime() && !self.is_store_hidden_update(u))
            .count()
    }

    pub fn runtime_updates_count(&self) -> usize {
        self.updates.iter().filter(|u| u.has_update() && u.is_runtime()).count()
    }

    pub fn on_platform_picker(&self) -> bool {
        self.section == StoreSection::Platforms && self.store_platform.is_none()
    }

    /// Whether the current Store section is the fixed single-tag `Launchers` subcategory shelf,
    /// where gizlet.io ORs tags so the `X` filter drawer is disabled.
    pub fn on_launcher_card(&self) -> bool {
        self.section == StoreSection::Launchers
            || (self.section == StoreSection::Platforms
                && self.store_platform.and_then(|i| PLATFORMS.get(i)).is_some_and(|p| p.key == LAUNCHER_CARD))
    }

    pub fn can_filter(&self) -> bool {
        !matches!(self.section, StoreSection::Featured | StoreSection::Updates)
            && !self.on_platform_picker()
            && !self.on_launcher_card()
    }

    /// Kind scope shown in Store's `X` filter drawer.
    pub fn effective_filter_kind(&self) -> StoreKind {
        match self.section {
            StoreSection::Games => StoreKind::Game,
            StoreSection::Apps => StoreKind::App,
            StoreSection::Services => StoreKind::Service,
            _ => self.store_kind,
        }
    }

    pub fn active_browse_key(&self) -> Option<BrowseKey> {
        if self.section == StoreSection::Updates || self.on_platform_picker() {
            return None;
        }
        let platform = if self.section == StoreSection::Platforms {
            self.store_platform.and_then(|i| PLATFORMS.get(i)).map(|p| p.key)
        } else {
            None
        };
        Some(BrowseKey { section: self.section, platform, kind: self.store_kind, tags_mask: self.store_tags })
    }

    /// Horizontal Hero banner is retired; curated `hero = true` items live in `StoreSection::Featured`.
    pub fn hero_items(&self) -> &[Summary] {
        if self.section == StoreSection::Featured {
            return &self.hero_ranked;
        }
        if !self.section.has_hero() || self.store_kind != StoreKind::All || self.store_tags != 0 {
            return &[];
        }
        let custom = match self.section {
            StoreSection::Downloads => self.hero_downloads.as_slice(),
            _ => &[],
        };
        if !custom.is_empty() {
            return custom;
        }
        let items = self.browse_items();
        &items[..items.len().min(3)]
    }

    pub fn browse_shows_hero(&self, _item_count: usize) -> bool {
        self.section.has_hero() && !self.hero_items().is_empty()
    }

    pub fn browse_status(&self) -> CatalogStatus<'_> {
        if self.section == StoreSection::Updates {
            if self.app_update_cards.is_empty() {
                if self.checking {
                    return CatalogStatus::Loading;
                }
                if let Some(error) = &self.update_error {
                    return CatalogStatus::Failed(error);
                }
            }
            return CatalogStatus::Ready { offline_fallback: self.update_error.is_some() };
        }
        if self.section == StoreSection::Featured && !self.featured_shelf.is_empty() {
            return CatalogStatus::Ready { offline_fallback: false };
        }
        let Some(key) = self.active_browse_key() else {
            return CatalogStatus::Ready { offline_fallback: false };
        };
        if Self::is_contradictory(key) {
            return CatalogStatus::Ready { offline_fallback: false };
        }
        match self.browse_cache.get(&key).map(|e| &e.state) {
            Some(Load::Ready(_)) => CatalogStatus::Ready { offline_fallback: false },
            Some(Load::Failed(err)) => CatalogStatus::Failed(err),
            _ => CatalogStatus::Loading,
        }
    }

    pub fn browse_items(&self) -> &[Summary] {
        if self.section == StoreSection::Updates {
            return &self.app_update_cards;
        }
        if self.section == StoreSection::Featured {
            return &self.featured_shelf;
        }
        let Some(key) = self.active_browse_key() else { return &[] };
        if Self::is_contradictory(key) {
            return &[];
        }
        match self.browse_cache.get(&key).map(|e| &e.state) {
            Some(Load::Ready(items)) => items.as_slice(),
            _ => &[],
        }
    }

    pub fn browse_loading_more(&self) -> bool {
        self.active_browse_key()
            .and_then(|k| self.browse_cache.get(&k))
            .is_some_and(|e| e.loading_more)
    }

    #[cfg(test)]
    pub(crate) fn disable_network_for_test(&mut self) {
        self.network_disabled = true;
        let (tx, work) = mpsc::channel();
        self.work_ready = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (art_tx, art_rx) = mpsc::channel();
        self.art_ready = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        self.send = WorkSender {
            tx,
            ready: Arc::clone(&self.work_ready),
            art_tx,
            art_ready: Arc::clone(&self.art_ready),
        };
        self.work = work;
        self.art_rx = art_rx;
    }

    #[cfg(test)]
    pub(crate) fn set_browse_ready_for_test(&mut self, items: Vec<Summary>) {
        let key = BrowseKey {
            section: StoreSection::All,
            platform: None,
            kind: StoreKind::All,
            tags_mask: 0,
        };
        self.browse_cache.insert(
            key,
            BrowseEntry {
                state: Load::Ready(items),
                next_cursors: Vec::new(),
                loading_more: false,
                drain_pages: 0,
                fetched_at: self.clock,
                more_retry_after: 0.0,
            },
        );
    }

    #[cfg(test)]
    pub(crate) fn set_browse_failed_for_test(&mut self, err: Error) {
        let key = BrowseKey {
            section: StoreSection::All,
            platform: None,
            kind: StoreKind::All,
            tags_mask: 0,
        };
        self.browse_cache.insert(
            key,
            BrowseEntry {
                state: Load::Failed(err),
                next_cursors: Vec::new(),
                loading_more: false,
                drain_pages: 0,
                fetched_at: self.clock,
                more_retry_after: 0.0,
            },
        );
    }

    #[cfg(test)]
    pub fn seed_browse_for_test(&mut self, items: Vec<Summary>) {
        self.browsing = true;
        if let Some(key) = self.active_browse_key() {
            self.browse_cache.insert(
                key,
                BrowseEntry {
                    state: Load::Ready(items),
                    next_cursors: Vec::new(),
                    loading_more: false,
                    drain_pages: 0,
                    fetched_at: 1.0,
                    more_retry_after: 0.0,
                },
            );
            self.browse_rev += 1;
            if key.section == StoreSection::Featured {
                self.rebuild_featured_shelf();
            }
        }
    }

    #[cfg(test)]
    pub fn fail_browse_for_test(&mut self, error: Error) {
        self.browsing = true;
        if let Some(key) = self.active_browse_key() {
            self.browse_cache.insert(
                key,
                BrowseEntry {
                    state: Load::Failed(error),
                    next_cursors: Vec::new(),
                    loading_more: false,
                    drain_pages: 0,
                    fetched_at: 1.0,
                    more_retry_after: 0.0,
                },
            );
            self.browse_rev += 1;
        }
    }

    #[cfg(test)]
    pub fn queue_browse_page_for_test(&mut self, gizlets: Vec<Summary>, targets: usize) {
        let key = self.active_browse_key().unwrap();
        let entry = self.browse_cache.get_mut(&key).unwrap();
        entry.loading_more = true;
        entry.next_cursors = vec![Some("next".into()); targets];
        self.send.send(Done::Browse {
            seq: self.catalog_seq,
            key,
            append: true,
            result: Ok(store::CatalogPage { gizlets, next_cursors: vec![None; targets] }),
        }).unwrap();
    }

    #[cfg(test)]
    pub fn visible_art_urls_for_test(&self) -> Vec<String> {
        self.visible_art_urls()
    }

    #[cfg(test)]
    pub fn set_offline_api_for_test(&mut self) {
        self.store = Store::with_api(&Library::new(self.prefix.clone()), "http://127.0.0.1:9");
    }

    #[cfg(test)]
    pub fn finish_resolve_for_test(&mut self, result: Result<String, Error>) {
        // Advance `links` and `resolving` to a fresh sequence number so any background
        // resolve spawned by `resolve()` is ignored as stale and cannot race this test.
        assert!(self.resolving.is_some(), "expected an active resolve request");
        self.links += 1;
        let seq = self.links;
        self.resolving = Some(seq);
        self.send.send(Done::Resolved(seq, result)).unwrap();
    }

    pub fn browse_cell_count(&self) -> usize {
        if self.section == StoreSection::Updates {
            return self.app_update_cards.len() + usize::from(!self.app_update_cards.is_empty());
        }
        let n = self.browse_items().len();
        n + usize::from(self.browse_shows_hero(n)) + usize::from(self.browse_retry_below_hero().is_some())
    }

    /// A failed grid still needs a focusable retry action below the independently loaded banner.
    pub fn browse_retry_below_hero(&self) -> Option<&Error> {
        match self.browse_status() {
            CatalogStatus::Failed(err) if self.section.has_hero() && !self.hero_items().is_empty() => Some(err),
            _ => None,
        }
    }

    pub fn browse_focused_summary(&self) -> Option<&Summary> {
        if self.on_platform_picker() {
            return None;
        }
        if self.section == StoreSection::Updates {
            return self.store_sel.checked_sub(1).and_then(|i| self.app_update_cards.get(i));
        }
        let items = self.browse_items();
        if self.browse_shows_hero(items.len()) {
            let hero = self.hero_items();
            if self.store_sel == 0 {
                return hero.get(self.carousel.min(hero.len() - 1));
            }
            items.get(self.store_sel - 1)
        } else {
            items.get(self.store_sel)
        }
    }

    pub fn browse_update_all_focused(&self) -> bool {
        self.section == StoreSection::Updates && !self.app_update_cards.is_empty() && self.store_sel == 0
    }

    pub fn clamp_browse_sel(&mut self) {
        if matches!(self.browse_status(), CatalogStatus::Loading) {
            return;
        }
        let count = self.browse_cell_count();
        self.store_sel = self.store_sel.min(count.saturating_sub(1));
        let hero_len = self.hero_items().len();
        self.carousel = self.carousel.min(hero_len.saturating_sub(1));
    }

    pub fn select_section(&mut self, section: StoreSection, force_picker: bool) {
        if section == StoreSection::Platforms {
            if force_picker || self.section != StoreSection::Platforms || self.store_platform.is_some() {
                self.section = StoreSection::Platforms;
                self.store_platform = None;
                self.store_kind = StoreKind::All;
                self.store_tags = 0;
                self.store_sel = 0;
                self.ensure_platform_counts(false);
                self.want_shown();
            }
            return;
        }
        if self.section != section {
            self.store_kind = StoreKind::All;
            self.store_tags = 0;
            self.manual_refresh = None;
        }
        self.section = section;
        self.store_platform = None;
        self.store_sel = 0;
        self.carousel = 0;
        self.carousel_prev = None;
        self.carousel_t = 1.0;
        self.carousel_at = self.clock;
        if section == StoreSection::Updates {
            self.check_updates();
        } else {
            self.ensure_browse(false);
        }
        self.want_shown();
    }

    pub fn select_platform(&mut self, idx: Option<usize>) {
        self.section = StoreSection::Platforms;
        self.store_platform = idx.map(|i| i.min(PLATFORMS.len().saturating_sub(1)));
        if let Some(i) = self.store_platform {
            self.plat_sel = i;
        }
        self.bar_focused = false;
        self.store_kind = StoreKind::All;
        self.store_tags = 0;
        self.store_sel = 0;
        if self.store_platform.is_some() {
            self.ensure_browse(false);
        } else {
            self.ensure_platform_counts(false);
        }
        self.want_shown();
    }

    pub fn set_store_kind(&mut self, kind: StoreKind) {
        self.store_kind = kind;
        self.store_tags &= kind.tag_mask();
        self.store_sel = 0;
        self.ensure_browse(false);
        self.want_shown();
    }

    pub fn step_primary_section(&mut self, delta: i32) {
        let cur = StoreSection::PRIMARY
            .iter()
            .position(|&s| s == self.section)
            .unwrap_or(0) as i32;
        let next = (cur + delta).rem_euclid(StoreSection::PRIMARY.len() as i32) as usize;
        self.select_section(StoreSection::PRIMARY[next], false);
    }

    pub fn toggle_store_tag(&mut self, bit: u32) {
        self.store_tags ^= bit;
        self.store_sel = 0;
        self.ensure_browse(false);
        self.want_shown();
    }

    pub fn reset_store_filter(&mut self) {
        self.store_kind = StoreKind::All;
        self.store_tags = 0;
        self.store_sel = 0;
        self.ensure_browse(false);
        self.want_shown();
    }

    pub fn step_carousel(&mut self, dir: i32, now: f64) -> bool {
        let n = self.hero_items().len();
        if n <= 1 {
            return false;
        }
        let next = (self.carousel as i32 + dir).rem_euclid(n as i32) as usize;
        if next != self.carousel {
            self.carousel_prev = Some(self.carousel);
            self.carousel = next;
            self.carousel_t = 0.0;
            self.carousel_at = now;
            self.want_shown();
            true
        } else {
            false
        }
    }

    /// Only report a total when all pages have been received.
    pub fn all_game_count(&self) -> Option<usize> {
        self.browse_cache.iter().filter_map(|(key, entry)| {
            if !key.section.is_list() || key.kind != StoreKind::All || key.tags_mask != 0
                || entry.next_cursors.iter().any(Option::is_some) {
                return None;
            }
            entry.state.ready().map(Vec::len)
        }).max()
    }

    fn is_contradictory(key: BrowseKey) -> bool {
        match key.platform {
            Some("service") => matches!(key.kind, StoreKind::Game | StoreKind::App),
            // Launchers are apps (`category = "app"`), never games or services.
            Some(LAUNCHER_CARD) => matches!(key.kind, StoreKind::Game | StoreKind::Service),
            Some(_) => key.kind == StoreKind::Service,
            None => false,
        }
    }

    fn query_for(key: BrowseKey) -> store::CatalogQuery {
        let tags_from_mask = |mask: u32| -> Vec<String> {
            CANONICAL_TAGS
                .iter()
                .enumerate()
                .filter(|(i, _)| mask & (1u32 << *i) != 0)
                .map(|(_, d)| d.id.to_string())
                .collect()
        };
        match key.section {
            StoreSection::Featured => store::CatalogQuery {
                awesome: Some(true),
                hero: None,
                kind: None,
                category: None,
                platform: None,
                sort: store::CatalogSort::Default,
                tags: Vec::new(),
                limit: 50,
            },
            StoreSection::Games => store::CatalogQuery {
                awesome: Some(true),
                hero: None,
                kind: Some("app".into()),
                category: Some("game".into()),
                platform: None,
                sort: store::CatalogSort::Default,
                tags: tags_from_mask(key.tags_mask & StoreKind::Game.tag_mask()),
                limit: 100,
            },
            StoreSection::Apps => {
                let mut tags = tags_from_mask(key.tags_mask & StoreKind::App.tag_mask());
                tags.retain(|t| t != LAUNCHER_CARD);
                store::CatalogQuery {
                    awesome: Some(true),
                    hero: None,
                    kind: Some("app".into()),
                    category: Some("app".into()),
                    platform: None,
                    sort: store::CatalogSort::Default,
                    tags,
                    limit: 100,
                }
            }
            StoreSection::Services => store::CatalogQuery {
                awesome: Some(true),
                hero: None,
                kind: Some("service".into()),
                category: None,
                platform: None,
                sort: store::CatalogSort::Default,
                tags: tags_from_mask(key.tags_mask & StoreKind::Service.tag_mask()),
                limit: 100,
            },
            StoreSection::Launchers => store::CatalogQuery {
                awesome: Some(true),
                hero: None,
                kind: Some("app".into()),
                category: Some("app".into()),
                platform: None,
                sort: store::CatalogSort::Default,
                tags: vec![LAUNCHER_CARD.to_string()],
                limit: 100,
            },
            _ => {
                let is_service_plat = key.platform == Some("service");
                let is_launcher_plat = key.platform == Some(LAUNCHER_CARD);
                let (kind, category) = if is_launcher_plat {
                    (Some("app".into()), Some("app".into()))
                } else if is_service_plat || key.kind == StoreKind::Service {
                    (Some("service".into()), None)
                } else {
                    match key.kind {
                        StoreKind::All if key.section.is_list() => (None, None),
                        StoreKind::All | StoreKind::Game => (Some("app".into()), Some("game".into())),
                        StoreKind::App => (Some("app".into()), Some("app".into())),
                        StoreKind::Service => (Some("service".into()), None),
                    }
                };
                let platform = if is_service_plat || is_launcher_plat { None } else { key.platform.map(str::to_string) };
                let sort = match key.section {
                    StoreSection::Platforms | StoreSection::All => store::CatalogSort::Default,
                    StoreSection::Fame => store::CatalogSort::Fame,
                    StoreSection::Downloads => store::CatalogSort::Downloads,
                    StoreSection::Newest => store::CatalogSort::Newest,
                    StoreSection::Updated => store::CatalogSort::Updated,
                    _ => store::CatalogSort::Fame,
                };
                let tags: Vec<String> = if is_launcher_plat {
                    vec![LAUNCHER_CARD.to_string()]
                } else {
                    tags_from_mask(key.tags_mask)
                };
                store::CatalogQuery {
                    awesome: is_launcher_plat.then_some(true),
                    hero: None,
                    kind,
                    category,
                    platform,
                    sort,
                    tags,
                    limit: if key.section.is_list() { 100 } else { 24 },
                }
            }
        }
    }

    /// Fill short grids after filtering. The dense list also warms its offline search index.
    fn prefetch_browse_pages(&mut self, key: BrowseKey) {
        if self.active_browse_key() != Some(key) || self.browse_in_flight.contains(&key) {
            return;
        }
        let Some(entry) = self.browse_cache.get_mut(&key) else { return };
        let Load::Ready(items) = &entry.state else { return };
        let goal = if key.section.is_list() { 1000 } else { 12 };
        if items.len() >= goal
            || entry.drain_pages >= 20
            || entry.loading_more
            || self.clock < entry.more_retry_after
            || !entry.next_cursors.iter().any(|c| c.as_deref().is_some_and(|s| !s.is_empty()))
        {
            return;
        }
        entry.drain_pages = entry.drain_pages.saturating_add(1);
        entry.loading_more = true;
        let cursors = entry.next_cursors.clone();
        self.browse_in_flight.insert(key);
        let seq = self.catalog_seq;
        let query = Self::query_for(key);
        self.spawn(move |store| Done::Browse {
            seq,
            key,
            append: true,
            result: store.list_gizlets(&query, Some(&cursors)),
        });
    }

    fn hero_query() -> store::CatalogQuery {
        store::CatalogQuery {
            awesome: None,
            hero: Some(true),
            kind: None,
            category: None,
            platform: None,
            sort: store::CatalogSort::Default,
            tags: Vec::new(),
            limit: 50,
        }
    }

    /// Only a complete set of compatible hero cards may replace the last good disk cache.
    fn load_hero_pages(
        mut fetch: impl FnMut(Option<&[Option<String>]>) -> Result<store::CatalogPage, Error>,
    ) -> Result<store::CatalogPage, Error> {
        let mut page = fetch(None)?;
        let mut visited = HashSet::new();
        while page.has_more() {
            if !visited.insert(page.next_cursors.clone()) {
                return Err(Error::Other("repeated hero catalog cursor".into()));
            }
            let next = fetch(Some(&page.next_cursors))?;
            page.gizlets.extend(next.gizlets);
            page.next_cursors = next.next_cursors;
        }
        Ok(page)
    }

    fn rebuild_featured_shelf(&mut self) {
        const FEATURED_MIN_FILL: usize = 8;
        let mut out: Vec<Summary> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for g in &self.hero_ranked {
            if !Self::is_store_hidden_summary(g) && seen.insert(g.repo.to_ascii_lowercase()) {
                out.push(g.clone());
            }
        }
        if out.len() < FEATURED_MIN_FILL {
            let key = BrowseKey {
                section: StoreSection::Featured,
                platform: None,
                kind: StoreKind::All,
                tags_mask: 0,
            };
            if let Some(Load::Ready(items)) = self.browse_cache.get(&key).map(|e| &e.state) {
                for g in items {
                    if out.len() >= FEATURED_MIN_FILL {
                        break;
                    }
                    if !Self::is_store_hidden_summary(g) && seen.insert(g.repo.to_ascii_lowercase()) {
                        out.push(g.clone());
                    }
                }
            }
        }
        self.featured_shelf = out;
    }

    fn set_hero_items(&mut self, items: Vec<Summary>) {
        let mut seen: HashSet<String> = HashSet::new();
        let clean: Vec<Summary> = items
            .into_iter()
            .filter(|g| {
                g.hero
                    && Self::is_gizlet_summary(g)
                    && !Self::is_store_hidden_summary(g)
                    && seen.insert(g.repo.to_ascii_lowercase())
            })
            .collect();
        let mut by_downloads = clean.clone();
        by_downloads.sort_by(|a, b| {
            b.downloads.cmp(&a.downloads).then_with(|| b.fame.cmp(&a.fame)).then_with(|| a.repo.cmp(&b.repo))
        });
        self.hero_ranked = clean;
        self.hero_downloads = by_downloads;
        self.rebuild_featured_shelf();
        if self.section == StoreSection::Featured || self.section.has_hero() {
            self.clamp_browse_sel();
            if self.browsing && !self.external_art {
                self.want_shown();
            }
        }
    }

    /// Whether a Store catalog item is excluded from Store browsing/search/lists
    /// (apps requiring user-supplied local assets, which live in `我的 ROM`).
    fn is_store_hidden_summary(g: &Summary) -> bool {
        g.requires_local_assets
    }

    /// Whether an installed-app update entry is excluded from Store / Home Updates.
    fn is_store_hidden_update(&self, u: &UpdateStatus) -> bool {
        u.requires_local_assets
            || self
                .origins
                .get(&u.id)
                .is_some_and(|o| o.requires_local_assets)
    }

    /// Enforces per-section membership cleanly, keeping local-asset ROM apps
    /// out of Store shelves and `Select` (`All` & sort lists).
    fn filter_gizlets(key: BrowseKey, page: &mut store::CatalogPage) {
        match key.section {
            StoreSection::Featured => {
                page.gizlets.retain(|g| {
                    Self::is_gizlet_summary(g) && !Self::is_store_hidden_summary(g)
                });
            }
            StoreSection::Games => {
                page.gizlets.retain(|g| {
                    g.kind == "app"
                        && g.category.as_deref().is_none_or(|c| c == "game")
                        && !crate::app::launcher_tagged(&g.tags)
                        && !Self::is_store_hidden_summary(g)
                });
            }
            StoreSection::Apps => {
                page.gizlets.retain(|g| {
                    g.kind == "app"
                        && g.category.as_deref() != Some("game")
                        && !crate::app::launcher_tagged(&g.tags)
                        && !Self::is_store_hidden_summary(g)
                });
            }
            StoreSection::Services => {
                page.gizlets.retain(|g| g.kind == "service");
            }
            StoreSection::Launchers => {
                page.gizlets.retain(|g| g.kind == "app" && crate::app::launcher_tagged(&g.tags));
            }
            _ if key.section.is_list() => {
                page.gizlets.retain(|g| !g.is_runtime() && !Self::is_store_hidden_summary(g));
            }
            StoreSection::Platforms
                if key.platform.is_some_and(|p| !matches!(p, "native" | "service" | LAUNCHER_CARD)) =>
            {
                page.gizlets.retain(|g| (g.awesome || g.curated) && !Self::is_store_hidden_summary(g));
            }
            _ => {}
        }
    }

    fn is_gizlet_summary(summary: &Summary) -> bool {
        summary.kind == "app"
            && summary.category.as_deref().is_none_or(|category| category == "game")
            && !summary.requires_local_assets
            && !crate::app::launcher_tagged(&summary.tags)
    }

    pub fn ensure_hero(&mut self, force: bool) {
        if self.hero_pending {
            return;
        }
        if !force && self.clock - self.hero_asked < HOME_FRESH {
            return;
        }
        self.hero_pending = true;
        let seq = self.catalog_seq;
        let had_cached = !self.hero_ranked.is_empty();
        let query = Self::hero_query();
        self.spawn_multi(move |store, send| {
            if !had_cached {
                if let Some(page) = store.load_browse_cache(&query).filter(|p| !p.has_more()) {
                    let _ = send.send(Done::HeroCached { seq, items: page.gizlets });
                }
            }
            let result = Self::load_hero_pages(|cursors| store.list_gizlets(&query, cursors));
            if let Ok(page) = &result {
                store.save_browse_cache(&query, page);
            }
            let _ = send.send(Done::Hero { seq, result: result.map(|p| p.gizlets) });
        });
    }

    pub fn ensure_browse(&mut self, force: bool) {
        let Some(key) = self.active_browse_key() else { return };
        if Self::is_contradictory(key) || self.browse_in_flight.contains(&key) {
            return;
        }
        let fresh = !force
            && self
                .browse_cache
                .get(&key)
                .is_some_and(|e| matches!(e.state, Load::Ready(_)) && self.clock - e.fetched_at < HOME_FRESH);
        let wants_hero = (key.section == StoreSection::Featured || key.section.has_hero())
            && key.kind == StoreKind::All
            && key.tags_mask == 0;
        if fresh {
            if wants_hero {
                self.ensure_hero(false);
            }
            self.prefetch_browse_pages(key);
            return;
        }
        let had_ready = self.browse_cache.get(&key).is_some_and(|e| matches!(e.state, Load::Ready(_)));
        if !had_ready {
            self.browse_cache.insert(
                key,
                BrowseEntry {
                    state: Load::Loading,
                    next_cursors: Vec::new(),
                    loading_more: false,
                    drain_pages: 0,
                    fetched_at: f64::NEG_INFINITY,
                    more_retry_after: f64::NEG_INFINITY,
                },
            );
        }
        self.clamp_browse_sel();
        self.browse_in_flight.insert(key);
        let seq = self.catalog_seq;
        let query = Self::query_for(key);
        let skip_disk_read = self.preload_pending && key.section == StoreSection::Featured;
        if wants_hero {
            self.ensure_hero(force);
        }
        self.spawn_multi(move |store, send| {
            if !had_ready && !skip_disk_read {
                if let Some(page) = store.load_browse_cache(&query) {
                    let _ = send.send(Done::BrowseCached { seq, key, page });
                }
            }
            let result = store.list_gizlets(&query, None);
            let to_save = result.as_ref().ok().cloned();
            let _ = send.send(Done::Browse { seq, key, append: false, result });
            if let Some(page) = to_save {
                store.save_browse_cache(&query, &page);
            }
        });
    }

    pub fn maybe_load_more_browse(&mut self, columns: usize) {
        let Some(key) = self.active_browse_key() else { return };
        if Self::is_contradictory(key) || self.browse_in_flight.contains(&key) {
            return;
        }
        let cols = columns.max(1);
        let has_hero = self.browse_shows_hero(self.browse_items().len());
        let grid_idx = self.store_sel.saturating_sub(usize::from(has_hero));
        let focus_row = grid_idx / cols;
        let should_fetch = self.browse_cache.get(&key).is_some_and(|entry| {
            let Load::Ready(items) = &entry.state else { return false };
            if entry.loading_more
                || self.clock < entry.more_retry_after
                || !entry.next_cursors.iter().any(|c| c.as_deref().is_some_and(|s| !s.is_empty()))
            {
                return false;
            }
            let total_rows = items.len().div_ceil(cols);
            focus_row + 2 >= total_rows
        });
        if should_fetch {
            self.load_more_browse_key(key);
        }
    }

    fn load_more_browse_key(&mut self, key: BrowseKey) {
        if Self::is_contradictory(key) || self.browse_in_flight.contains(&key) {
            return;
        }
        let Some(entry) = self.browse_cache.get_mut(&key) else { return };
        if entry.loading_more
            || self.clock < entry.more_retry_after
            || !entry.next_cursors.iter().any(|c| c.as_deref().is_some_and(|s| !s.is_empty()))
        {
            return;
        }
        entry.loading_more = true;
        let cursors = entry.next_cursors.clone();
        self.browse_in_flight.insert(key);
        let seq = self.catalog_seq;
        let query = Self::query_for(key);
        self.spawn(move |store| Done::Browse {
            seq,
            key,
            append: true,
            result: store.list_gizlets(&query, Some(&cursors)),
        });
    }

    pub fn runtime_catalog_pending(&self) -> bool {
        self.runtime_catalog_pending
    }

    pub fn ensure_platform_counts(&mut self, force: bool) {
        if self.platform_counts_pending {
            return;
        }
        if !force && !self.platform_counts.is_empty() && self.clock - self.platform_counts_asked < HOME_FRESH {
            return;
        }
        self.platform_counts_pending = true;
        self.platform_counts_asked = self.clock;
        let seq = self.catalog_seq;
        self.spawn_multi(move |store, send| {
            let result = store.platform_counts();
            let to_save = result.as_ref().ok().cloned();
            let _ = send.send(Done::PlatformCounts { seq, result });
            if let Some(counts) = to_save {
                store.save_platform_counts_cache(&counts);
            }
        });
    }

    pub fn ensure_runtime_catalog(&mut self, channel: Channel, force: bool) {
        let switched = self.runtime_catalog_channel != channel;
        if switched {
            self.runtime_catalog_channel = channel;
            self.runtime_catalog = match self.runtime_catalog_saved.get(&channel) {
                Some(saved) => Load::Ready(saved.clone()),
                None => Load::Loading,
            };
            self.runtime_catalog_asked = f64::NEG_INFINITY;
            self.runtime_catalog_pending = false;
        }
        if self.runtime_catalog_pending {
            return;
        }
        if !force
            && !switched
            && matches!(self.runtime_catalog, Load::Ready(_))
            && self.clock - self.runtime_catalog_asked < HOME_FRESH
        {
            return;
        }
        self.runtime_catalog_pending = true;
        self.runtime_catalog_asked = self.clock;
        if !matches!(self.runtime_catalog, Load::Ready(_)) {
            self.runtime_catalog = Load::Loading;
        }
        let seq = self.catalog_seq;
        self.spawn_multi(move |store, send| {
            let result = store.runtimes(channel);
            let to_save = result.as_ref().ok().cloned();
            let _ = send.send(Done::RuntimeCatalog { seq, channel, result });
            if let Some(list) = to_save {
                store.save_runtimes_cache(channel, &list);
            }
        });
    }

    /// True while at least one `store_jobs::Remote::submit` call has not yet been acknowledged.
    pub fn has_pending_submissions(&self) -> bool {
        !self.pending_submissions.is_empty()
    }

    fn submit(&mut self, requests: Vec<Request>) -> Result<usize, Error> {
        self.submit_with_confirm(requests, None).map(|(count, _)| count)
    }

    fn submit_with_confirm(
        &mut self,
        requests: Vec<Request>,
        confirm: Option<(PathBuf, String)>,
    ) -> Result<(usize, bool), Error> {
        if requests.is_empty() {
            let _ = confirm;
            return Ok((0, false));
        }
        let result = self.jobs.submit(requests, self.job.as_ref(), &self.queue);
        self.next_job_poll = Some(Instant::now());
        let accepted = result?;
        let count = accepted.len();
        let mut icon_urls = Vec::new();
        #[allow(unused_mut)]
        let mut async_pending = false;
        #[cfg(all(feature = "gizlet-os", target_os = "linux"))]
        if count != 0 && matches!(&self.jobs, Jobs::Remote(_)) {
            self.pending_submissions.push_back(accepted.clone());
            self.confirm_submissions.push_back(confirm);
            async_pending = true;
        }
        #[cfg(not(all(feature = "gizlet-os", target_os = "linux")))]
        let _ = confirm;
        for job in &accepted {
            if Self::is_download_job(job) {
                if let Some(summary) = self.summary_for_job(job).cloned() {
                    if let Some(url) = summary.device_icon_url.clone() {
                        icon_urls.push(url);
                    }
                    self.job_summaries.insert(job.id.clone(), summary);
                }
            }
        }
        self.queue.extend(accepted);
        for url in icon_urls {
            self.want(&url);
        }
        Ok((count, async_pending))
    }

    /// The update offered for the installed gizlet `id`, if any.
    pub fn update_for(&self, id: &str) -> Option<&UpdateStatus> {
        self.updates.iter().find(|u| u.id == id && u.has_update())
    }

    /// The lowest version that runs without root, when the installed gizlet `id` at `installed`
    /// is below it: a gizlet from the Store whose last update check named one.
    pub fn below_minimum(&self, id: &str, installed: &str) -> Option<&str> {
        let minimum = self.minimums.get(id)?;
        let from_there = self.origins.get(id).is_some_and(|origin| origin.repo.eq_ignore_ascii_case(&minimum.repo));
        (from_there && store::needs_update(installed, Some(&minimum.version))).then_some(minimum.version.as_str())
    }

    /// Queues the updates of the gizlets `ids` that have one; how many were queued, and the IDs
    /// that have no update yet.
    pub fn upgrade_ids(&mut self, ids: &[&str], lang: &str) -> (Result<usize, Error>, Vec<String>) {
        let (with, without): (Vec<&str>, Vec<&str>) = ids.iter().copied().partition(|id| self.update_for(id).is_some());
        let requests = with.iter().filter_map(|id| self.update_for(id)).map(|update| upgrade_request(update, update.name_for(lang))).collect();
        (self.submit(requests), without.into_iter().map(str::to_owned).collect())
    }

    /// Installs what an app asked for and the person accepted, `request`, left in `file`: its
    /// package ID and kind are asked for first, as only apps are installed this way.
    pub fn install_requested(&mut self, file: PathBuf, request: &InstallRequest, channel: Option<Channel>) {
        let (link, version, name) = (request.target_key.clone(), request.version.clone(), request.target_name.clone());
        self.spawn(move |store| Done::Requested { file, name, result: store.offer_requested(&link, &version, channel) });
    }

    /// Submits a pre-resolved host-proxy `store.install` app batch after user confirmation.
    /// Returns `Ok(true)` when queued synchronously (caller may forget `file` now) or `Ok(false)`
    /// when submitted asynchronously to `gizlet-store-jobs` (cleared on `Note::RequestQueued` / `RequestFailed`).
    pub fn install_requested_batch(
        &mut self,
        file: PathBuf,
        name: String,
        items: Vec<gizlet_session::confirm::InstallItem>,
    ) -> Result<bool, Error> {
        let requests: Vec<Request> = items
            .into_iter()
            .map(|item| Request {
                repo: item.repo,
                id: item.id,
                name: item.name,
                operation: Operation::Install(Kind::App),
                channel: item.channel.as_deref().and_then(Channel::parse),
            })
            .collect();
        let (_, async_pending) = self.submit_with_confirm(requests, Some((file, name)))?;
        Ok(!async_pending)
    }
}

pub fn other_channel(channel: Channel) -> Channel {
    match channel {
        Channel::Stable => Channel::Dev,
        Channel::Dev => Channel::Stable,
    }
}

fn upgrade_request(update: &UpdateStatus, name: &str) -> Request {
    Request { repo: update.repo.clone(), id: update.id.clone(), name: name.into(), operation: Operation::Upgrade(Box::new(update.clone())), channel: None }
}

/// An update as a card on the home page (direct struct build, zero JSON round-trip).
fn update_card(update: &UpdateStatus) -> Summary {
    Summary {
        repo: update.repo.clone(),
        id: update.id.clone(),
        name: update.name.clone().unwrap_or_else(|| update.id.clone()),
        names: update.names.clone(),
        description: None,
        descriptions: BTreeMap::new(),
        kind: update.kind.clone().unwrap_or_else(|| "app".into()),
        category: update.category.clone(),
        tags: Vec::new(),
        color: update.color.clone(),
        license: None,
        device_icon_url: update.device_icon_url.clone(),
        device_cover_url: None,
        version: update.version.clone(),
        created_at: None,
        updated_at: None,
        downloads: 0,
        marks: Vec::new(),
        awesome: false,
        curated: false,
        hero: false,
        rating: Default::default(),
        likes: 0,
        comments: 0,
        fame: 0,
        share_url: None,
        visibility: "listed".into(),
        channels: None,
        capabilities: None,
        platform: update.platform.clone(),
        requires_local_assets: update.requires_local_assets,
        permissions: Vec::new(),
    }
}

/// Featured: the deduplicated featured list in `default` rank order.
fn featured_cards(home: &[Summary]) -> Vec<Summary> {
    distinct(home.iter().filter(|g| !g.is_runtime()))
}

/// Offline / initial-seed slice of cached home items for a category, deduplicated and
/// ranked in unified `default` order so offline fallback matches the live `/v1/gizlets` ordering.
fn category_cards(home: &[Summary], kind: RowKind) -> Vec<Summary> {
    let mut out = distinct(home.iter().filter(|g| !g.is_runtime() && RowKind::of(g) == kind));
    store::sort_by_default(&mut out);
    out
}

/// Offline / initial-seed slice of `home` for one `(Games | Apps, PlatformFilter)`.
fn category_cards_for_platform(home: &[Summary], kind: RowKind, platform: PlatformFilter) -> Vec<Summary> {
    let all = category_cards(home, kind);
    if platform == PlatformFilter::All {
        return all;
    }
    all.into_iter().filter(|g| platform.matches(g.platform.as_deref())).collect()
}

fn distinct<'a>(gizlets: impl Iterator<Item = &'a Summary>) -> Vec<Summary> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<Summary> = Vec::new();
    for g in gizlets {
        if seen.insert(g.repo.to_ascii_lowercase()) {
            out.push(g.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(repo: &str) -> Summary {
        serde_json::from_value(serde_json::json!({ "repo": repo, "id": format!("dev.{repo}"), "name": repo })).unwrap()
    }

    fn front() -> Storefront {
        let dir = std::env::temp_dir().join(format!("gizlet-storefront-{}", std::process::id()));
        // Nothing listens there: the pages' requests fail without reaching gizlet.io.
        let library = Library::new(dir.clone());
        let store = Store::with_api(&library, "http://127.0.0.1:9");
        Storefront::with_store(&library, store.clone(), dir.clone(), Jobs::Local(Queue::new(dir, Some(store))))
    }

    #[test]
    fn an_accepted_request_installs_apps_only() {
        let mut s = front();
        let offer = |id: &str, kind: &str| -> store::Offer {
            serde_json::from_value(serde_json::json!({
                "repo": format!("github.com/gizlet/{id}"), "repository_id": 7, "id": format!("io.gizlet.{id}"), "name": id, "kind": kind,
                "category": null, "version": "1.20.0", "tag": "v1.20.0",
                "package": { "file": "x.gzl", "target": "aarch64-unknown-linux-gnu", "tier": "lite", "size": 1, "sha256": "1".repeat(64), "url": "http://127.0.0.1:9/x.gzl" },
            })).unwrap()
        };
        let file = |n: u32| PathBuf::from(format!("/run/gizlet/confirm/{n}.json"));
        let send = |s: &Storefront, done: Done| s.send.send(done).unwrap();
        send(&s, Done::Requested { file: file(1), name: "RetroArch".into(), result: Ok((offer("retroarch", "app"), Channel::Stable)) });
        send(&s, Done::Requested { file: file(2), name: "Tailscale".into(), result: Ok((offer("tailscale", "service"), Channel::Stable)) });
        send(&s, Done::Requested { file: file(3), name: "PPSSPP".into(), result: Err(Error::Offline) });
        let (notes, _) = s.poll();
        assert!(matches!(&notes[..3], [
            Note::RequestQueued { file: a, name },
            Note::RequestRefused { file: b, .. },
            Note::RequestFailed { file: c, error: Error::Offline },
        ] if *a == file(1) && name == "RetroArch" && *b == file(2) && *c == file(3)), "{}", notes.len());
        // Queued as the Store installs an app from its page (here its download fails at once, as
        // nothing listens); the service is not.
        let failed = notes[3..]
            .iter()
            .any(|note| matches!(note, Note::Failed(_) | Note::JobFailed { .. }));
        assert!(s.job_for_id("io.gizlet.retroarch").is_some() || failed);
        assert!(s.job_for_id("io.gizlet.tailscale").is_none());
    }

    #[test]
    fn a_site_change_discards_catalog_results_and_keeps_the_download_queue() {
        let mut store = front();
        let old = vec![card("old")];
        store.home = Load::Ready(old.clone());
        store.rebuild();
        store.home_pending = true;
        store.queue.push(Job {
            id: "dev.fixture.app".into(),
            repo: "github.com/fixture/app".into(),
            name: "App".into(),
            progress: None,
            can_cancel: true,
            cancelling: false,
            removing: false,
            switching: None,
            kind: Some(Kind::App),
            unpacking: false,
        });
        let stale_sender = store.send.clone();
        stale_sender.send(Done::Home(Ok(old.clone()))).unwrap();
        store.site_changed(None);
        assert!(stale_sender.send(Done::Home(Ok(old))).is_err());
        assert!(matches!(store.home, Load::Loading));
        assert!(store.rows.is_empty());
        assert!(!store.home_pending);
        assert_eq!(store.queue[0].id, "dev.fixture.app");
    }

    #[test]
    fn a_tab_asked_for_before_the_lists_are_read_shows_once_they_are() {
        let mut s = front();
        assert!(s.rows.is_empty());
        s.show_tab(RowKind::Updates);
        s.home = Load::Ready(serde_json::from_value(serde_json::json!([{ "repo": "h", "id": "dev.h", "name": "H", "category": "game" }])).unwrap());
        s.rebuild();
        assert_eq!(s.shown().unwrap().kind, RowKind::Updates, "Updates, not Featured, once the lists arrive");
        assert_eq!(s.wanted_tab, None);
        // Where the person goes after that stays, through the next rebuild.
        s.move_home(Action::L, STORE_COLUMNS);
        s.rebuild();
        assert_eq!(s.shown().unwrap().kind, RowKind::Services);
        // Asked for with the lists read: at once.
        s.show_tab(RowKind::Updates);
        assert_eq!(s.shown().unwrap().kind, RowKind::Updates);
        // The site changes, as the Launcher finds its own just after it opened the Store: the
        // lists go and come back from the new site, on the same tab.
        let home = s.home.clone();
        s.site_changed(None);
        assert!(s.rows.is_empty());
        assert_eq!(s.wanted_tab, Some(RowKind::Updates));
        s.home = home;
        s.rebuild();
        assert_eq!(s.shown().unwrap().kind, RowKind::Updates, "not Featured after the change of site");
        s.show_tab(RowKind::Featured);
        assert_eq!(s.tab, 0);
    }

    #[test]
    fn the_tabs_are_fixed_and_filled_from_the_sections_and_categories() {
        let mut s = front();
        s.home = Load::Ready(serde_json::from_value(serde_json::json!([
            { "repo": "h", "id": "dev.h", "name": "H", "category": "game" },
            { "repo": "t", "id": "dev.t", "name": "T", "kind": "service" },
            { "repo": "b", "id": "dev.b", "name": "B", "category": "game" },
            { "repo": "a", "id": "dev.a", "name": "A" },
            { "repo": "l", "id": "dev.l", "name": "L", "category": "learning" }
        ])).unwrap());
        s.rebuild();
        let repos = |s: &Storefront, kind: RowKind| s.rows.iter().find(|r| r.kind == kind).unwrap().cards.iter().map(|g| g.repo.clone()).collect::<Vec<_>>();
        assert_eq!(s.rows.iter().map(|r| r.kind).collect::<Vec<_>>(), RowKind::ALL);
        assert_eq!(repos(&s, RowKind::Featured), ["h", "t", "b", "a", "l"]);
        assert_eq!(repos(&s, RowKind::Games), ["b", "h"]);
        assert_eq!(repos(&s, RowKind::Apps), ["a", "l"]);
        assert_eq!(repos(&s, RowKind::Services), ["t"]);
        assert_eq!(s.rows.last().unwrap().slots(), 0, "Updates shows without any update");
        assert_eq!((s.tab, s.focused().unwrap().repo.as_str()), (0, "h"));
        // Featured is one row: Down goes nowhere, Right goes to the next card.
        s.move_home(Action::Down, STORE_COLUMNS);
        s.move_home(Action::Right, STORE_COLUMNS);
        assert_eq!(s.focused().unwrap().repo, "t");
        s.move_home(Action::R, STORE_COLUMNS);
        s.move_home(Action::Right, STORE_COLUMNS);
        assert_eq!((s.tab, s.focused().unwrap().repo.as_str()), (1, "h"));
        // An update arrives: Updates gets it after "Update all", and focus stays.
        s.updates = vec![serde_json::from_value(serde_json::json!({
            "repo": "a", "id": "dev.a", "installed": "1.0.0", "status": "update", "version": "1.1.0",
            "package": { "file": "a.gzl", "target": "t", "tier": "lite", "size": 1, "sha256": null, "url": null },
        })).unwrap()];
        s.rebuild();
        assert_eq!(s.rows.last().unwrap().slots(), 2);
        assert_eq!((s.tab, s.focused().unwrap().repo.as_str()), (1, "h"));
        for _ in 0..6 {
            s.move_home(Action::R, STORE_COLUMNS);
        }
        assert_eq!(s.tab, RowKind::ALL.len() - 1, "R stops at the last tab");
        assert!(s.update_all_focused());
        s.move_home(Action::L, STORE_COLUMNS);
        s.move_home(Action::L, STORE_COLUMNS);
        s.move_home(Action::L, STORE_COLUMNS);
        assert_eq!((s.tab, s.focused().unwrap().repo.as_str()), (1, "h"), "each tab keeps its focus");
    }

    #[test]
    fn a_category_shows_every_gizlet_in_a_grid() {
        let mut s = front();
        let count = STORE_COLUMNS * 2 + 2;
        let mut gizlets: Vec<_> = (0..count).map(|i| serde_json::json!({ "repo": format!("g{i}"), "id": format!("dev.g{i}"), "name": format!("G{i}") })).collect();
        gizlets.insert(0, serde_json::json!({ "repo": "h", "id": "dev.h", "name": "H", "category": "game" }));
        s.home = Load::Ready(serde_json::from_value(serde_json::Value::Array(gizlets)).unwrap());
        s.rebuild();
        s.move_home(Action::R, STORE_COLUMNS);
        s.move_home(Action::R, STORE_COLUMNS);
        assert_eq!(s.shown().unwrap().kind, RowKind::Apps);
        assert_eq!(s.shown().unwrap().slots(), count, "a list is not cut to one row");
        let focused = |s: &Storefront| s.focused().unwrap().repo.clone();
        s.move_home(Action::Right, STORE_COLUMNS);
        s.move_home(Action::Down, STORE_COLUMNS);
        assert_eq!(focused(&s), format!("g{}", 1 + STORE_COLUMNS));
        s.move_home(Action::Down, STORE_COLUMNS);
        assert_eq!(focused(&s), format!("g{}", count - 1), "Down to a shorter last row stops at its end");
        s.move_home(Action::Down, STORE_COLUMNS);
        s.move_home(Action::Right, STORE_COLUMNS);
        assert_eq!(focused(&s), format!("g{}", count - 1));
        s.move_home(Action::Up, STORE_COLUMNS);
        s.move_home(Action::Up, STORE_COLUMNS);
        s.move_home(Action::Up, STORE_COLUMNS);
        assert_eq!(focused(&s), format!("g{}", count - 1 - 2 * STORE_COLUMNS), "Up stops at the first row");
    }

    #[test]
    fn art_that_failed_or_was_evicted_is_asked_for_again() {
        let mut s = front();
        s.art.insert("u/failed".into(), Art::Failed);
        s.art.insert("u/evicted".into(), Art::Ready(PathBuf::from("/nonexistent/gizlet-art.png")));
        s.art.insert("u/loading".into(), Art::Loading);
        for url in ["u/failed", "u/evicted", "u/loading"] {
            s.want(url);
        }
        assert!(s.art.values().all(|a| matches!(a, Art::Loading)));
        assert_eq!(s.art_queue, ["u/failed", "u/evicted"]);
    }

    #[test]
    fn prioritized_art_drops_stale_queue_without_duplication_of_inflight_work() {
        let mut s = front();
        s.want_with_priority("https://gizlet.io/adjacent.png", 2);
        s.want_with_priority("https://gizlet.io/current.png", 0);
        assert_eq!(s.next_art_url().as_deref(), Some("https://gizlet.io/current.png"));

        s.art_running = 1;
        let current = s.art_requests.get_mut("https://gizlet.io/current.png").unwrap();
        current.queued = false;
        current.in_flight = true;
        s.want_shown();
        assert!(s.art_queue.is_empty(), "off-screen queued art is discarded");
        assert!(matches!(s.art.get("https://gizlet.io/current.png"), Some(Art::Loading)), "in-flight art remains coalesced");
        s.want("https://gizlet.io/current.png");
        assert!(s.art_queue.is_empty(), "reopening an in-flight URL does not duplicate it");
    }

    #[test]
    fn finished_art_cannot_be_dispatched_again_from_a_stale_queue_entry() {
        let mut s = front();
        let url = "https://gizlet.io/stale-cover.png";
        s.want(url);
        assert!(s.art_queue.iter().any(|queued| queued == url));
        // One completion, no other work. A stale entry would be dispatched by poll()
        // even on a desktop with spare slots, leaving an active worker behind.
        s.art_running = 1;
        s.send.send(Done::Art(url.into(), Err(Error::Offline))).unwrap();
        s.poll();
        assert!(matches!(s.art.get(url), Some(Art::Failed)));
        assert!(!s.art_queue.iter().any(|queued| queued == url));
        assert_eq!(s.art_running, 0);
        assert!(s.art_requests[url].retry_after.is_some());
    }

    #[test]
    fn failed_art_waits_before_retrying() {
        let mut s = front();
        let url = "https://gizlet.io/retry.png".to_string();
        s.set_clock(10.0);
        s.art.insert(url.clone(), Art::Loading);
        s.art_running = 1;
        s.art_requests.insert(
            url.clone(),
            ArtRequest { priority: 0, order: 0, queued: false, in_flight: true, retry_after: None, failures: 0 },
        );
        s.send.send(Done::Art(url.clone(), Err(Error::Offline))).unwrap();
        let _ = s.poll();
        assert!(matches!(s.art.get(&url), Some(Art::Failed)));

        s.want(&url);
        assert!(s.art_queue.is_empty(), "a visible failure is quiet during its backoff");
        s.set_clock(13.0);
        s.want(&url);
        assert_eq!(s.art_queue, [url], "the URL becomes retryable after the quiet period");
    }

    #[test]
    fn detail_art_keeps_the_viewed_screenshot_and_neighbors_only() {
        let mut s = front();
        let mut summary = card("github.com/o/screenshots");
        summary.device_icon_url = Some("https://gizlet.io/icon.png".into());
        summary.device_cover_url = Some("https://gizlet.io/cover.png".into());
        let mut detail = page(serde_json::json!({ "stable": { "version": "0.2.2" }, "dev": null }));
        detail.summary = summary.clone();
        detail.device_screenshots = (0..5).map(|i| format!("https://gizlet.io/shot-{i}.png")).collect();
        s.detail = Some(DetailView {
            repo: summary.repo.clone(),
            preview: Some(summary),
            data: Load::Ready(detail),
            focus: DetailFocus::Shots(2),
            viewer: Some(2),
            qr: None,
            about_step: 0,
            about_steps: std::cell::Cell::new(0),
            channel: None,
            my_rating: None,
            my_rating_fetched: false,
            rating_pending: false,
            like_pending: false,
            comments_preview: Load::Loading,
            comments_preview_fetched: false,
            community_col: 0,
        });
        let urls = s.visible_art_urls();
        assert!(urls.iter().any(|url| url.ends_with("shot-1.png")));
        assert!(urls.iter().any(|url| url.ends_with("shot-2.png")));
        assert!(urls.iter().any(|url| url.ends_with("shot-3.png")));
        assert!(!urls.iter().any(|url| url.ends_with("shot-0.png")));
        assert!(!urls.iter().any(|url| url.ends_with("shot-4.png")));
    }    #[test]
    fn the_description_and_controls_scroll_a_step_at_a_time() {
        let mut s = front();
        s.open("owner/rocket", Some(card("owner/rocket")));
        let view = |s: &Storefront| s.detail.as_ref().map(|d| (d.focus, d.about_step)).unwrap();
        s.move_detail(Action::Down, 1);
        assert_eq!(view(&s), (DetailFocus::Community(0), 0));
        s.move_detail(Action::Down, 1);
        assert_eq!(view(&s), (DetailFocus::About, 0));
        s.detail.as_ref().unwrap().about_steps.set(2);
        s.move_detail(Action::Down, 1);
        s.move_detail(Action::Down, 1);
        s.move_detail(Action::Down, 1);
        assert_eq!(view(&s), (DetailFocus::About, 2), "Down scrolls to the end of the description and controls");
        s.move_detail(Action::Up, 1);
        assert_eq!(view(&s), (DetailFocus::About, 1), "Up scrolls back before leaving them");
        s.move_detail(Action::Up, 1);
        s.move_detail(Action::Up, 1);
        assert_eq!(view(&s), (DetailFocus::Community(0), 0));
        s.move_detail(Action::Up, 1);
        assert_eq!(view(&s), (DetailFocus::Actions(0), 0));
    }

    #[test]
    fn return_state_keeps_the_store_detail_and_search_selection_offline() {
        let mut source = front();
        source.home = Load::Failed(Error::Offline);
        source.search = Some(SearchView {
            query: "games".into(),
            results: Some(Load::Ready(vec![card("a"), card("b")])),
            focus: 1,
        });
        source.open("github.com/o/b", Some(card("b")));
        let detail = source.detail.as_mut().unwrap();
        detail.data = Load::Failed(Error::Offline);
        detail.focus = DetailFocus::Actions(1);
        let snapshot = serde_json::to_vec(&source.return_state()).unwrap();

        let mut restored = front();
        restored.restore_state(serde_json::from_slice(&snapshot).unwrap());
        assert!(matches!(restored.home, Load::Failed(Error::Offline)));
        let detail = restored.detail.unwrap();
        assert_eq!(detail.repo, "github.com/o/b");
        assert_eq!(detail.focus, DetailFocus::Actions(1));
        assert!(matches!(detail.data, Load::Failed(Error::Offline)));
        let search = restored.search.unwrap();
        assert_eq!(search.query, "games");
        assert_eq!(search.results.unwrap().ready().unwrap()[search.focus].repo, "b");
    }

    #[test]
    fn featured_is_a_gallery_left_and_right_go_through() {
        let mut s = front();
        let hero: Vec<_> = (0..3).map(|i| serde_json::json!({ "repo": format!("h{i}"), "id": format!("dev.h{i}"), "name": format!("H{i}") })).collect();
        s.home = Load::Ready(serde_json::from_value(serde_json::Value::Array(hero)).unwrap());
        s.rebuild();
        let focused = |s: &Storefront| s.focused().unwrap().repo.clone();
        for _ in 0..4 {
            s.move_home(Action::Right, STORE_COLUMNS);
        }
        assert_eq!(focused(&s), "h2", "Right stops at the last card, however many columns a grid has");
        s.move_home(Action::Down, STORE_COLUMNS);
        s.move_home(Action::Up, STORE_COLUMNS);
        assert_eq!(focused(&s), "h2", "Up and Down stay in the row");
        s.move_home(Action::Left, STORE_COLUMNS);
        assert_eq!(focused(&s), "h1");

        s.home = Load::Ready(Vec::new());
        s.rebuild();
        assert!(s.focused().is_none(), "Featured is empty without featured cards");
    }

    #[test]
    fn a_link_resolved_after_another_page_opened_is_dropped() {
        let mut s = front();
        s.resolving = Some(1);
        s.open("github.com/o/a", Some(card("a")));
        s.send.send(Done::Resolved(1, Ok("github.com/o/b".into()))).unwrap();
        let (notes, _) = s.poll();
        assert!(notes.is_empty());
        assert_eq!(s.detail.as_ref().unwrap().repo, "github.com/o/a");
    }

    #[test]
    fn only_the_last_link_entered_opens() {
        let mut s = front();
        s.resolving = Some(2);
        s.send.send(Done::Resolved(1, Ok("github.com/o/a".into()))).unwrap();
        let (notes, _) = s.poll();
        assert!(notes.is_empty(), "an older lookup is dropped");
        s.send.send(Done::Resolved(2, Ok("github.com/o/b".into()))).unwrap();
        let (notes, _) = s.poll();
        assert!(matches!(notes.as_slice(), [Note::Open(repo)] if repo == "github.com/o/b"));
        assert_eq!(s.resolving, None);
    }

    #[test]
    fn the_lists_are_read_once_at_a_time() {
        let mut s = front();
        s.reload(1.0);
        s.reload(2.0);
        assert_eq!(s.home_asked, 1.0, "a second read waits for the first");
        while s.home_pending {
            s.poll();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        s.reload(3.0);
        assert_eq!(s.home_asked, 3.0);
    }

    #[test]
    fn the_page_offers_what_fits_what_is_installed() {
        let mut s = front();
        s.open("github.com/o/a", Some(card("a")));
        assert_eq!(s.offers(None), [Offer::Install(Channel::Stable)]);
        // Installed from a file: no update from here, but installing from here replaces it.
        assert_eq!(s.offers(Some(Kind::App)), [Offer::Install(Channel::Stable), Offer::Open, Offer::Uninstall]);
        assert!(s.other_source(Some(Kind::App)));
        // As a service, which this app does not replace: open or remove it.
        assert_eq!(s.offers(Some(Kind::Service)), [Offer::Manage, Offer::Uninstall]);
        s.origins.insert("dev.a".into(), serde_json::from_value(serde_json::json!({ "repo": "github.com/o/a", "version": "1.0.0", "tag": "v1.0.0", "sha256": "0" })).unwrap());
        s.updates = vec![serde_json::from_value(serde_json::json!({
            "repo": "github.com/o/a", "id": "dev.a", "installed": "1.0.0", "status": "update", "version": "1.1.0",
            "package": { "file": "a.gzl", "target": "t", "tier": "lite", "size": 1, "sha256": null, "url": null },
        })).unwrap()];
        assert_eq!(s.offers(Some(Kind::Service)), [Offer::Update("1.1.0".into(), false), Offer::Manage, Offer::Uninstall]);
        assert!(!s.other_source(Some(Kind::Service)));
        s.move_detail(Action::Right, 3);
        s.move_detail(Action::Right, 3);
        s.move_detail(Action::Right, 3);
        assert_eq!(s.detail.as_ref().unwrap().focus, DetailFocus::Actions(2));
        s.move_detail(Action::Down, 3);
        assert_eq!(s.detail.as_ref().unwrap().focus, DetailFocus::Community(0));
        s.move_detail(Action::Down, 3);
        assert_eq!(s.detail.as_ref().unwrap().focus, DetailFocus::About);
        // Nothing below About until the full detail page arrives.
        s.move_detail(Action::Down, 3);
        assert_eq!(s.detail.as_ref().unwrap().focus, DetailFocus::About);
        let mut page: Detail = serde_json::from_value(serde_json::json!({
            "repo": "github.com/o/a", "id": "dev.a", "name": "A", "description": null, "category": "game", "color": null, "license": null,
            "device_icon_url": null, "device_cover_url": null, "version": "1.0.0", "updated_at": null,
            "share_url": "https://gizlet.io/github.com/o/a", "links": { "x": "https://x.com/a" },
        }))
        .unwrap();
        page.developer = Some(gizlet_packages::store::Developer { login: "o".into(), github_url: "https://github.com/o".into(), ..Default::default() });
        s.detail.as_mut().unwrap().data = Load::Ready(page);
        s.move_detail(Action::Down, 3);
        assert_eq!(s.detail.as_ref().unwrap().focus, DetailFocus::CommentsTeaser);
        s.move_detail(Action::Down, 3);
        assert_eq!(s.detail.as_ref().unwrap().focus, DetailFocus::Links(0));
        for _ in 0..5 {
            s.move_detail(Action::Right, 3);
        }
        assert_eq!(s.detail.as_ref().unwrap().focus, DetailFocus::Links(2));
        s.move_detail(Action::Up, 3);
        assert_eq!(s.detail.as_ref().unwrap().focus, DetailFocus::CommentsTeaser);
        s.move_detail(Action::Up, 3);
        assert_eq!(s.detail.as_ref().unwrap().focus, DetailFocus::About);
    }

    #[test]
    fn the_page_offers_cancellation_while_the_matching_job_can_stop() {
        let mut store = front();
        store.open("github.com/o/a", Some(card("a")));
        let mut job = Job::from(&Request {
            repo: "github.com/O/A".into(),
            id: "dev.a".into(),
            name: "A".into(),
            operation: Operation::Install(Kind::App),
            channel: None,
        });
        let cancel = [Offer::CancelDownload(job.id.clone())];
        store.queue.push(job.clone());
        assert!(matches!(store.job_for("github.com/o/a"), Some((_, JobStatus::Queued))));
        assert_eq!(store.offers(None), cancel);
        assert!(store.job_for("github.com/o/b").is_none());

        store.queue.clear();
        store.job = Some(job.clone());
        assert!(matches!(store.job_for("github.com/o/a"), Some((_, JobStatus::Preparing))));
        assert_eq!(store.offers(None), cancel);

        job.progress = Some(Progress::Downloading(0, 100));
        store.job = Some(job.clone());
        let (_, status) = store.job_for("github.com/o/a").unwrap();
        assert_eq!(status.fraction(), Some(0.0));
        assert_eq!(status.label(Language::En), "Downloading 0%");
        assert_eq!(store.offers(None), cancel);

        job.can_cancel = false;
        job.cancelling = true;
        store.job = Some(job.clone());
        assert!(matches!(store.job_for("github.com/o/a"), Some((_, JobStatus::Cancelling))));
        assert!(store.offers(None).is_empty());

        job.cancelling = false;
        job.progress = Some(Progress::Installing);
        store.job = Some(job);
        assert!(matches!(store.job_for("github.com/o/a"), Some((_, JobStatus::Installing))));
        assert!(store.offers(None).is_empty());

        store.job = None;
        assert_eq!(store.offers(None), [Offer::Install(Channel::Stable)]);
    }

    fn page(channels: serde_json::Value) -> Detail {
        serde_json::from_value(serde_json::json!({
            "repo": "github.com/o/a", "id": "dev.a", "name": "A", "description": null, "category": "game", "color": null, "license": null,
            "device_icon_url": null, "device_cover_url": null, "version": "0.2.2", "updated_at": null, "channels": channels,
            "packages": [{ "file": "a.gzl", "target": gizlet_packages::apps::device_target(), "tier": "lite", "size": 1, "sha256": null, "url": null }],
        }))
        .unwrap()
    }

    #[test]
    fn the_page_chooses_the_channel_to_install_from() {
        let mut s = front();
        s.open("github.com/o/a", Some(card("a")));
        s.detail.as_mut().unwrap().data = Load::Ready(page(serde_json::json!({ "stable": { "version": "0.2.2" }, "dev": { "version": "0.2.3-dev.41" } })));
        assert_eq!(s.offers(None), [Offer::Install(Channel::Stable), Offer::Channel(Some(Channel::Stable))]);
        // Before it is installed, the channel only changes what Install installs.
        assert_eq!(s.switch_detail_channel(None, "A").unwrap(), 0);
        assert!(s.queue.is_empty());
        assert_eq!(s.offers(None), [Offer::Install(Channel::Dev), Offer::Channel(Some(Channel::Dev))]);
        s.install("github.com/o/a", "dev.a", "A", Kind::App, s.detail_channel()).unwrap();
        assert_eq!(s.queue.len(), 1);

        // A gizlet with only development releases says so, and installs them: from the list's card
        // while its page loads, or if it does not.
        let mut s = front();
        let mut preview = card("a");
        preview.channels = Some(serde_json::from_value(serde_json::json!({ "stable": null, "dev": { "version": "0.1.0-dev.12" } })).unwrap());
        s.open("github.com/o/a", Some(preview));
        assert_eq!(s.offers(None), [Offer::Install(Channel::Dev)]);
        s.detail.as_mut().unwrap().data = Load::Failed(Error::Offline);
        assert_eq!(s.detail_channel(), Channel::Dev);
        s.detail.as_mut().unwrap().data = Load::Ready(page(serde_json::json!({ "stable": null, "dev": { "version": "0.1.0-dev.12" } })));
        assert_eq!(s.offers(None), [Offer::Install(Channel::Dev), Offer::Channel(None)]);
        s.switch_detail_channel(None, "A").unwrap();
        assert_eq!(s.detail_channel(), Channel::Dev, "nothing switches it");

        // A server from before channels: no channel to choose.
        let mut s = front();
        s.open("github.com/o/a", Some(card("a")));
        s.detail.as_mut().unwrap().data = Load::Ready(page(serde_json::Value::Null));
        assert_eq!(s.offers(None), [Offer::Install(Channel::Stable)]);
    }

    #[test]
    fn an_update_check_older_than_the_last_asked_is_dropped() {
        let mut s = front();
        s.updates_asked = 2;
        s.checking = true;
        let stale = vec![serde_json::from_value::<UpdateStatus>(serde_json::json!({
            "repo": "github.com/o/a", "id": "dev.a", "installed": "0.2.3-dev.41", "status": "current", "channel": "dev",
        })).unwrap()];
        s.send.send(Done::Updates(1, Ok(stale), None)).unwrap();
        s.poll();
        assert!(s.updates.is_empty() && s.checking, "the answer for the channel followed before is dropped");
        s.send.send(Done::Updates(2, Ok(Vec::new()), None)).unwrap();
        s.poll();
        assert!(!s.checking);
    }

    #[test]
    fn a_dev_release_with_a_package_here_can_be_chosen_when_the_stable_one_has_none() {
        let mut s = front();
        s.open("github.com/o/a", Some(card("a")));
        let mut stable_elsewhere = page(serde_json::json!({ "stable": { "version": "0.2.2" }, "dev": { "version": "0.3.0-dev.4" } }));
        stable_elsewhere.packages[0].target = "riscv64gc-unknown-linux-gnu".into();
        s.detail.as_mut().unwrap().data = Load::Ready(stable_elsewhere);
        assert_eq!(s.offers(None), [Offer::Channel(Some(Channel::Stable))]);
        s.switch_detail_channel(None, "A").unwrap();
        assert_eq!(s.offers(None), [Offer::Install(Channel::Dev), Offer::Channel(Some(Channel::Dev))]);
    }

    /// A copy installed from a file or another repository is replaced by Install, from the channel chosen
    /// on the page as before installing; the copy's own record is not touched.
    #[test]
    fn a_copy_from_elsewhere_is_replaced_from_the_channel_chosen_here() {
        let mut s = front();
        s.open("github.com/o/a", Some(card("a")));
        let mut stable_elsewhere = page(serde_json::json!({ "stable": { "version": "0.2.2" }, "dev": { "version": "0.3.0-dev.4" } }));
        stable_elsewhere.packages[0].target = "riscv64gc-unknown-linux-gnu".into();
        s.detail.as_mut().unwrap().data = Load::Ready(stable_elsewhere);
        s.origins.insert("dev.a".into(), serde_json::from_value(serde_json::json!({ "repo": "github.com/them/a", "version": "1.0.0", "tag": "v1.0.0", "sha256": "0", "channel": "stable" })).unwrap());
        // Only the dev release has a package here: no Install until dev is chosen.
        assert_eq!(s.offers(Some(Kind::App)), [Offer::Open, Offer::Uninstall, Offer::Channel(Some(Channel::Stable))]);
        assert_eq!(s.switch_detail_channel(Some(Kind::App), "A").unwrap(), 0);
        assert!(s.queue.is_empty(), "the other repository's record is not switched");
        assert_eq!(s.offers(Some(Kind::App)), [Offer::Install(Channel::Dev), Offer::Open, Offer::Uninstall, Offer::Channel(Some(Channel::Dev))]);
        assert_eq!(s.origins["dev.a"].channel, Channel::Stable);
        // The page shows this gizlet's versions for the channel chosen here, not the other copy's.
        assert_eq!((s.channel_of("dev.a"), s.channel_from("dev.a", "github.com/o/a"), s.channel_from("dev.a", "github.com/Them/A")), (Some(Channel::Stable), None, Some(Channel::Stable)));
        // Installed as a service, which this app does not replace: nothing to choose.
        assert_eq!(s.offers(Some(Kind::Service)), [Offer::Manage, Offer::Uninstall]);
        s.switch_detail_channel(Some(Kind::Service), "A").unwrap();
        assert_eq!(s.detail_channel(), Channel::Dev);
    }

    #[test]
    fn an_installed_gizlet_switches_channel_through_the_queue() {
        let mut s = front();
        s.open("github.com/o/a", Some(card("a")));
        s.detail.as_mut().unwrap().data = Load::Ready(page(serde_json::json!({ "stable": { "version": "0.2.2" }, "dev": { "version": "0.2.3-dev.41" } })));
        s.origins.insert("dev.a".into(), serde_json::from_value(serde_json::json!({ "repo": "github.com/o/a", "version": "0.2.3-dev.41", "tag": "v0.2.3-dev.41", "sha256": "0", "channel": "dev" })).unwrap());
        assert_eq!(s.channel_of("dev.a"), Some(Channel::Dev));
        // Back on stable, the update the Store offers is older: the page says so.
        s.updates = vec![serde_json::from_value(serde_json::json!({
            "repo": "github.com/o/a", "id": "dev.a", "installed": "0.2.3-dev.41", "status": "update", "version": "0.2.2", "downgrade": true,
            "package": { "file": "a.gzl", "target": "t", "tier": "lite", "size": 1, "sha256": null, "url": null },
        })).unwrap()];
        assert_eq!(s.offers(Some(Kind::App)), [Offer::Update("0.2.2".into(), true), Offer::Open, Offer::Uninstall, Offer::Channel(Some(Channel::Dev))]);
        // Switching is a job for the Store's queue, which writes origins.json under its lock.
        s.switch_detail_channel(Some(Kind::App), "A").unwrap();
        assert_eq!(s.queue.len(), 1);
        assert_eq!(s.queue[0].switching, Some(Channel::Stable));
        assert!(!s.queue[0].can_cancel);
    }

    #[test]
    fn want_shown_requests_only_active_tab_and_hits_in_memory_disk_cache() {
        let mut s = front();
        let make = |repo: &str, cat: &str, icon: &str, cover: Option<&str>| {
            serde_json::json!({
                "repo": repo, "id": format!("dev.{repo}"), "name": repo,
                "category": cat, "device_icon_url": icon, "device_cover_url": cover,
            })
        };
        let items: Vec<Summary> = serde_json::from_value(serde_json::json!([
            make("h0", "game", "https://gizlet.io/assets/h0.png", Some("https://gizlet.io/assets/h0-cover.png")),
            make("h1", "game", "https://gizlet.io/assets/h1.png", Some("https://gizlet.io/assets/h1-cover.png")),
            make("h2", "game", "https://gizlet.io/assets/h2.png", Some("https://gizlet.io/assets/h2-cover.png")),
            make("a0", "app", "https://gizlet.io/assets/a0.png", None),
            make("a1", "app", "https://gizlet.io/assets/a1.png", None),
        ]))
        .unwrap();
        // Also populate legacy `rows` with an unrelated URL to prove it never preempts redesigned browse.
        s.home = Load::Ready(
            serde_json::from_value(serde_json::json!([
                make("legacy", "game", "https://gizlet.io/assets/legacy.png", Some("https://gizlet.io/assets/legacy-cover.png")),
            ]))
            .unwrap(),
        );
        s.rebuild();

        let key = BrowseKey {
            section: StoreSection::Games,
            platform: None,
            kind: StoreKind::All,
            tags_mask: 0,
        };
        s.browse_cache.insert(
            key,
            BrowseEntry {
                state: Load::Ready(items),
                next_cursors: Vec::new(),
                loading_more: false,
                drain_pages: 0,
                fetched_at: 0.0,
                more_retry_after: f64::NEG_INFINITY,
            },
        );
        let cached_h0_icon = s.store.cache_path("https://gizlet.io/assets/h0.png");
        s.disk_cache.insert(cached_h0_icon.clone());
        s.browsing = true;
        s.section = StoreSection::Games;
        s.want_shown();

        // Active browse section is Games grid: h0 icon hits disk_cache without queuing;
        // h1 icon is queued; legacy `rows` URLs are never requested.
        assert_eq!(s.art_path(Some("https://gizlet.io/assets/h0.png")), Some(&cached_h0_icon), "disk_cache hit needs no queue");
        assert!(!s.art_queue.iter().any(|u| u.contains("h0.png")));
        assert!(!s.art_queue.iter().any(|u| u.contains("legacy")), "legacy rows must not preempt redesigned browse");
        assert!(
            matches!(s.art.get("https://gizlet.io/assets/h1.png"), Some(Art::Loading))
                || s.art_queue.iter().any(|u| u.contains("h1.png"))
        );

        // Failed icon URL stays dormant (not immediately re-queued).
        s.art_running = 1;
        s.send
            .send(Done::Art("https://gizlet.io/assets/h1.png".into(), Err(Error::Offline)))
            .unwrap();
        let _ = s.poll();
        assert!(
            matches!(s.art.get("https://gizlet.io/assets/h1.png"), Some(Art::Failed)),
            "failed icon URL must remain Art::Failed instead of looping"
        );
        assert!(
            !s.art_queue.iter().any(|u| u.contains("h1.png")),
            "failed icon URL must not be re-queued immediately"
        );

        // Background art download does not force Storefront::loading() 60 FPS spin.
        s.art_running = 2;
        assert!(!s.loading());

        // Switching to Platform Picker or leaving Store prunes stale browse art queue entries.
        s.select_section(StoreSection::Platforms, true);
        assert!(s.art_queue.is_empty(), "Platform Picker must clear stale browse art queue");
        s.leave();
        assert!(!s.browsing);
    }

    #[test]
    fn late_preload_restores_offline_catalogue_after_network_failure() {
        let saved = vec![card("saved-hero")];

        // Order 1: network fails BEFORE preload completes -> late preload still populates the Store.
        let mut s = front();
        s.browsing = true;
        s.home = Load::Loading;
        s.send.send(Done::Home(Err(Error::Offline))).unwrap();
        let _ = s.poll();
        assert!(matches!(s.home, Load::Failed(Error::Offline)));

        s.send
            .send(Done::Preloaded {
                featured: Some(saved.clone()),
                cache: HashSet::new(),
                video_cache: HashSet::new(),
                browse_featured: None,
                hero_items: None,
                platform_counts: None,
                runtimes_stable: None,
                runtimes_dev: None,
            })
            .unwrap();
        let _ = s.poll();
        assert!(matches!(s.home, Load::Ready(_)), "late preload should restore saved catalogue over Failed");
        assert!(s.saved);
        assert!(!s.rows.is_empty());

        // Order 2: preload completes BEFORE network fails -> saved catalogue stays on screen.
        let mut s2 = front();
        s2.browsing = true;
        s2.home = Load::Loading;
        s2.send
            .send(Done::Preloaded {
                featured: Some(saved),
                cache: HashSet::new(),
                video_cache: HashSet::new(),
                browse_featured: None,
                hero_items: None,
                platform_counts: None,
                runtimes_stable: None,
                runtimes_dev: None,
            })
            .unwrap();
        let _ = s2.poll();
        assert!(matches!(s2.home, Load::Ready(_)));
        s2.send.send(Done::Home(Err(Error::Offline))).unwrap();
        let _ = s2.poll();
        assert!(matches!(s2.home, Load::Ready(_)), "failed network refresh must keep preloaded catalogue");
        assert!(s2.saved);
    }

    #[test]
    fn a_site_change_forgets_that_updates_were_checked() {
        let mut s = front();
        s.checked = true;
        s.site_changed(None);
        assert!(s.updates.is_empty() && !s.checked, "Update All must check the new site before queueing");
    }

    #[test]
    fn site_changed_retains_offline_catalogue_and_sign_out_ignores_stale_account_check() {
        let saved = vec![card("saved-after-switch")];
        let mut s = front();
        s.saved_featured = Some(saved);
        s.site_changed(Some(100.0));
        assert!(matches!(s.home, Load::Ready(_)), "site_changed keeps saved offline catalogue ready while reloading");
        assert!(s.saved);

        let stale_seq = s.account_seq;
        let account = Account {
            origin: "https://gizlet.io".into(),
            name: "Idy".into(),
            email: "idy@example.com".into(),
            user_id: "u-idy".into(),
            expires_at: None,
        };
        s.account = Some(account.clone());
        s.sign_out();
        assert!(s.account.is_none());
        s.send.send(Done::AccountChecked(stale_seq, Some(account))).unwrap();
        let _ = s.poll();
        assert!(s.account.is_none(), "stale AccountChecked from before sign_out must not restore signed-in UI");
    }

    #[test]
    fn runtime_origins_reach_storefront_for_update_and_channel() {
        let dir = std::env::temp_dir().join(format!("gizlet-runtime-origins-front-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let library = Library::new(dir.clone());
        let rt_dir = library.runtimes_dir().join("io.gizlet.runtime-frt");
        std::fs::create_dir_all(&rt_dir).unwrap();
        std::fs::write(
            library.runtime_origin_path("io.gizlet.runtime-frt"),
            r#"{"repo":"github.com/gizlet/runtime-frt","version":"1.0.0","tag":"v1.0.0","sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","channel":"stable"}"#,
        )
        .unwrap();

        let mut s = Storefront::new(&library, dir.clone());
        assert_eq!(s.channel_from("io.gizlet.runtime-frt", "github.com/gizlet/runtime-frt"), Some(Channel::Stable));
        let mut rt_summary = card("runtime-frt");
        rt_summary.id = "io.gizlet.runtime-frt".into();
        rt_summary.repo = "github.com/gizlet/runtime-frt".into();
        rt_summary.kind = "runtime".into();
        rt_summary.channels = Some(serde_json::from_value(serde_json::json!({ "stable": { "version": "1.1.0" }, "dev": null })).unwrap());
        let detail: Detail = serde_json::from_value(serde_json::json!({
            "repo": "github.com/gizlet/runtime-frt",
            "id": "io.gizlet.runtime-frt",
            "name": "runtime-frt",
            "kind": "runtime",
            "version": "1.1.0",
            "channels": { "stable": { "version": "1.1.0" }, "dev": null },
            "packages": []
        }))
        .unwrap();
        s.detail = Some(DetailView {
            repo: rt_summary.repo.clone(),
            preview: Some(rt_summary.clone()),
            data: Load::Ready(detail),
            focus: DetailFocus::Actions(0),
            viewer: None,
            qr: None,
            about_step: 0,
            about_steps: std::cell::Cell::new(0),
            channel: None,
            my_rating: None,
            my_rating_fetched: false,
            rating_pending: false,
            like_pending: false,
            comments_preview: Load::Loading,
            comments_preview_fetched: false,
            community_col: 0,
        });
        let update: UpdateStatus = serde_json::from_value(serde_json::json!({
            "repo": "github.com/gizlet/runtime-frt",
            "id": "io.gizlet.runtime-frt",
            "kind": "runtime",
            "installed": "1.0.0",
            "status": "update",
            "version": "1.1.0",
            "tag": "v1.1.0",
            "channel": "stable",
            "package": {
                "file": "rt.gzl",
                "target": gizlet_packages::apps::device_target(),
                "tier": "lite",
                "size": 1,
                "sha256": null,
                "url": null
            }
        }))
        .unwrap();
        s.updates = vec![update];
        let offers = s.offers(Some(Kind::Runtime));
        assert!(offers.iter().any(|o| matches!(o, Offer::Update(v, false) if v == "1.1.0")), "runtime detail must offer Update when origin matches: {offers:?}");
        assert!(offers.contains(&Offer::Channel(Some(Channel::Stable))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn games_and_apps_keep_independent_platform_menus_focus_and_dual_controls() {
        let mut s = front();
        let make = |repo: &str, cat: &str, plat: Option<&str>| {
            serde_json::json!({
                "repo": repo, "id": format!("dev.{repo}"), "name": repo,
                "kind": "app", "category": cat, "platform": plat,
            })
        };
        s.home = Load::Ready(serde_json::from_value(serde_json::json!([
            make("hero-native", "game", Some("native")),
            make("g0", "game", Some("native")),
            make("g1", "game", Some("native")),
            make("g2", "game", Some("native")),
            make("g3", "game", Some("native")),
            make("g4", "game", Some("native")),
            make("pm0", "game", Some("portmaster")),
            make("a0", "app", Some("native")),
            make("a-nes", "app", Some("nes")),
        ])).unwrap());
        s.rebuild();

        // Featured ignores L2/R2 and never enters bar_focused.
        assert_eq!(s.active_platform(), None);
        s.move_home(Action::R2, STORE_COLUMNS);
        assert_eq!(s.games_platform, PlatformFilter::All);
        assert!(!s.bar_focused);

        // Switch to Games (tab 1): default All, seeded immediately from featured.
        s.move_home(Action::R, STORE_COLUMNS);
        assert_eq!(s.shown().unwrap().kind, RowKind::Games);
        assert_eq!(s.active_platform(), Some(PlatformFilter::All));
        assert!(s.shown().unwrap().slots() >= 6);

        // Move down to row 1 (col 4), then Up back to row 0 (col 0), then Up enters PlatformBar.
        s.move_home(Action::Down, STORE_COLUMNS);
        assert_eq!(s.col(), 4);
        assert!(!s.bar_focused);
        s.move_home(Action::Up, STORE_COLUMNS);
        assert_eq!(s.col(), 0);
        assert!(!s.bar_focused);
        s.move_home(Action::Up, STORE_COLUMNS);
        assert!(s.bar_focused);

        // Left/Right in PlatformBar steps platforms clamped at ends (skipping removed PortMaster); Down returns to grid.
        s.move_home(Action::Left, STORE_COLUMNS);
        assert_eq!(s.games_platform, PlatformFilter::All, "clamped at first platform");
        s.move_home(Action::Right, STORE_COLUMNS);
        assert_eq!(s.games_platform, PlatformFilter::Native);
        s.move_home(Action::Right, STORE_COLUMNS);
        assert_eq!(s.games_platform, PlatformFilter::Port);
        s.move_home(Action::Right, STORE_COLUMNS);
        assert_eq!(s.games_platform, PlatformFilter::Nes);
        assert!(s.bar_focused);

        // Deliver authoritative NES games via Done::Catalog.
        let nes_key = CatalogKey { kind: RowKind::Games, platform: PlatformFilter::Nes };
        let seq = s.catalog_seq;
        s.send.send(Done::Catalog {
            seq,
            key: nes_key,
            append: false,
            result: Ok(store::CatalogPage {
                gizlets: vec![
                    serde_json::from_value(make("nes-contra", "game", Some("nes"))).unwrap(),
                    serde_json::from_value(make("nes-mario", "game", Some("nes"))).unwrap(),
                ],
                next_cursors: vec![None],
            }),
        }).unwrap();
        let _ = s.poll();
        assert_eq!(s.shown().unwrap().slots(), 2);
        assert!(s.bar_focused, "resolving catalog keeps focus on bar until user presses Down/A");

        // Down drops into grid; move to slot 1 (`nes-mario`).
        s.move_home(Action::Down, STORE_COLUMNS);
        assert!(!s.bar_focused);
        s.move_home(Action::Right, STORE_COLUMNS);
        assert_eq!(s.focused().unwrap().repo, "nes-mario");

        // Switch primary tab to Apps: Apps stays on All independently of Games (NES).
        s.move_home(Action::R, STORE_COLUMNS);
        assert_eq!(s.shown().unwrap().kind, RowKind::Apps);
        assert_eq!(s.apps_platform, PlatformFilter::All);
        assert_eq!(s.games_platform, PlatformFilter::Nes);

        // Use L2/R2 directly from grid on Apps to switch to Native -> Port -> NES.
        s.move_home(Action::R2, STORE_COLUMNS);
        s.move_home(Action::R2, STORE_COLUMNS);
        s.move_home(Action::R2, STORE_COLUMNS);
        assert_eq!(s.apps_platform, PlatformFilter::Nes);
        assert!(!s.bar_focused, "L2/R2 from grid keeps grid focus mode");

        // Deliver empty NES apps -> empty platform allows Left/Right recovery without trapping.
        let apps_nes_key = CatalogKey { kind: RowKind::Apps, platform: PlatformFilter::Nes };
        s.send.send(Done::Catalog {
            seq,
            key: apps_nes_key,
            append: false,
            result: Ok(store::CatalogPage { gizlets: Vec::new(), next_cursors: vec![None] }),
        }).unwrap();
        let _ = s.poll();
        assert_eq!(s.shown().unwrap().slots(), 0);
        s.move_home(Action::Left, STORE_COLUMNS);
        assert_eq!(s.apps_platform, PlatformFilter::Port, "Left escapes an empty platform");

        // Switch to Services: resets bar_focused and ignores L2/R2.
        s.bar_focused = true;
        s.move_home(Action::R, STORE_COLUMNS);
        assert_eq!(s.shown().unwrap().kind, RowKind::Services);
        assert!(!s.bar_focused);

        // Return to Games: restores NES AND slot 1 (`nes-mario`).
        s.move_home(Action::L, STORE_COLUMNS);
        s.move_home(Action::L, STORE_COLUMNS);
        assert_eq!(s.shown().unwrap().kind, RowKind::Games);
        assert_eq!(s.games_platform, PlatformFilter::Nes);
        assert_eq!(s.focused().unwrap().repo, "nes-mario");
    }

    /// Waits for the Store's own answer to what the page asked for `key`: a failure, as nothing
    /// listens. A test's answer sent after it comes last.
    fn store_answered(s: &mut Storefront, key: CatalogKey) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while s.in_flight_catalog.contains(&key) {
            assert!(std::time::Instant::now() < deadline, "the Store never answered for {key:?}");
            std::thread::sleep(std::time::Duration::from_millis(5));
            let _ = s.poll();
        }
    }

    #[test]
    fn catalog_handles_offline_fallback_pagination_stale_seq_and_return_store_compat() {
        let mut s = front();
        s.set_clock(100.0);
        let make = |repo: &str, cat: &str, plat: &str| {
            serde_json::json!({
                "repo": repo, "id": format!("dev.{repo}"), "name": repo,
                "kind": "app", "category": cat, "platform": plat,
            })
        };
        s.home = Load::Ready(serde_json::from_value(serde_json::json!([
            make("cached-nes", "game", "nes")
        ])).unwrap());
        s.rebuild();
        s.move_home(Action::R, STORE_COLUMNS); // Games

        // Switch to NES (All -> Native -> Port -> NES): starts loading.
        for _ in 0..3 {
            s.move_home(Action::R2, STORE_COLUMNS);
        }
        assert_eq!(s.games_platform, PlatformFilter::Nes);
        assert_eq!(s.active_catalog_status(), CatalogStatus::Loading);
        assert!(s.loading(), "active platform loading drives spinner");

        // Offline failure falls back to cached featured-list.json item matching NES.
        let nes_key = CatalogKey { kind: RowKind::Games, platform: PlatformFilter::Nes };
        let seq = s.catalog_seq;
        store_answered(&mut s, nes_key);
        s.send.send(Done::Catalog { seq, key: nes_key, append: false, result: Err(Error::Offline) }).unwrap();
        let _ = s.poll();
        assert_eq!(s.active_catalog_status(), CatalogStatus::Ready { offline_fallback: true });
        assert_eq!(s.focused().unwrap().repo, "cached-nes");

        // Switch to WSwan (0 cached matches) + Offline error -> CatalogStatus::Failed(Offline).
        for _ in 0..5 {
            s.move_home(Action::R2, STORE_COLUMNS);
        }
        assert_eq!(s.games_platform, PlatformFilter::WSwan);
        let wswan_key = CatalogKey { kind: RowKind::Games, platform: PlatformFilter::WSwan };
        store_answered(&mut s, wswan_key);
        s.send.send(Done::Catalog { seq, key: wswan_key, append: false, result: Err(Error::Offline) }).unwrap();
        let _ = s.poll();
        assert_eq!(s.active_catalog_status(), CatalogStatus::Failed(&Error::Offline));

        // Pagination with distinct Fame ranges across targets (GNU 1000..970 + musl 100..70):
        // appending GNU's next page (Fame 950) must re-sort by Fame while preserving focus by repo.
        for _ in 0..5 {
            s.move_home(Action::L2, STORE_COLUMNS);
        }
        assert_eq!(s.games_platform, PlatformFilter::Nes);
        let make_fame = |repo: &str, fame: u64| -> Summary {
            serde_json::from_value(serde_json::json!({
                "repo": repo, "id": format!("dev.example.{repo}"), "name": repo,
                "kind": "app", "category": "game", "platform": "nes", "fame": fame,
            }))
            .unwrap()
        };
        let page1 = vec![
            make_fame("gnu-0", 1000),
            make_fame("gnu-1", 990),
            make_fame("gnu-2", 980),
            make_fame("gnu-3", 970),
            make_fame("musl-0", 100),
            make_fame("musl-1", 90),
            make_fame("musl-2", 80),
            make_fame("musl-3", 70),
        ];
        s.send.send(Done::Catalog {
            seq,
            key: nes_key,
            append: false,
            result: Ok(store::CatalogPage { gizlets: page1, next_cursors: vec![Some("48".into()), None] }),
        }).unwrap();
        let _ = s.poll();
        assert_eq!(s.shown().unwrap().slots(), 8);
        assert!(!s.active_catalog_loading_more());

        // Move down to row 1 (slot 4 = musl-0; total 2 rows -> focus_row + 2 >= total_rows triggers load_more).
        s.move_home(Action::Down, STORE_COLUMNS);
        assert_eq!(s.focused().unwrap().repo, "musl-0");
        assert!(s.active_catalog_loading_more());
        // Deliver GNU page 2 with 1 case-insensitive duplicate + 1 higher-Fame GNU item (950).
        s.send.send(Done::Catalog {
            seq,
            key: nes_key,
            append: true,
            result: Ok(store::CatalogPage {
                gizlets: vec![make_fame("GNU-0", 1000), make_fame("gnu-page2", 950)],
                next_cursors: vec![None, None],
            }),
        }).unwrap();
        let _ = s.poll();
        assert!(!s.active_catalog_loading_more());
        let repos: Vec<&str> = s.shown().unwrap().cards.iter().map(|g| g.repo.as_str()).collect();
        assert_eq!(
            repos,
            ["gnu-0", "gnu-1", "gnu-2", "gnu-3", "gnu-page2", "musl-0", "musl-1", "musl-2", "musl-3"],
            "paginated cross-target union must stay strictly Fame-ranked and deduplicated"
        );
        assert_eq!(s.focused().unwrap().repo, "musl-0", "focus must follow the same repo after re-sort");
        assert_eq!(s.col(), 5);

        // Background catalog reply arriving after user switches to Apps still refreshes the Games row.
        s.move_home(Action::R2, STORE_COLUMNS);
        assert_eq!(s.games_platform, PlatformFilter::Snes);
        let snes_key = CatalogKey { kind: RowKind::Games, platform: PlatformFilter::Snes };
        s.move_home(Action::R, STORE_COLUMNS);
        assert_eq!(s.shown().unwrap().kind, RowKind::Apps);
        s.send.send(Done::Catalog {
            seq,
            key: snes_key,
            append: false,
            result: Ok(store::CatalogPage {
                gizlets: vec![serde_json::from_value(make("bg-snes", "game", "snes")).unwrap()],
                next_cursors: vec![None],
            }),
        }).unwrap();
        let _ = s.poll();
        s.move_home(Action::L, STORE_COLUMNS);
        assert_eq!(s.shown().unwrap().kind, RowKind::Games);
        assert_eq!(s.games_platform, PlatformFilter::Snes);
        assert_eq!(s.focused().unwrap().repo, "bg-snes", "background reply must populate inactive Games row");
        // Return to NES for the site_changed test below.
        s.move_home(Action::L2, STORE_COLUMNS);
        assert_eq!(s.games_platform, PlatformFilter::Nes);

        // site_changed invalidates catalog cache and drops replies from the old seq.
        let old_seq = s.catalog_seq;
        s.site_changed(None);
        assert!(s.catalog_seq > old_seq);
        assert_eq!(s.games_platform, PlatformFilter::Nes, "chosen platform preserved across site switch");
        s.send.send(Done::Catalog {
            seq: old_seq,
            key: nes_key,
            append: false,
            result: Ok(store::CatalogPage { gizlets: vec![card("stale")], next_cursors: vec![None] }),
        }).unwrap();
        let _ = s.poll();
        assert!(!s.catalog.contains_key(&nes_key), "stale reply from prior site must be dropped");

        // ReturnStore roundtrips platform selections and deserializes legacy JSON cleanly.
        s.home = Load::Ready(Vec::new());
        s.rebuild();
        s.tab = 1;
        s.games_platform = PlatformFilter::Gba;
        s.apps_platform = PlatformFilter::PortMaster;
        s.bar_focused = true;
        let saved = serde_json::to_vec(&s.return_state()).unwrap();
        let mut restored = front();
        restored.restore_state(serde_json::from_slice(&saved).unwrap());
        assert_eq!(restored.games_platform, PlatformFilter::Gba);
        assert_eq!(restored.apps_platform, PlatformFilter::PortMaster);
        assert!(restored.bar_focused);

        let legacy: ReturnStore = serde_json::from_value(serde_json::json!({
            "home": { "Ready": { "hero": [], "sections": [] } },
            "updates": [],
            "cols": [0, 0, 0, 0, 0],
            "tab": 1,
            "detail": null,
            "search": null
        })).unwrap();
        let mut from_legacy = front();
        from_legacy.restore_state(legacy);
        assert_eq!(from_legacy.games_platform, PlatformFilter::All);
        assert_eq!(from_legacy.apps_platform, PlatformFilter::All);
        assert!(!from_legacy.bar_focused);
    }

    #[test]
    fn legacy_services_catalog_merges_independent_cursors_and_keeps_focus() {
        let mut s = front();
        s.set_clock(100.0);
        let make = |repo: &str, kind: &str, cat: Option<&str>, fame: u64| {
            serde_json::json!({
                "repo": repo, "id": format!("dev.example.{repo}"), "name": repo,
                "kind": kind, "category": cat, "fame": fame,
            })
        };
        s.home = Load::Ready(serde_json::from_value(serde_json::json!([
            make("low-game", "app", Some("game"), 10),
            make("top-game", "app", Some("game"), 500),
            make("mid-game", "app", Some("game"), 120),
            make("svc-low", "service", None, 20),
            make("svc-top", "service", None, 900),
            make("svc-mid", "service", None, 300),
        ])).unwrap());
        s.rebuild();

        // Switch to Games -> offline fallback sorts cached cards by Fame descending.
        s.move_home(Action::R, STORE_COLUMNS);
        assert_eq!(s.shown().unwrap().kind, RowKind::Games);
        let game_repos: Vec<&str> = s.shown().unwrap().cards.iter().map(|g| g.repo.as_str()).collect();
        assert_eq!(game_repos, ["top-game", "mid-game", "low-game"]);

        // Switch to Services (Apps -> Services): uses paginated Fame catalog with PlatformFilter::All.
        s.move_home(Action::R, STORE_COLUMNS);
        s.move_home(Action::R, STORE_COLUMNS);
        assert_eq!(s.shown().unwrap().kind, RowKind::Services);
        assert_eq!(s.active_platform(), None);
        assert!(RowKind::Services.uses_catalog());
        let svc_key = CatalogKey { kind: RowKind::Services, platform: PlatformFilter::All };
        assert!(matches!(s.catalog.get(&svc_key).map(|e| &e.state), Some(Load::Loading)));
        let svc_fallback: Vec<&str> = s.shown().unwrap().cards.iter().map(|g| g.repo.as_str()).collect();
        assert_eq!(svc_fallback, ["svc-top", "svc-mid", "svc-low"]);

        // Offline catalog failure keeps the Fame-sorted featured fallback and marks offline_fallback.
        let seq = s.catalog_seq;
        s.send.send(Done::Catalog { seq, key: svc_key, append: false, result: Err(Error::Offline) }).unwrap();
        let _ = s.poll();
        assert_eq!(s.active_catalog_status(), CatalogStatus::Ready { offline_fallback: true });
        assert_eq!(s.shown().unwrap().cards.iter().map(|g| g.repo.as_str()).collect::<Vec<_>>(), ["svc-top", "svc-mid", "svc-low"]);

        // Deliver page 1 and page 2 of the Services Fame catalog and verify combined Fame order.
        s.send.send(Done::Catalog {
            seq,
            key: svc_key,
            append: false,
            result: Ok(store::CatalogPage {
                gizlets: vec![
                    serde_json::from_value(make("cat-svc-1", "service", None, 1000)).unwrap(),
                    serde_json::from_value(make("cat-svc-2", "service", None, 400)).unwrap(),
                    serde_json::from_value(make("cat-svc-3", "service", None, 100)).unwrap(),
                    serde_json::from_value(make("cat-svc-4", "service", None, 50)).unwrap(),
                    serde_json::from_value(make("cat-svc-5", "service", None, 10)).unwrap(),
                ],
                next_cursors: vec![Some("48".into()), None],
            }),
        }).unwrap();
        let _ = s.poll();
        assert_eq!(s.active_catalog_status(), CatalogStatus::Ready { offline_fallback: false });
        assert_eq!(s.shown().unwrap().cards.iter().map(|g| g.repo.as_str()).collect::<Vec<_>>(), ["cat-svc-1", "cat-svc-2", "cat-svc-3", "cat-svc-4", "cat-svc-5"]);

        // Move to row 1 (slot 4) to trigger pagination load_more, then append a higher-Fame service.
        s.move_home(Action::Down, STORE_COLUMNS);
        assert_eq!(s.focused().unwrap().repo, "cat-svc-5");
        assert!(s.active_catalog_loading_more());
        s.send.send(Done::Catalog {
            seq,
            key: svc_key,
            append: true,
            result: Ok(store::CatalogPage {
                gizlets: vec![serde_json::from_value(make("cat-svc-page2", "service", None, 750)).unwrap()],
                next_cursors: vec![None, None],
            }),
        }).unwrap();
        let _ = s.poll();
        assert_eq!(
            s.shown().unwrap().cards.iter().map(|g| g.repo.as_str()).collect::<Vec<_>>(),
            ["cat-svc-1", "cat-svc-page2", "cat-svc-2", "cat-svc-3", "cat-svc-4", "cat-svc-5"]
        );
        assert_eq!(s.focused().unwrap().repo, "cat-svc-5");

        // Restoring ReturnStore on Services must refetch the Services catalog and restore its remembered slot (5).
        let saved = serde_json::to_vec(&s.return_state()).unwrap();
        let mut restored = front();
        restored.restore_state(serde_json::from_slice(&saved).unwrap());
        assert_eq!(restored.shown().unwrap().kind, RowKind::Services);
        assert!(matches!(restored.catalog.get(&svc_key).map(|e| &e.state), Some(Load::Loading)));
        let restored_seq = restored.catalog_seq;
        restored.send.send(Done::Catalog {
            seq: restored_seq,
            key: svc_key,
            append: false,
            result: Ok(store::CatalogPage {
                gizlets: vec![
                    serde_json::from_value(make("cat-svc-1", "service", None, 1000)).unwrap(),
                    serde_json::from_value(make("cat-svc-page2", "service", None, 750)).unwrap(),
                    serde_json::from_value(make("cat-svc-2", "service", None, 400)).unwrap(),
                    serde_json::from_value(make("cat-svc-3", "service", None, 100)).unwrap(),
                    serde_json::from_value(make("cat-svc-4", "service", None, 50)).unwrap(),
                    serde_json::from_value(make("cat-svc-5", "service", None, 10)).unwrap(),
                ],
                next_cursors: vec![None, None],
            }),
        }).unwrap();
        let _ = restored.poll();
        assert_eq!(restored.col(), 5);
        assert_eq!(restored.focused().unwrap().repo, "cat-svc-5");
    }

    #[test]
    fn shrinking_updates_clamps_store_sel_without_panicking() {
        let mut s = front();
        let make_upd = |i: usize| {
            serde_json::from_value(serde_json::json!({
                "repo": format!("github.com/gizlet/app-{i}"),
                "id": format!("dev.example.app{i}"),
                "installed": "1.0.0",
                "status": "update",
                "version": "2.0.0",
                "tag": "v2.0.0",
                "kind": "app",
                "name": format!("App {i}"),
                "device_icon_url": format!("https://gizlet.io/icon-{i}.png"),
                "package": { "file": format!("app-{i}.gzl"), "target": "aarch64-unknown-linux-gnu", "tier": "lite", "size": 1024 }
            }))
            .unwrap()
        };
        s.section = StoreSection::Updates;
        s.updates = (0..12).map(make_upd).collect();
        s.rebuild();
        s.store_sel = 11;
        // Shrink below the previous focus row and rebuild; must clamp without panicking in wanted_art().
        s.updates = (0..4).map(make_upd).collect();
        s.rebuild();
        assert_eq!(s.store_sel, 4); // 1 Update All banner + 4 items -> max index 4
        // Also verify direct out-of-bounds store_sel cannot panic inside want_shown().
        s.store_sel = 99;
        s.want_shown();
        s.updates.clear();
        s.rebuild();
        assert_eq!(s.store_sel, 0);
    }

    #[test]
    fn preload_hydrates_browse_platform_counts_and_runtimes_and_survives_offline() {
        let mut s = front();
        let featured_page = store::CatalogPage { gizlets: vec![card("cached-hit")], next_cursors: vec![None] };
        let counts = BTreeMap::from([("gba".to_string(), 9usize)]);
        let rt: store::RuntimeCatalogEntry = serde_json::from_value(serde_json::json!({
            "repo": "github.com/gizlet/rt-gba",
            "id": "io.gizlet.runtime.gba",
            "name": "GBA",
            "version": "1.0.0",
            "package": {
                "file": "rt.gzl",
                "target": "aarch64-unknown-linux-gnu",
                "tier": "lite",
                "size": 1024,
                "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "url": "https://gizlet.io/rt.gzl"
            }
        }))
        .unwrap();
        s.send
            .send(Done::Preloaded {
                featured: None,
                cache: HashSet::new(),
                video_cache: HashSet::new(),
                browse_featured: Some(featured_page),
                hero_items: Some(vec![Summary { hero: true, ..card("cached-hero") }]),
                platform_counts: Some(counts.clone()),
                runtimes_stable: Some(vec![rt.clone()]),
                runtimes_dev: None,
            })
            .unwrap();
        let _ = s.poll();
        assert_eq!(s.browse_items().len(), 2);
        assert_eq!(s.browse_items()[0].repo, "cached-hero");
        assert_eq!(s.browse_items()[1].repo, "cached-hit");
        assert_eq!(s.hero_items().len(), 1);
        assert_eq!(s.hero_items()[0].repo, "cached-hero");
        assert_eq!(s.platform_counts, counts);
        assert_eq!(s.runtime_catalog.ready().unwrap()[0].id, rt.id);

        // An offline refresh failure keeps the cached browse page and hero list on screen.
        let key = s.active_browse_key().unwrap();
        let seq = s.catalog_seq;
        s.send.send(Done::Browse { seq, key, append: false, result: Err(Error::Offline) }).unwrap();
        s.send.send(Done::Hero { seq, result: Err(Error::Offline) }).unwrap();
        let _ = s.poll();
        assert_eq!(s.browse_items().len(), 2);
        assert_eq!(s.browse_items()[0].repo, "cached-hero");
        assert_eq!(s.browse_items()[1].repo, "cached-hit");
        assert_eq!(s.hero_items().len(), 1);
        assert_eq!(s.hero_items()[0].repo, "cached-hero");
    }

    #[test]
    fn revalidated_home_keeps_appended_pages_and_focus_but_only_for_the_matching_snapshot() {
        let mut s = front();
        s.browsing = true;
        s.section = StoreSection::Games;
        let key = s.active_browse_key().unwrap();
        assert_eq!(Storefront::query_for(key).sort, store::CatalogSort::Default);
        let seq = s.catalog_seq;
        let home = |tag: &str, revalidated| Done::HomeScreen {
            seq,
            key,
            home: Box::new(store::StoreHome {
                etag: Some(tag.into()),
                revalidated,
                featured: store::CatalogPage { gizlets: vec![card("first")], next_cursors: vec![Some("p2".into())] },
                hero: store::CatalogPage { gizlets: vec![Summary { hero: true, ..card("slide") }], next_cursors: vec![None] },
                counts: BTreeMap::from([("native".into(), 2)]),
            }),
        };
        s.send.send(home("one", false)).unwrap();
        s.poll();
        s.send.send(Done::Browse {
            seq, key, append: true,
            result: Ok(store::CatalogPage {
                gizlets: vec![Summary { fame: 999, ..card("second") }], next_cursors: vec![None],
            }),
        }).unwrap();
        s.poll();
        s.store_sel = 1;
        let revision = s.browse_rev;
        s.send.send(home("one", true)).unwrap();
        s.poll();
        assert_eq!(s.browse_rev, revision);
        assert_eq!(s.browse_focused_summary().unwrap().repo, "second");
        assert_eq!(s.browse_items()[0].repo, "first");
        assert_eq!(s.platform_counts["native"], 2);
        s.send.send(home("two", true)).unwrap();
        s.poll();
        assert_ne!(s.browse_rev, revision);
        assert_eq!(s.browse_items().len(), 1);
    }

    #[test]
    fn hero_pages_include_late_entries_and_keep_retry_reachable() {
        let query = Storefront::hero_query();
        assert_eq!(query.hero, Some(true));
        assert_eq!(query.awesome, None);
        let mut s = front();
        let mut calls = 0;
        let page = Storefront::load_hero_pages(|cursors| {
            calls += 1;
            if calls == 1 {
                assert!(cursors.is_none());
                return Ok(store::CatalogPage {
                    gizlets: (1..=50).map(|n| Summary { hero: true, fame: n, ..card(&format!("h{n}")) }).collect(),
                    next_cursors: vec![None, Some("page two".into())],
                });
            }
            assert_eq!(cursors.unwrap(), &[None, Some("page two".into())]);
            Ok(store::CatalogPage {
                gizlets: vec![
                    Summary { hero: true, downloads: 1200, ..card("leader") },
                    Summary { hero: true, ..card("H1") },
                    card("unmarked"),
                ],
                next_cursors: vec![None, None],
            })
        }).unwrap();
        assert_eq!(calls, 2);
        assert!(!page.has_more());
        s.set_hero_items(page.gizlets);
        assert_eq!(s.hero_items().len(), 51);
        assert_eq!(s.hero_items()[0].repo, "h1", "preserve the server rank even when Fame is lower");
        assert!(s.hero_items().iter().any(|g| g.repo == "leader"));
        // Featured 3D shelf exposes all 51 curated hero items even if the awesome fallback fetch fails offline.
        let key = s.active_browse_key().unwrap();
        s.send.send(Done::Browse { seq: s.catalog_seq, key, append: false, result: Err(Error::Offline) }).unwrap();
        let _ = s.poll();
        assert_eq!(s.browse_cell_count(), 51);
        assert_eq!(s.browse_focused_summary().unwrap().repo, "h1");
        assert!(matches!(s.browse_status(), CatalogStatus::Ready { .. }));
    }

    #[test]
    fn incomplete_hero_pages_do_not_replace_the_cache() {
        let partial = || store::CatalogPage { gizlets: vec![card("first")], next_cursors: vec![Some("same".into())] };
        assert!(Storefront::load_hero_pages(|_| Ok(partial())).is_err());
        let result = Storefront::load_hero_pages(|cursor| if cursor.is_none() { Ok(partial()) } else { Err(Error::Offline) });
        assert!(matches!(result, Err(Error::Offline)));
    }

    #[test]
    fn gizlets_hero_is_independent_of_awesome_and_falls_back_when_empty() {
        let mut s = front();
        s.browsing = true;
        s.set_clock(10.0);
        let make = |repo: &str, fame: u64, downloads: u64, cover: &str| -> Summary {
            serde_json::from_value(serde_json::json!({
                "repo": repo,
                "id": format!("dev.hero.{repo}"),
                "name": repo,
                "kind": "app",
                "category": "game",
                "fame": fame,
                "downloads": downloads,
                "hero": true,
                "device_cover_url": cover,
                "device_icon_url": format!("{cover}.icon.png"),
            }))
            .unwrap()
        };
        let heroes = vec![
            make("h1", 10, 500, "https://gizlet.io/h1.png"),
            make("h2", 400, 50, "https://gizlet.io/h2.png"),
            make("h3", 200, 900, "https://gizlet.io/h3.png"),
            make("h4", 50, 300, "https://gizlet.io/h4.png"),
            make("h5", 300, 100, "https://gizlet.io/h5.png"),
            make("h6", 100, 700, "https://gizlet.io/h6.png"),
        ];
        let seq = s.catalog_seq;
        // Deliver 6 hero items while awesome browse list is still empty: Featured 3D shelf renders all 6 with no horizontal banner.
        s.send.send(Done::Hero { seq, result: Ok(heroes) }).unwrap();
        let _ = s.poll();
        assert!(!s.browse_shows_hero(0));
        assert_eq!(s.browse_items().len(), 6);
        assert_eq!(s.browse_cell_count(), 6);
        let featured_order: Vec<&str> = s.browse_items().iter().map(|g| g.repo.as_str()).collect();
        assert_eq!(featured_order, ["h1", "h2", "h3", "h4", "h5", "h6"]);
        assert_eq!(s.browse_focused_summary().unwrap().repo, "h1");

        // 16:9 cover art preloading covers focused card and neighbors on Featured 3D shelf.
        let wanted = s.visible_art_urls();
        assert!(wanted.iter().any(|u| u.ends_with("/h1.png")));
        assert!(wanted.iter().any(|u| u.ends_with("/h2.png")));
        assert!(wanted.iter().any(|u| u.ends_with("/h6.png")));

        // The downloads list has neither a banner nor its extra selection slot.
        s.section = StoreSection::Downloads;
        assert!(s.hero_items().is_empty());
        assert_eq!(s.browse_cell_count(), 0);
        s.section = StoreSection::Featured;

        // Clearing hero items falls back cleanly to awesome picks (up to 8) on Featured shelf.
        let key = s.active_browse_key().unwrap();
        s.send
            .send(Done::Browse {
                seq,
                key,
                append: false,
                result: Ok(store::CatalogPage {
                    gizlets: vec![card("b1"), card("b2"), card("b3"), card("b4")],
                    next_cursors: vec![None],
                }),
            })
            .unwrap();
        s.send.send(Done::Hero { seq, result: Ok(Vec::new()) }).unwrap();
        let _ = s.poll();
        let fallback: Vec<&str> = s.browse_items().iter().map(|g| g.repo.as_str()).collect();
        assert_eq!(fallback, ["b1", "b2", "b3", "b4"]);
    }

    #[test]
    fn manual_refresh_ignores_spam_and_runs_cooldown_fake_spin_with_matching_duration() {
        let mut s = front();
        s.disable_network_for_test();
        s.browsing = true;
        s.section = StoreSection::Games;
        let key = s.active_browse_key().unwrap();
        s.seed_browse_for_test(vec![card("g1")]);
        s.set_clock(100.0);

        // 1. First Y press runs a real refresh and blocks duplicate presses while active.
        assert!(s.trigger_manual_refresh(), "cold Y press starts real refresh");
        assert!(s.is_manual_refreshing());
        assert!(s.loading());
        assert!(s.has_poll_work());
        assert!(s.browse_in_flight.contains(&key), "real refresh dispatches network browse");
        assert!(!s.trigger_manual_refresh(), "pressing Y while already refreshing is ignored");

        // Network finishes at 101.15 s (1.15 s real duration) -> completes immediately since >= 0.85 s min.
        s.set_clock(101.15);
        s.send
            .send(Done::Browse {
                seq: s.catalog_seq,
                key,
                append: false,
                result: Ok(store::CatalogPage { gizlets: vec![card("g1")], next_cursors: vec![None] }),
            })
            .unwrap();
        let _ = s.poll();
        assert!(!s.is_manual_refreshing(), "real refresh settles once network finishes past min duration");

        // 2. Pressing Y again 3 s later (within 20 s cooldown) triggers a fake refresh with zero network I/O.
        s.set_clock(104.0);
        assert!(s.trigger_manual_refresh(), "cooldown Y press starts indistinguishable fake refresh");
        assert!(s.is_manual_refreshing());
        assert!(!s.browse_in_flight.contains(&key), "fake refresh must not issue network request");
        assert!(!s.trigger_manual_refresh(), "pressing Y during fake refresh is ignored");

        // Still spinning at +0.9 s, finishes cleanly around +1.15 s (matching measured real duration).
        s.set_clock(104.9);
        let _ = s.poll();
        assert!(s.is_manual_refreshing(), "fake refresh must still spin before matching real duration");
        s.set_clock(105.25);
        let _ = s.poll();
        assert!(!s.is_manual_refreshing(), "fake refresh finishes cleanly after matching duration");

        // 3. After the 20 s cooldown passes, pressing Y runs a real refresh again.
        s.set_clock(125.0);
        assert!(s.trigger_manual_refresh());
        assert!(s.browse_in_flight.contains(&key), "post-cooldown Y press runs real refresh");
    }

    #[test]
    fn detail_cache_reuses_recent_detail_and_updates_coalesce_within_fresh_window() {
        let mut s = front();
        s.set_clock(100.0);
        let detail: Detail = serde_json::from_value(serde_json::json!({
            "repo": "github.com/gizlet/cached-app",
            "id": "io.gizlet.cached_app",
            "name": "Cached App",
            "category": "game"
        }))
        .unwrap();
        let seq = s.detail_seq;
        s.send
            .send(Done::Detail {
                seq,
                community_rev: 0,
                repo: "github.com/gizlet/cached-app".into(),
                result: Ok(Box::new(detail)),
            })
            .unwrap();
        let _ = s.poll();

        s.open("github.com/gizlet/cached-app", None);
        assert!(matches!(s.detail.as_ref().unwrap().data, Load::Ready(_)));

        // Coalesce automatic update checks within UPDATES_FRESH.
        s.updates_asked = 1;
        s.send.send(Done::Updates(1, Ok(Vec::new()), None)).unwrap();
        let _ = s.poll();
        assert!(s.checked);
        let asked_before = s.updates_asked;
        s.set_clock(130.0);
        s.check_updates_if_stale();
        assert_eq!(s.updates_asked, asked_before);
        s.set_clock(170.0);
        s.check_updates_if_stale();
        assert_eq!(s.updates_asked, asked_before + 1);
    }

    #[test]
    fn has_poll_work_stays_true_when_scrolling_queues_uncached_art_after_idle() {
        let mut s = front();
        // Drain any startup preload work and clear job poll timers so Store is completely idle.
        s.next_job_poll = None;
        while s.work.try_recv().is_ok() {
            s.work_ready.fetch_sub(1, Ordering::AcqRel);
        }
        s.art_queue.clear();
        s.art_running = 0;

        let items: Vec<Summary> = (0..24)
            .map(|i| {
                serde_json::from_value(serde_json::json!({
                    "repo": format!("github.com/gizlet/app-{i}"),
                    "id": format!("io.gizlet.app{i}"),
                    "name": format!("App {i}"),
                    "device_icon_url": format!("https://example.invalid/icon-{i}.png"),
                }))
                .unwrap()
            })
            .collect();
        s.seed_browse_for_test(items);
        // Simulate having settled and drained all prior work while at top of list.
        s.art_queue.clear();
        s.art_running = 0;
        assert!(!s.has_poll_work(), "idle Store with empty art_queue should not poll");

        // User scrolls down to uncached rows after the Store became idle: want_shown() queues art.
        s.store_sel = 20;
        s.want_shown();
        assert!(!s.art_queue.is_empty(), "scrolling to uncached items must queue artwork URLs");
        assert!(
            s.has_poll_work(),
            "queued artwork must keep Store::has_poll_work() true so App::update_store() pumps it"
        );
    }

    #[test]
    fn detail_cache_is_scoped_to_account_and_stale_runtime_replies_do_not_interrupt_poll() {
        let mut s = front();
        s.set_clock(100.0);
        let detail: Detail = serde_json::from_value(serde_json::json!({
            "repo": "github.com/Gizlet/Private-App",
            "id": "io.gizlet.private_app",
            "name": "Private App",
            "category": "game"
        }))
        .unwrap();
        let old_seq = s.detail_seq;
        s.send
            .send(Done::Detail {
                seq: old_seq,
                community_rev: 0,
                repo: "github.com/Gizlet/Private-App".into(),
                result: Ok(Box::new(detail.clone())),
            })
            .unwrap();
        let _ = s.poll();

        // Case-insensitive cache hit.
        s.open("github.com/gizlet/private-app", None);
        assert!(matches!(s.detail.as_ref().unwrap().data, Load::Ready(_)));

        // A Ready → Ready refresh can remove the selected screenshot and QR link.
        let revision = s.detail_revision;
        let view = s.detail.as_mut().unwrap();
        view.focus = DetailFocus::Shots(2);
        view.viewer = Some(2);
        view.qr = Some(7);
        s.send.send(Done::Detail {
            seq: old_seq, community_rev: 0, repo: view.repo.clone(), result: Ok(Box::new(detail.clone())),
        }).unwrap();
        s.poll();
        assert_ne!(s.detail_revision, revision);
        let view = s.detail.as_ref().unwrap();
        assert_eq!(view.focus, DetailFocus::About);
        assert!(view.viewer.is_none() && view.qr.is_none());

        // sign_out clears both the visible detail and the cache, ignoring older replies.
        s.sign_out();
        assert!(s.detail_cache.is_empty());
        assert!(s.detail.as_ref().unwrap().summary().is_none());
        s.send
            .send(Done::Detail {
                seq: old_seq,
                community_rev: 0,
                repo: "github.com/gizlet/private-app".into(),
                result: Ok(Box::new(detail.clone())),
            })
            .unwrap();
        let _ = s.poll();
        assert!(s.detail_cache.is_empty(), "stale pre-sign-out detail reply must be ignored");

        // forget_account also clears detail_cache.
        let new_seq = s.detail_seq;
        s.send
            .send(Done::Detail {
                seq: new_seq,
                community_rev: 0,
                repo: "github.com/gizlet/private-app".into(),
                result: Ok(Box::new(detail)),
            })
            .unwrap();
        let _ = s.poll();
        assert!(!s.detail_cache.is_empty());
        s.forget_account();
        assert!(s.detail_cache.is_empty());

        // Done::RuntimeCatalog with mismatched channel continues draining poll() and keeps pending=true.
        s.runtime_catalog_channel = Channel::Dev;
        s.runtime_catalog_pending = true;
        let seq = s.catalog_seq;
        s.send
            .send(Done::RuntimeCatalog { seq, channel: Channel::Stable, result: Ok(Vec::new()) })
            .unwrap();
        s.send
            .send(Done::PlatformCounts { seq, result: Ok(BTreeMap::from([("nes".into(), 9)])) })
            .unwrap();
        let _ = s.poll();
        assert!(
            s.runtime_catalog_pending,
            "mismatched RuntimeCatalog channel must not clear runtime_catalog_pending"
        );
        assert_eq!(
            s.platform_counts.get("nes"),
            Some(&9),
            "mismatched RuntimeCatalog must continue instead of returning early"
        );

        // Store::Updates checking state reports loading() = true when empty.
        s.section = StoreSection::Updates;
        s.app_update_cards.clear();
        s.checking = true;
        assert!(s.loading(), "Updates checking with empty list must animate spinner");
        s.send.send(Done::Updates(s.updates_asked, Err(Error::Offline), None)).unwrap();
        s.poll();
        assert!(matches!(s.browse_status(), CatalogStatus::Failed(Error::Offline)));
    }

    #[test]
    fn stale_snapshots_preserve_unacknowledged_jobs_and_keep_polling() {
        let mut s = front();
        for name in ["first", "second"] {
            let summary = card(name);
            let job = Job::from(&Request {
                repo: summary.repo.clone(), id: summary.id.clone(), name: name.into(),
                operation: Operation::Install(Kind::App), channel: None,
            });
            s.job_summaries.insert(job.id.clone(), summary);
            s.queue.push(job.clone());
            s.pending_submissions.push_back(vec![job]);
        }
        let empty = || Snapshot { active: None, waiting: Vec::new(), finished: Vec::new() };
        let now = Instant::now() + Duration::from_secs(30);
        let mut notes = Vec::new();
        s.apply_snapshot(empty(), None, now, &mut notes);
        assert_eq!(s.queue.len(), 2);
        assert_eq!(s.job_summaries.len(), 2);
        assert!(s.next_job_poll.is_some(), "unacknowledged jobs must keep job polling scheduled");
        assert!(!s.has_state_poll_work(), "future job poll must not busy-spin every frame");
        s.pending_submissions.pop_front();
        s.apply_snapshot(empty(), None, now, &mut notes);
        assert_eq!(s.queue.len(), 1);
        assert_eq!(s.queue[0].id, "dev.second");
        assert!(s.job_summaries.contains_key("dev.second"));
        s.pending_submissions.pop_front();
        s.apply_snapshot(empty(), None, now, &mut notes);
        assert!(s.job_summaries.is_empty());
        assert!(s.next_job_poll.is_none());
        assert!(!s.has_poll_work());
    }

    #[test]
    fn the_launchers_card_asks_for_the_launcher_tag_on_no_platform() {
        let launcher_plat = crate::assets::PLATFORMS.iter().position(|p| p.key == LAUNCHER_CARD).unwrap();
        assert_eq!(crate::assets::PLATFORMS[launcher_plat - 1].key, "service", "it follows Gizlet and Services");
        let key = |kind, tags_mask| BrowseKey { section: StoreSection::Platforms, platform: Some(LAUNCHER_CARD), kind, tags_mask };
        let q = Storefront::query_for(key(StoreKind::All, 0));
        assert_eq!((q.kind.as_deref(), q.category.as_deref(), q.platform.as_deref()), (Some("app"), Some("app"), None));
        assert_eq!(q.tags, ["launcher"]);
        assert_eq!(q.awesome, Some(true));
        // Other tags would OR in more apps, so the card keeps to its own.
        assert_eq!(Storefront::query_for(key(StoreKind::App, StoreKind::App.tag_mask())).tags, ["launcher"]);
        assert!(!Storefront::is_contradictory(key(StoreKind::All, 0)));
        assert!(!Storefront::is_contradictory(key(StoreKind::App, 0)));
        assert!(Storefront::is_contradictory(key(StoreKind::Game, 0)));
        assert!(Storefront::is_contradictory(key(StoreKind::Service, 0)));
        let mut s = front();
        s.select_platform(Some(launcher_plat));
        assert!(s.on_launcher_card());
        s.select_platform(Some(0));
        assert!(!s.on_launcher_card());
        let native = Storefront::query_for(BrowseKey { platform: Some("native"), ..key(StoreKind::All, 0) });
        assert_eq!((native.platform.as_deref(), native.tags.len()), (Some("native"), 0));
    }

    #[test]
    fn store_primary_categories_query_awesome_and_select_all_keeps_non_awesome_roms() {
        let mk = |repo: &str, kind: &str, category: Option<&str>, platform: Option<&str>, tags: &[&str], awesome: bool, curated: bool| -> Summary {
            serde_json::from_value(serde_json::json!({
                "id": format!("dev.test.{repo}"),
                "repo": repo,
                "name": repo,
                "kind": kind,
                "category": category,
                "platform": platform,
                "tags": tags,
                "awesome": awesome,
                "curated": curated,
            }))
            .unwrap()
        };

        // 1. All 4 primary curated Store sections query `awesome = Some(true)` with exact filters.
        let key = |section| BrowseKey { section, platform: None, kind: StoreKind::All, tags_mask: 0 };
        let q_games = Storefront::query_for(key(StoreSection::Games));
        assert_eq!((q_games.awesome, q_games.kind.as_deref(), q_games.category.as_deref()), (Some(true), Some("app"), Some("game")));
        let q_apps = Storefront::query_for(key(StoreSection::Apps));
        assert_eq!((q_apps.awesome, q_apps.kind.as_deref(), q_apps.category.as_deref()), (Some(true), Some("app"), Some("app")));
        let q_svcs = Storefront::query_for(key(StoreSection::Services));
        assert_eq!((q_svcs.awesome, q_svcs.kind.as_deref(), q_svcs.category.as_deref()), (Some(true), Some("service"), None));
        let q_launch = Storefront::query_for(key(StoreSection::Launchers));
        assert_eq!((q_launch.awesome, q_launch.kind.as_deref(), q_launch.category.as_deref()), (Some(true), Some("app"), Some("app")));
        assert_eq!(q_launch.tags, ["launcher"]);

        // 2. Apps excludes launcher-tagged apps; Launchers keeps only its own.
        let mut apps_page = store::CatalogPage {
            gizlets: vec![
                mk("plain-app", "app", Some("app"), Some("native"), &["utility"], true, true),
                mk("custom-launcher", "app", Some("app"), Some("native"), &["launcher"], true, true),
            ],
            next_cursors: Vec::new(),
        };
        let mut launchers_page = apps_page.clone();
        Storefront::filter_gizlets(key(StoreSection::Apps), &mut apps_page);
        assert_eq!(apps_page.gizlets.iter().map(|g| g.repo.as_str()).collect::<Vec<_>>(), ["plain-app"]);
        Storefront::filter_gizlets(key(StoreSection::Launchers), &mut launchers_page);
        assert_eq!(launchers_page.gizlets.iter().map(|g| g.repo.as_str()).collect::<Vec<_>>(), ["custom-launcher"]);

        let mk_local = |repo: &str, kind: &str, category: Option<&str>, platform: Option<&str>, tags: &[&str], awesome: bool, curated: bool, requires_local_assets: bool| -> Summary {
            serde_json::from_value(serde_json::json!({
                "id": format!("dev.test.{repo}"),
                "repo": repo,
                "name": repo,
                "kind": kind,
                "category": category,
                "platform": platform,
                "tags": tags,
                "awesome": awesome,
                "curated": curated,
                "requires_local_assets": requires_local_assets,
            }))
            .unwrap()
        };

        // 3. Select (`StoreSection::All`) queries `awesome = None` and hides runtimes
        //    and local-asset packages (managed in My ROMs), while keeping
        //    self-contained port and retro homebrew games discoverable in Store.
        let all_key = BrowseKey { section: StoreSection::All, platform: None, kind: StoreKind::All, tags_mask: 0 };
        let q_all = Storefront::query_for(all_key);
        assert_eq!((q_all.awesome, q_all.kind.as_deref(), q_all.category.as_deref()), (None, None, None));
        let mut all_page = store::CatalogPage {
            gizlets: vec![
                mk_local("native-game", "app", Some("game"), Some("native"), &[], true, true, false),
                mk_local("native-app", "app", Some("app"), Some("native"), &[], true, true, false),
                mk_local("svc", "service", None, None, &[], true, true, false),
                mk_local("rom-shell", "app", Some("game"), Some("gba"), &[], false, false, true),
                mk_local("port-game", "app", Some("game"), Some("port"), &[], false, false, false),
                mk_local("port-local", "app", Some("game"), Some("port"), &[], false, false, true),
                mk_local("nes-homebrew", "app", Some("game"), Some("nes"), &[], true, false, false),
                mk_local("pm-game", "app", Some("game"), Some("portmaster"), &[], false, false, true),
                mk_local("runtime-rag", "runtime", None, None, &[], false, false, false),
            ],
            next_cursors: Vec::new(),
        };
        Storefront::filter_gizlets(all_key, &mut all_page);
        let repos: Vec<&str> = all_page.gizlets.iter().map(|g| g.repo.as_str()).collect();
        assert_eq!(
            repos,
            ["native-game", "native-app", "svc", "port-game", "nes-homebrew"],
            "Select All must keep self-contained port & retro games discoverable while excluding local-asset apps and runtimes"
        );

        let games_key = BrowseKey { section: StoreSection::Games, platform: None, kind: StoreKind::All, tags_mask: 0 };
        let mut games_page = store::CatalogPage {
            gizlets: vec![
                mk_local("native-game", "app", Some("game"), Some("native"), &[], true, true, false),
                mk_local("port-game", "app", Some("game"), Some("port"), &[], true, false, false),
                mk_local("nes-homebrew", "app", Some("game"), Some("nes"), &[], true, false, false),
                mk_local("nes-rom", "app", Some("game"), Some("nes"), &[], true, false, true),
                mk_local("port-local", "app", Some("game"), Some("port"), &[], true, false, true),
            ],
            next_cursors: Vec::new(),
        };
        Storefront::filter_gizlets(games_key, &mut games_page);
        let game_repos: Vec<&str> = games_page.gizlets.iter().map(|g| g.repo.as_str()).collect();
        assert_eq!(game_repos, ["native-game", "port-game", "nes-homebrew"]);
    }

    #[test]
    fn visible_art_requests_scales_with_grid_cols_density() {
        let mut s = front();
        let mut items = Vec::new();
        for i in 0..24 {
            let mut g = card(&format!("g{i}"));
            g.device_icon_url = Some(format!("https://example.invalid/icon-{i}.png"));
            items.push(g);
        }
        s.browsing = true;
        s.section = StoreSection::Platforms;
        s.store_platform = Some(0);
        let key = s.active_browse_key().unwrap();
        s.browse_cache.insert(
            key,
            BrowseEntry {
                state: Load::Ready(items),
                next_cursors: Vec::new(),
                loading_more: false,
                drain_pages: 0,
                fetched_at: 0.0,
                more_retry_after: 0.0,
            },
        );
        s.store_sel = 0;

        s.grid_cols = 4;
        let urls4 = s.visible_art_urls();
        assert_eq!(urls4.len(), 12, "4-col grid requests 3 rows (12 items)");

        s.grid_cols = 6;
        let urls6 = s.visible_art_urls();
        assert_eq!(urls6.len(), 18, "6-col grid requests 3 rows (18 items)");
        assert!(urls6.iter().any(|u| u == "https://example.invalid/icon-17.png"));
    }

    #[test]
    fn art_completion_uses_art_channel_without_marking_state_or_roms_changed() {
        let mut s = front();
        // Drain the initial startup job poll so `next_job_poll` settles to idle.
        let _ = s.poll();
        let url = "https://gizlet.io/rom-cover.png";
        s.want_external_art(vec![(url.to_string(), 0)]);
        assert!(s.has_art_poll_work());
        assert!(!s.has_state_poll_work());

        let path = s.store.cache_path(url);
        s.send.send(Done::Art(url.into(), Ok(path.clone()))).unwrap();
        assert!(s.has_art_poll_work());
        assert!(!s.has_state_poll_work(), "Done::Art must stay off the state channel");

        let (notes, changes) = s.poll_with_search_changes(&DenseListSearchState::default(), Language::En);
        assert!(notes.is_empty());
        assert!(changes.any, "art completion must report any=true so UI redraws");
        assert!(!changes.state, "pure art completion must not mark state=true");
        assert!(!changes.roms_affected, "pure art completion must not mark roms_affected=true");
        assert_eq!(s.art_path(Some(url)), Some(&path));
    }

    #[test]
    fn external_art_queue_prunes_stale_and_survives_background_store_rebuild() {
        let mut s = front();
        s.want_external_art(vec![
            ("https://gizlet.io/rom-a.png".into(), 0),
            ("https://gizlet.io/rom-b.png".into(), 1),
        ]);
        assert_eq!(s.art_queue.len(), 2);

        // Background Store update check triggers `rebuild()`, which must not wipe My ROMs art.
        s.send.send(Done::Updates(s.updates_asked, Ok(Vec::new()), None)).unwrap();
        let (_, changes) = s.poll_with_search_changes(&DenseListSearchState::default(), Language::En);
        assert!(changes.state);
        assert!(!changes.roms_affected);
        assert!(s.art_queue.iter().any(|u| u == "https://gizlet.io/rom-a.png") || s.art_running > 0);

        // Replacing external art set drops stale URLs immediately.
        s.art_running = ART_AT_ONCE;
        s.want_external_art(vec![("https://gizlet.io/rom-c.png".into(), 0)]);
        assert_eq!(s.art_queue, ["https://gizlet.io/rom-c.png"]);

        // Clearing external art drops all unstarted ROM downloads.
        s.want_external_art(Vec::new());
        assert!(s.art_queue.is_empty());
    }

    #[test]
    fn job_progress_tick_does_not_mark_state_or_roms_and_avoids_busy_spin() {
        let mut s = front();
        let make_job = |bytes: u64| Job {
            repo: "github.com/gizlet/contra".into(),
            id: "io.gizlet.contra".into(),
            name: "Contra".into(),
            removing: false,
            can_cancel: true,
            cancelling: false,
            progress: Some(Progress::Downloading(bytes, 1000)),
            switching: None,
            kind: Some(Kind::App),
            unpacking: false,
        };
        let mut notes = Vec::new();
        let now = Instant::now();
        let c1 = s.apply_snapshot(
            Snapshot { active: Some(make_job(100)), waiting: Vec::new(), finished: Vec::new() },
            None,
            now,
            &mut notes,
        );
        assert!(c1.any && c1.state && c1.roms_affected, "starting a job must mark state and roms_affected");
        assert!(s.busy());
        assert!(
            !s.has_state_poll_work(),
            "active download between 350 ms job polls must not spin App::update_store() at 60 Hz"
        );

        let c2 = s.apply_snapshot(
            Snapshot { active: Some(make_job(500)), waiting: Vec::new(), finished: Vec::new() },
            None,
            now,
            &mut notes,
        );
        assert!(c2.any, "progress tick updates download overlay");
        assert!(!c2.state, "pure byte-progress tick must not trigger full refocus/filter reflow");
        assert!(!c2.roms_affected, "progress tick for the same job ID must not rebuild My ROMs");
    }

    #[test]
    fn failed_art_backs_off_exponentially_and_caps() {
        let mut s = front();
        let url = "https://gizlet.io/missing-rom-icon.png";
        let expected_delays = [3.0, 6.0, 12.0, 24.0, 48.0, 60.0, 60.0];
        let mut t = 10.0;
        for delay in expected_delays {
            s.set_clock(t);
            s.want(url);
            assert!(s.art_queue.iter().any(|q| q == url), "should queue at t={t}");
            // Simulate worker picking up and failing the URL.
            s.art_queue.clear();
            s.art_running = 1;
            if let Some(req) = s.art_requests.get_mut(url) {
                req.queued = false;
                req.in_flight = true;
            }
            s.send.send(Done::Art(url.into(), Err(Error::Offline))).unwrap();
            let _ = s.poll();
            assert!(matches!(s.art.get(url), Some(Art::Failed)));
            let retry_at = s.art_requests[url].retry_after.expect("retry_after set");
            assert!(
                (retry_at - (t + delay)).abs() < 1e-6,
                "expected backoff {delay}s, got {}s",
                retry_at - t
            );
            // Calling want() before backoff expires must stay silent.
            s.set_clock(t + delay - 0.1);
            s.want(url);
            assert!(s.art_queue.is_empty());
            t += delay;
        }
    }

    #[test]
    fn disable_network_for_test_suppresses_background_spawns() {
        let mut s = front();
        s.disable_network_for_test();
        s.browsing = true;
        s.section = StoreSection::All;
        let key = s.active_browse_key().unwrap();

        s.ensure_browse(true);
        s.want("https://gizlet.io/icon.png");
        s.pump_art();
        assert_eq!(s.art_running, 0, "disabled network must not start art workers");

        std::thread::sleep(std::time::Duration::from_millis(50));
        assert_eq!(
            s.work_ready.load(Ordering::Acquire),
            0,
            "disabled network must not deliver background state replies"
        );
        assert_eq!(
            s.art_ready.load(Ordering::Acquire),
            0,
            "disabled network must not deliver background art replies"
        );
        assert!(s.work.try_recv().is_err(), "work channel must stay empty");
        assert!(s.art_rx.try_recv().is_err(), "art channel must stay empty");

        // Synthetic test replies sent directly into `s.send` must still be received.
        s.send
            .send(Done::Browse {
                seq: s.catalog_seq,
                key,
                append: false,
                result: Ok(store::CatalogPage {
                    gizlets: vec![card("local-one")],
                    next_cursors: vec![None],
                }),
            })
            .unwrap();
        let _ = s.poll();
        assert!(matches!(s.browse_status(), CatalogStatus::Ready { .. }));
        assert_eq!(s.browse_items().len(), 1);
    }

    #[test]
    fn community_focus_remembers_column_and_skips_web_hidden_gizlets() {
        let mut s = front();
        s.disable_network_for_test();
        s.open("github.com/o/normal", Some(card("github.com/o/normal")));
        s.move_detail(Action::Down, 1);
        assert_eq!(s.detail.as_ref().unwrap().focus, DetailFocus::Community(0));
        s.move_detail(Action::Right, 1);
        s.move_detail(Action::Right, 1);
        s.move_detail(Action::Right, 1); // clamps at 2
        assert_eq!(s.detail.as_ref().unwrap().focus, DetailFocus::Community(2));
        s.move_detail(Action::Down, 1);
        assert_eq!(s.detail.as_ref().unwrap().focus, DetailFocus::About);
        s.move_detail(Action::Up, 1);
        assert_eq!(s.detail.as_ref().unwrap().focus, DetailFocus::Community(2), "restores remembered column");

        // Unpublished / blocked gizlet skips Community and CommentsTeaser completely.
        let mut hidden: Summary = card("github.com/o/hidden");
        hidden.visibility = "unpublished".into();
        s.open("github.com/o/hidden", Some(hidden));
        assert!(!s.detail.as_ref().unwrap().community_enabled());
        s.move_detail(Action::Down, 1);
        assert_eq!(s.detail.as_ref().unwrap().focus, DetailFocus::About);
        s.move_detail(Action::Down, 1);
        assert_eq!(s.detail.as_ref().unwrap().focus, DetailFocus::About);
    }

    #[test]
    fn optimistic_like_rolls_back_on_error_and_handles_session_expiry() {
        let mut s = front();
        s.disable_network_for_test();
        s.account = Some(Account {
            origin: "https://gizlet.io".into(),
            user_id: "u1".into(),
            name: "Mae".into(),
            email: String::new(),
            expires_at: None,
        });
        let mut c = card("github.com/o/a");
        c.likes = 5;
        s.open("github.com/o/a", Some(c));

        // While initial likes list is unknown, toggle_like waits instead of guessing false.
        assert_eq!(s.toggle_like(), None);
        s.liked_repos = Some(HashSet::new());

        assert_eq!(s.toggle_like(), Some(true));
        assert!(s.is_liked("github.com/o/a"));
        assert_eq!(s.detail.as_ref().unwrap().summary().unwrap().likes, 6);
        assert!(s.detail.as_ref().unwrap().like_pending);

        // Non-401 error rolls back optimistic like and count.
        s.send
            .send(Done::Liked {
                community_seq: s.community_seq,
                seq: s.like_seq,
                repo: "github.com/o/a".into(),
                prev_liked: false,
                prev_likes: 5,
                result: Err(Error::Offline),
            })
            .unwrap();
        let (notes, _) = s.poll();
        assert!(!s.is_liked("github.com/o/a"));
        assert_eq!(s.detail.as_ref().unwrap().summary().unwrap().likes, 5);
        assert!(!s.detail.as_ref().unwrap().like_pending);
        assert!(matches!(notes.as_slice(), [Note::CommunityFailed(Error::Offline)]));

        // 401 rolls back, forgets account, and emits Note::SessionExpired.
        assert_eq!(s.toggle_like(), Some(true));
        s.send
            .send(Done::Liked {
                community_seq: s.community_seq,
                seq: s.like_seq,
                repo: "github.com/o/a".into(),
                prev_liked: false,
                prev_likes: 5,
                result: Err(Error::Api { status: 401, code: "unauthorized".into(), message: "expired".into() }),
            })
            .unwrap();
        let (notes, _) = s.poll();
        assert!(s.account.is_none());
        assert!(!s.is_liked("github.com/o/a"));
        assert!(matches!(notes.as_slice(), [Note::SessionExpired]));
    }

    #[test]
    fn concurrent_like_toggles_across_repos_preserve_independent_rollback() {
        let mut s = front();
        s.disable_network_for_test();
        s.account = Some(Account {
            origin: "https://gizlet.io".into(),
            user_id: "u1".into(),
            name: "Mae".into(),
            email: String::new(),
            expires_at: None,
        });
        s.liked_repos = Some(HashSet::new());

        let mut a = card("github.com/o/a");
        a.likes = 3;
        s.open("github.com/o/a", Some(a));
        assert_eq!(s.toggle_like(), Some(true));
        let seq_a = s.like_seq;
        let cseq = s.community_seq;

        let mut b = card("github.com/o/b");
        b.likes = 7;
        s.open("github.com/o/b", Some(b));
        assert_eq!(s.toggle_like(), Some(true));
        let seq_b = s.like_seq;
        assert_ne!(seq_a, seq_b);

        // Repo A fails after Repo B was toggled -> Repo A MUST still roll back cleanly.
        s.send
            .send(Done::Liked {
                community_seq: cseq,
                seq: seq_a,
                repo: "github.com/o/a".into(),
                prev_liked: false,
                prev_likes: 3,
                result: Err(Error::Offline),
            })
            .unwrap();
        s.send
            .send(Done::Liked {
                community_seq: cseq,
                seq: seq_b,
                repo: "github.com/o/b".into(),
                prev_liked: false,
                prev_likes: 7,
                result: Ok(store::LikeState { repo: "github.com/o/b".into(), liked: true, likes: 8 }),
            })
            .unwrap();
        let _ = s.poll();
        assert!(!s.is_liked("github.com/o/a"), "repo A must roll back even after repo B toggled");
        assert!(s.is_liked("github.com/o/b"), "repo B remains liked");
    }

    #[test]
    fn older_comments_get_cannot_overwrite_newly_posted_comment() {
        let mut s = front();
        s.disable_network_for_test();
        s.account = Some(Account {
            origin: "https://gizlet.io".into(),
            user_id: "u1".into(),
            name: "Mae".into(),
            email: String::new(),
            expires_at: None,
        });
        s.open("github.com/o/a", Some(card("github.com/o/a")));
        assert!(s.open_comments("Demo".into(), false));
        let stale_get_seq = s.comments_seq;

        let posted = store::Comment {
            id: 500,
            parent_id: None,
            author: store::CommentAuthor { name: "Mae".into(), ..Default::default() },
            body: Some("Brand new".into()),
            deleted: false,
            created_at: "2026-12-31T01:00:00Z".into(),
            replies: Vec::new(),
        };
        s.send
            .send(Done::CommentPosted {
                seq: s.community_seq,
                repo: "github.com/o/a".into(),
                parent_id: None,
                result: Ok(posted),
            })
            .unwrap();
        let _ = s.poll();
        assert_eq!(s.comments.as_ref().unwrap().comments.ready().unwrap()[0].id, 500);

        // Older GET returning empty list arrives after POST -> must be discarded!
        s.send
            .send(Done::CommentsPage {
                seq: stale_get_seq,
                repo: "github.com/o/a".into(),
                append: false,
                result: Ok(store::CommentsPage {
                    repo: "github.com/o/a".into(),
                    count: 0,
                    comments: Vec::new(),
                    next_cursor: None,
                }),
            })
            .unwrap();
        let _ = s.poll();
        assert_eq!(s.comments.as_ref().unwrap().comments.ready().unwrap().len(), 1);
        assert_eq!(s.comments.as_ref().unwrap().comments.ready().unwrap()[0].id, 500);
    }

    #[test]
    fn deletion_resets_loading_more_and_other_repo_deletion_preserves_open_fetch() {
        let mut s = front();
        s.disable_network_for_test();
        s.account = Some(Account {
            origin: "https://gizlet.io".into(),
            user_id: "u1".into(),
            name: "Mae".into(),
            email: String::new(),
            expires_at: None,
        });
        s.open("github.com/o/a", Some(card("github.com/o/a")));
        assert!(s.open_comments("A".into(), false));

        let c1 = store::Comment {
            id: 10,
            parent_id: None,
            author: store::CommentAuthor { name: "Mae".into(), ..Default::default() },
            body: Some("Hi".into()),
            deleted: false,
            created_at: "2026-12-31T01:00:00Z".into(),
            replies: Vec::new(),
        };
        s.send
            .send(Done::CommentsPage {
                seq: s.comments_seq,
                repo: "github.com/o/a".into(),
                append: false,
                result: Ok(store::CommentsPage {
                    repo: "github.com/o/a".into(),
                    count: 2,
                    comments: vec![c1],
                    next_cursor: Some("cursor-2".into()),
                }),
            })
            .unwrap();
        let _ = s.poll();
        s.load_more_comments();
        assert!(s.comments.as_ref().unwrap().loading_more);

        // Deleting a comment while loading_more is active resets loading_more so pagination stays usable.
        s.send
            .send(Done::CommentDeleted {
                seq: s.community_seq,
                repo: "github.com/o/a".into(),
                id: 10,
                result: Ok(()),
            })
            .unwrap();
        let _ = s.poll();
        assert!(!s.comments.as_ref().unwrap().loading_more);

        // Switch to repo B while initial fetch is in flight; delayed deletion for repo A must NOT drop B's fetch.
        s.open("github.com/o/b", Some(card("github.com/o/b")));
        assert!(s.open_comments("B".into(), false));
        let b_seq = s.comments_seq;
        s.send
            .send(Done::CommentDeleted {
                seq: s.community_seq,
                repo: "github.com/o/a".into(),
                id: 99,
                result: Ok(()),
            })
            .unwrap();
        let _ = s.poll();
        assert_eq!(s.comments_seq, b_seq, "other repo deletion must not invalidate open repo fetch");
        s.send
            .send(Done::CommentsPage {
                seq: b_seq,
                repo: "github.com/o/b".into(),
                append: false,
                result: Ok(store::CommentsPage {
                    repo: "github.com/o/b".into(),
                    count: 0,
                    comments: Vec::new(),
                    next_cursor: None,
                }),
            })
            .unwrap();
        let _ = s.poll();
        assert!(matches!(s.comments.as_ref().unwrap().comments, Load::Ready(_)));
    }

    #[test]
    fn leave_clears_comments_state_and_stops_loading_flag() {
        let mut s = front();
        s.disable_network_for_test();
        s.open("github.com/o/a", Some(card("github.com/o/a")));
        assert!(s.open_comments("A".into(), false));
        let stale_seq = s.comments_seq;
        assert!(s.loading(), "comments initial fetch marks Storefront loading");

        s.leave();
        assert!(s.comments.is_none());
        assert_ne!(s.comments_seq, stale_seq, "leave must invalidate outstanding comments requests");
        assert!(!s.loading(), "abandoned comments fetch must not keep Store pages repainting");

        // Stale response arriving after leave is discarded cleanly.
        s.send
            .send(Done::CommentsPage {
                seq: stale_seq,
                repo: "github.com/o/a".into(),
                append: false,
                result: Ok(store::CommentsPage {
                    repo: "github.com/o/a".into(),
                    count: 1,
                    comments: Vec::new(),
                    next_cursor: None,
                }),
            })
            .unwrap();
        let _ = s.poll();
        assert!(s.comments.is_none());
        assert!(!s.loading());
    }

    #[test]
    fn site_change_while_browsing_comments_reloads_comments_view() {
        let mut s = front();
        s.disable_network_for_test();
        s.open("github.com/o/a", Some(card("github.com/o/a")));
        assert!(s.open_comments("Demo".into(), true));
        let old_seq = s.comments_seq;

        s.site_changed(Some(10.0));
        let view = s.comments.as_ref().expect("comments view must be recreated for the new site");
        assert_eq!(view.repo, "github.com/o/a");
        assert_eq!(view.title, "Demo");
        assert!(view.from_teaser);
        assert!(matches!(view.comments, Load::Loading));
        assert_ne!(s.comments_seq, old_seq, "old site responses must be invalidated");

        // New site response populates the recreated comments view.
        s.send
            .send(Done::CommentsPage {
                seq: s.comments_seq,
                repo: "github.com/o/a".into(),
                append: false,
                result: Ok(store::CommentsPage {
                    repo: "github.com/o/a".into(),
                    count: 0,
                    comments: Vec::new(),
                    next_cursor: None,
                }),
            })
            .unwrap();
        let _ = s.poll();
        assert!(matches!(s.comments.as_ref().unwrap().comments, Load::Ready(_)));
    }

    #[test]
    fn comments_view_flattens_collapsed_threads_expands_posts_replies_and_deletes() {
        let mut s = front();
        s.disable_network_for_test();
        s.account = Some(Account {
            origin: "https://gizlet.io".into(),
            user_id: "u1".into(),
            name: "Mae".into(),
            email: String::new(),
            expires_at: None,
        });
        s.open("github.com/o/a", Some(card("github.com/o/a")));
        assert!(s.open_comments("Demo".into(), false));

        let mk_reply = |id: u64| store::Comment {
            id,
            parent_id: Some(1),
            author: store::CommentAuthor { name: format!("User{id}"), ..Default::default() },
            body: Some(format!("Reply {id}")),
            deleted: false,
            created_at: "2026-12-30T00:00:00Z".into(),
            replies: Vec::new(),
        };
        let thread = store::Comment {
            id: 1,
            parent_id: None,
            author: store::CommentAuthor { name: "Alice".into(), developer: true, ..Default::default() },
            body: Some("Root".into()),
            deleted: false,
            created_at: "2026-12-30T00:00:00Z".into(),
            replies: vec![mk_reply(2), mk_reply(3), mk_reply(4), mk_reply(5)],
        };
        s.send
            .send(Done::CommentsPage {
                seq: s.comments_seq,
                repo: "github.com/o/a".into(),
                append: false,
                result: Ok(store::CommentsPage {
                    repo: "github.com/o/a".into(),
                    count: 5,
                    comments: vec![thread],
                    next_cursor: None,
                }),
            })
            .unwrap();
        let _ = s.poll();

        // Collapsed: Compose + root + 2 visible replies + ExpandReplies(hidden=2) = 5 rows.
        let rows = s.comments.as_ref().unwrap().rows(true);
        assert_eq!(rows.len(), 5);
        assert!(matches!(rows[4], CommentRow::ExpandReplies { thread_id: 1, hidden: 2, .. }));

        // Expanding reveals all 4 replies: Compose + root + 4 replies = 6 rows.
        s.expand_comment_thread(1);
        let rows = s.comments.as_ref().unwrap().rows(true);
        assert_eq!(rows.len(), 6);

        // Posting a new reply appends it, records own ID, and emits CommentPosted { is_reply: true }.
        s.send
            .send(Done::CommentPosted {
                seq: s.community_seq,
                repo: "github.com/o/a".into(),
                parent_id: Some(1),
                result: Ok(mk_reply(6)),
            })
            .unwrap();
        let (notes, _) = s.poll();
        assert!(matches!(notes.as_slice(), [Note::CommentPosted { is_reply: true }]));
        assert!(s.comments.as_ref().unwrap().my_ids.contains(&6));
        assert_eq!(s.comments.as_ref().unwrap().comments.ready().unwrap()[0].replies.len(), 5);

        // Deleting root comment (which still has replies) marks deleted = true and hides root row.
        s.send
            .send(Done::CommentDeleted {
                seq: s.community_seq,
                repo: "github.com/o/a".into(),
                id: 1,
                result: Ok(()),
            })
            .unwrap();
        let (notes, _) = s.poll();
        assert!(matches!(notes.as_slice(), [Note::CommentDeleted]));
        assert!(s.comments.as_ref().unwrap().comments.ready().unwrap()[0].deleted);

        // Deleting a leaf reply removes it from the replies vector.
        s.send
            .send(Done::CommentDeleted {
                seq: s.community_seq,
                repo: "github.com/o/a".into(),
                id: 6,
                result: Ok(()),
            })
            .unwrap();
        let _ = s.poll();
        assert_eq!(s.comments.as_ref().unwrap().comments.ready().unwrap()[0].replies.len(), 4);
    }

    #[test]
    fn stale_my_rating_read_is_discarded_after_rating_mutation() {
        let mut s = front();
        s.disable_network_for_test();
        s.account = Some(Account {
            origin: "https://gizlet.io".into(),
            user_id: "u1".into(),
            name: "Mae".into(),
            email: String::new(),
            expires_at: None,
        });
        s.open("github.com/o/a", Some(card("github.com/o/a")));
        let stale_rating_seq = s.rating_seq;

        // User saves a 5-star rating (bumps rating_seq).
        assert!(s.set_rating(5));
        s.send
            .send(Done::RatingSaved {
                seq: s.rating_seq,
                repo: "github.com/o/a".into(),
                stars: Some(5),
                result: Ok(store::MyRating {
                    repo: "github.com/o/a".into(),
                    stars: Some(5),
                    rating: Some(store::Rating { average: Some(5.0), count: 1 }),
                }),
            })
            .unwrap();
        let _ = s.poll();
        assert_eq!(s.detail.as_ref().unwrap().my_rating, Some(5));

        // Older initial GET arrives afterwards with stars: None -> must be ignored.
        s.send
            .send(Done::MyRating {
                seq: s.community_seq,
                rating_seq: stale_rating_seq,
                repo: "github.com/o/a".into(),
                result: Ok(store::MyRating {
                    repo: "github.com/o/a".into(),
                    stars: None,
                    rating: Some(store::Rating { average: None, count: 0 }),
                }),
            })
            .unwrap();
        let _ = s.poll();
        assert_eq!(s.detail.as_ref().unwrap().my_rating, Some(5));
        assert_eq!(s.detail.as_ref().unwrap().summary().unwrap().rating.count, 1);
    }

    #[test]
    fn move_comments_steps_through_long_comment_before_advancing_row() {
        let mut s = front();
        s.disable_network_for_test();
        s.open("github.com/o/a", Some(card("github.com/o/a")));
        assert!(s.open_comments("Demo".into(), false));
        let mk = |id: u64| store::Comment {
            id,
            parent_id: None,
            author: store::CommentAuthor { name: "Alice".into(), ..Default::default() },
            body: Some("Long comment".into()),
            deleted: false,
            created_at: "2026-12-30T00:00:00Z".into(),
            replies: Vec::new(),
        };
        s.send
            .send(Done::CommentsPage {
                seq: s.comments_seq,
                repo: "github.com/o/a".into(),
                append: false,
                result: Ok(store::CommentsPage {
                    repo: "github.com/o/a".into(),
                    count: 2,
                    comments: vec![mk(1), mk(2)],
                    next_cursor: None,
                }),
            })
            .unwrap();
        let _ = s.poll();
        let view = s.comments.as_mut().unwrap();
        view.focus = 1;
        view.body_steps.set(2);

        s.move_comments(1);
        assert_eq!((s.comments.as_ref().unwrap().focus, s.comments.as_ref().unwrap().body_step), (1, 1));
        s.move_comments(1);
        assert_eq!((s.comments.as_ref().unwrap().focus, s.comments.as_ref().unwrap().body_step), (1, 2));
        s.move_comments(1);
        assert_eq!((s.comments.as_ref().unwrap().focus, s.comments.as_ref().unwrap().body_step), (2, 0));

        // Moving back up steps back within a tall comment too.
        s.comments.as_ref().unwrap().body_steps.set(1);
        s.move_comments(1);
        assert_eq!((s.comments.as_ref().unwrap().focus, s.comments.as_ref().unwrap().body_step), (2, 1));
        s.move_comments(-1);
        assert_eq!((s.comments.as_ref().unwrap().focus, s.comments.as_ref().unwrap().body_step), (2, 0));
        s.move_comments(-1);
        assert_eq!((s.comments.as_ref().unwrap().focus, s.comments.as_ref().unwrap().body_step), (1, 0));
    }

    #[test]
    fn late_detail_response_preserves_paginated_comments_for_unrated_gizlet() {
        let mut s = front();
        s.disable_network_for_test();
        s.account = Some(Account {
            origin: "https://gizlet.io".into(),
            user_id: "u1".into(),
            name: "Mae".into(),
            email: String::new(),
            expires_at: None,
        });
        let detail_seq = s.detail_seq;
        let detail_rev = s.community_summary_rev;
        s.open("github.com/o/a", Some(card("github.com/o/a")));

        // Signed-in user has not rated this gizlet (`stars: None`).
        s.send
            .send(Done::MyRating {
                seq: s.community_seq,
                rating_seq: s.rating_seq,
                repo: "github.com/o/a".into(),
                result: Ok(store::MyRating {
                    repo: "github.com/o/a".into(),
                    stars: None,
                    rating: None,
                }),
            })
            .unwrap();
        let mk = |id: u64| store::Comment {
            id,
            parent_id: None,
            author: store::CommentAuthor { name: "Alice".into(), ..Default::default() },
            body: Some(format!("Comment {id}")),
            deleted: false,
            created_at: "2026-12-30T00:00:00Z".into(),
            replies: Vec::new(),
        };
        s.send
            .send(Done::CommentsPage {
                seq: s.comments_seq,
                repo: "github.com/o/a".into(),
                append: false,
                result: Ok(store::CommentsPage {
                    repo: "github.com/o/a".into(),
                    count: 3,
                    comments: vec![mk(1), mk(2)],
                    next_cursor: Some("2".into()),
                }),
            })
            .unwrap();
        let _ = s.poll();
        assert!(s.detail.as_ref().unwrap().my_rating.is_none());
        assert!(s.detail.as_ref().unwrap().my_rating_fetched);

        // User opens comments and starts loading page 2.
        assert!(s.open_comments("Demo".into(), false));
        s.load_more_comments();
        assert!(s.comments.as_ref().unwrap().loading_more);
        let pagination_seq = s.comments_seq;
        s.comments.as_mut().unwrap().focus = 2;

        // Late Done::Detail arrives while pagination is in flight.
        let detail: Detail = serde_json::from_value(serde_json::json!({
            "repo": "github.com/o/a",
            "id": "io.gizlet.a",
            "name": "Demo",
            "category": "game"
        }))
        .unwrap();
        s.send
            .send(Done::Detail {
                seq: detail_seq,
                community_rev: detail_rev,
                repo: "github.com/o/a".into(),
                result: Ok(Box::new(detail)),
            })
            .unwrap();
        let _ = s.poll();

        assert_eq!(
            s.comments_seq, pagination_seq,
            "late Done::Detail for an unrated gizlet must not invalidate comment pagination"
        );
        // Page 2 finishes arriving and appends cleanly without losing focus.
        s.send
            .send(Done::CommentsPage {
                seq: pagination_seq,
                repo: "github.com/o/a".into(),
                append: true,
                result: Ok(store::CommentsPage {
                    repo: "github.com/o/a".into(),
                    count: 3,
                    comments: vec![mk(3)],
                    next_cursor: None,
                }),
            })
            .unwrap();
        let _ = s.poll();
        let view = s.comments.as_ref().unwrap();
        assert!(!view.loading_more);
        assert_eq!(view.focus, 2);
        let ids: Vec<u64> = view.comments.ready().unwrap().iter().map(|c| c.id).collect();
        assert_eq!(ids, vec![1, 2, 3]);
    }

    #[test]
    fn late_detail_response_preserves_mutated_community_counts_and_cache() {
        let mut s = front();
        s.disable_network_for_test();
        s.account = Some(Account {
            origin: "https://gizlet.io".into(),
            user_id: "u1".into(),
            name: "Mae".into(),
            email: String::new(),
            expires_at: None,
        });
        s.liked_repos = Some(HashSet::new());

        let mut preview = card("github.com/o/a");
        preview.likes = 10;
        preview.rating = store::Rating { average: Some(4.0), count: 2 };
        preview.comments = 3;

        let detail_seq = s.detail_seq;
        let detail_rev = s.community_summary_rev;
        s.open("github.com/o/a", Some(preview));

        // Like, rate, and post a comment BEFORE the initial detail GET finishes.
        assert_eq!(s.toggle_like(), Some(true));
        let like_seq = *s.like_seqs.get("github.com/o/a").unwrap();
        s.send
            .send(Done::Liked {
                community_seq: s.community_seq,
                seq: like_seq,
                repo: "github.com/o/a".into(),
                prev_liked: false,
                prev_likes: 10,
                result: Ok(store::LikeState { repo: "github.com/o/a".into(), liked: true, likes: 11 }),
            })
            .unwrap();
        assert!(s.set_rating(5));
        s.send
            .send(Done::RatingSaved {
                seq: s.rating_seq,
                repo: "github.com/o/a".into(),
                stars: Some(5),
                result: Ok(store::MyRating {
                    repo: "github.com/o/a".into(),
                    stars: Some(5),
                    rating: Some(store::Rating { average: Some(4.33), count: 3 }),
                }),
            })
            .unwrap();
        assert!(s.post_comment("github.com/o/a", "Nice!".into(), None));
        s.send
            .send(Done::CommentPosted {
                seq: s.community_seq,
                repo: "github.com/o/a".into(),
                parent_id: None,
                result: Ok(store::Comment {
                    id: 99,
                    parent_id: None,
                    author: store::CommentAuthor { name: "Mae".into(), ..Default::default() },
                    body: Some("Nice!".into()),
                    deleted: false,
                    created_at: "2026-12-30T00:00:00Z".into(),
                    replies: Vec::new(),
                }),
            })
            .unwrap();
        let _ = s.poll();

        // Now the older detail GET arrives carrying pre-action counts.
        let stale_detail: Detail = serde_json::from_value(serde_json::json!({
            "repo": "github.com/o/a",
            "id": "io.gizlet.a",
            "name": "Demo",
            "category": "game",
            "description": "Loaded description",
            "likes": 10,
            "rating": { "average": 4.0, "count": 2 },
            "comments": 3
        }))
        .unwrap();
        s.send
            .send(Done::Detail {
                seq: detail_seq,
                community_rev: detail_rev,
                repo: "github.com/o/a".into(),
                result: Ok(Box::new(stale_detail)),
            })
            .unwrap();
        let _ = s.poll();

        let ready = s.detail.as_ref().unwrap().data.ready().unwrap();
        assert_eq!(ready.summary.description.as_deref(), Some("Loaded description"));
        assert_eq!(ready.summary.likes, 11);
        assert_eq!(ready.summary.rating.count, 3);
        assert_eq!(ready.summary.rating.average, Some(4.33));
        assert_eq!(ready.summary.comments, 4);

        let (cached, _) = s.detail_cache.get("github.com/o/a").unwrap();
        assert_eq!(cached.summary.likes, 11);
        assert_eq!(cached.summary.rating.count, 3);
        assert_eq!(cached.summary.comments, 4);
    }

    #[test]
    fn posted_comment_already_in_overlapping_get_is_not_duplicated() {
        let mut s = front();
        s.disable_network_for_test();
        s.account = Some(Account {
            origin: "https://gizlet.io".into(),
            user_id: "u1".into(),
            name: "Mae".into(),
            email: String::new(),
            expires_at: None,
        });
        s.open("github.com/o/a", Some(card("github.com/o/a")));
        assert!(s.open_comments("Demo".into(), false));

        // User starts posting a comment while the initial GET is still in flight.
        assert!(s.post_comment("github.com/o/a", "Fresh comment".into(), None));

        let posted = store::Comment {
            id: 42,
            parent_id: None,
            author: store::CommentAuthor { name: "Mae".into(), ..Default::default() },
            body: Some("Fresh comment".into()),
            deleted: false,
            created_at: "2026-12-30T00:00:00Z".into(),
            replies: Vec::new(),
        };
        let older = store::Comment {
            id: 1,
            parent_id: None,
            author: store::CommentAuthor { name: "Alice".into(), ..Default::default() },
            body: Some("Earlier".into()),
            deleted: false,
            created_at: "2026-12-29T00:00:00Z".into(),
            replies: Vec::new(),
        };

        // The overlapping GET finishes FIRST and already includes the newly created comment (count = 2).
        s.send
            .send(Done::CommentsPage {
                seq: s.comments_seq,
                repo: "github.com/o/a".into(),
                append: false,
                result: Ok(store::CommentsPage {
                    repo: "github.com/o/a".into(),
                    count: 2,
                    comments: vec![posted.clone(), older],
                    next_cursor: None,
                }),
            })
            .unwrap();
        let _ = s.poll();

        // Now the POST response returns the same comment ID.
        s.send
            .send(Done::CommentPosted {
                seq: s.community_seq,
                repo: "github.com/o/a".into(),
                parent_id: None,
                result: Ok(posted),
            })
            .unwrap();
        let _ = s.poll();

        let view = s.comments.as_ref().unwrap();
        assert_eq!(view.total_count, 2, "must not double-increment comment count");
        assert!(view.my_ids.contains(&42));
        let view_ids: Vec<u64> = view.comments.ready().unwrap().iter().map(|c| c.id).collect();
        assert_eq!(view_ids, vec![42, 1], "must not duplicate comment in discussion view");

        let detail = s.detail.as_ref().unwrap();
        assert_eq!(detail.summary().unwrap().comments, 2);
        let preview_page = detail.comments_preview.ready().unwrap();
        assert_eq!(preview_page.count, 2);
        let preview_ids: Vec<u64> = preview_page.comments.iter().map(|c| c.id).collect();
        assert_eq!(preview_ids, vec![42, 1], "must not duplicate comment in detail preview");
    }

    #[test]
    fn detail_mp4_videos_queue_navigate_and_clear_on_close() {
        let mut s = front();
        s.disable_network_for_test();
        let v1 = "https://dl.gizway.com/assets/github.com/o/a/~videos/1-aaaa.mp4";
        let v2 = "https://dl.gizway.com/assets/github.com/o/a/~videos/2-bbbb.mp4";
        let webm = "https://dl.gizway.com/assets/github.com/o/a/~videos/3-cccc.webm";
        let mut detail: Detail = serde_json::from_value(serde_json::json!({
            "repo": "github.com/o/a",
            "id": "dev.o.a",
            "name": "Demo"
        }))
        .unwrap();
        detail.device_screenshots = vec![
            "https://gizlet.io/shot-1.png".into(),
            "https://gizlet.io/shot-2.png".into(),
        ];
        detail.videos = vec![
            store::StoreVideo {
                id: "1".into(),
                content_type: Some("video/mp4".into()),
                url: v1.into(),
                ..Default::default()
            },
            store::StoreVideo {
                id: "2".into(),
                content_type: Some("video/mp4".into()),
                url: v2.into(),
                ..Default::default()
            },
            store::StoreVideo {
                id: "3".into(),
                content_type: Some("video/webm".into()),
                url: webm.into(),
                ..Default::default()
            },
        ];
        s.open("github.com/o/a", Some(card("github.com/o/a")));
        s.send
            .send(Done::Detail {
                seq: s.detail_seq,
                community_rev: s.community_summary_rev,
                repo: "github.com/o/a".into(),
                result: Ok(Box::new(detail)),
            })
            .unwrap();
        let _ = s.poll();

        assert!(s.video_loading(v1));
        assert!(s.video_loading(v2));
        assert!(!s.video_loading(webm), "WebM clips must never be queued");

        // Navigate across unified media strip: 2 MP4 videos + 2 screenshots = 4 slots (0..=3).
        s.move_detail(Action::Down, 1); // Community
        s.move_detail(Action::Down, 1); // Shots(0)
        assert_eq!(s.detail.as_ref().unwrap().focus, DetailFocus::Shots(0));
        for expected in 1..=3 {
            s.move_detail(Action::Right, 1);
            assert_eq!(s.detail.as_ref().unwrap().focus, DetailFocus::Shots(expected));
        }
        s.move_detail(Action::Right, 1); // clamped at index 3
        assert_eq!(s.detail.as_ref().unwrap().focus, DetailFocus::Shots(3));

        // Delivering Done::Video exposes video_path().
        let cached = s.store.video_cache_path(v1);
        s.send.send(Done::Video(v1.into(), Ok(cached.clone()))).unwrap();
        let _ = s.poll();
        assert_eq!(s.video_path(v1), Some(&cached));

        // Closing detail drops queued unstarted video downloads cleanly.
        s.close_detail();
        assert!(!s.video_loading(v2));
    }

    #[test]
    fn evicted_cached_video_requeues_when_reopened() {
        let mut s = front();
        s.disable_network_for_test();
        let v1 = "https://dl.gizway.com/assets/github.com/o/a/~videos/1-aaaa.mp4";
        let detail: Detail = serde_json::from_value(serde_json::json!({
            "repo": "github.com/o/a",
            "id": "dev.o.a",
            "name": "Demo",
            "videos": [{
                "id": "1",
                "content_type": "video/mp4",
                "url": v1
            }]
        }))
        .unwrap();

        let cached = s.store.video_cache_path(v1);
        std::fs::create_dir_all(cached.parent().unwrap()).unwrap();
        std::fs::write(&cached, b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00").unwrap();

        // First open finds the cached MP4 on disk and marks it Ready.
        s.open("github.com/o/a", Some(card("github.com/o/a")));
        s.send
            .send(Done::Detail {
                seq: s.detail_seq,
                community_rev: s.community_summary_rev,
                repo: "github.com/o/a".into(),
                result: Ok(Box::new(detail.clone())),
            })
            .unwrap();
        let _ = s.poll();
        assert_eq!(s.video_path(v1), Some(&cached));
        assert!(!s.video_loading(v1));

        // Simulate LRU prune deleting the cached MP4 file from disk after closing detail.
        s.close_detail();
        std::fs::remove_file(&cached).unwrap();

        // Reopening must invalidate the evicted entry and re-queue a fresh download.
        s.open("github.com/o/a", Some(card("github.com/o/a")));
        assert!(s.video_path(v1).is_none());
        assert!(s.video_loading(v1), "evicted video must be re-queued on reopen");

        // Also test live eviction while open (reported by VideoPlayer).
        std::fs::write(&cached, b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00").unwrap();
        s.send.send(Done::Video(v1.into(), Ok(cached.clone()))).unwrap();
        let _ = s.poll();
        assert_eq!(s.video_path(v1), Some(&cached));
        std::fs::remove_file(&cached).unwrap();
        assert!(s.evict_missing_video(&cached));
        assert!(s.video_path(v1).is_none());
        assert!(s.video_loading(v1));
    }
}
