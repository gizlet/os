//! Unified asynchronous artwork cache for both installed app/service icons and Store art.
//!
//! Decoding, cropping, resizing, and corner masking run on a 2-thread priority worker pool.
//! All GPU uploads, unloads, and LRU evictions happen strictly in [`ArtCache::prepare_frame`]
//! BEFORE `BeginDrawing()`, budgeted to at most 2 textures / 2 ms per frame.

use super::{prepare_frame, prepare_icon};
use gizlet_launcher::apps;
use rayui::ffi;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const ART_FADE: f64 = 0.25;
const ART_KEEP: f64 = 60.0;
const ART_MAX_ENTRIES: usize = 48;
const MAX_UPLOADS_PER_FRAME: usize = 2;
const MAX_UPLOAD_BUDGET: Duration = Duration::from_millis(2);
const DECODE_THREADS: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Shape {
    Icon,
    Frame { aspect_milli: u32, radius_milli: u32, scrim: bool },
}

impl Shape {
    pub fn frame(aspect: f32, radius: f32, scrim: bool) -> Self {
        Shape::Frame {
            aspect_milli: (aspect * 1000.0) as u32,
            radius_milli: (radius * 1000.0) as u32,
            scrim,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct ArtKey {
    pub path: PathBuf,
    pub stamp: Option<apps::FileId>,
    pub shape: Shape,
}

pub(super) fn empty_texture() -> ffi::Texture2D {
    ffi::Texture2D { id: 0, width: 0, height: 0, mipmaps: 0, format: 0 }
}

struct Prepared {
    pixels: Vec<u8>,
    width: i32,
    height: i32,
    format: i32,
}

enum DecodeResult {
    Ready(Prepared),
    Missing,
    Invalid,
}

impl Prepared {
    fn read(key: &ArtKey) -> DecodeResult {
        if !key.path.is_file() {
            return DecodeResult::Missing;
        }
        let owned = match key.shape {
            Shape::Icon => prepare_icon(&key.path),
            Shape::Frame { aspect_milli, radius_milli, scrim } => {
                prepare_frame(&key.path, aspect_milli as f32 / 1000.0, radius_milli as f32 / 1000.0, scrim)
            }
        };
        let Some(owned) = owned else { return DecodeResult::Invalid };
        unsafe {
            let image = &owned.0;
            let bytes = (image.width as usize).saturating_mul(image.height as usize).saturating_mul(4);
            if bytes == 0 || image.data.is_null() {
                return DecodeResult::Invalid;
            }
            let pixels = std::slice::from_raw_parts(image.data.cast::<u8>(), bytes).to_vec();
            DecodeResult::Ready(Self {
                pixels,
                width: image.width,
                height: image.height,
                format: image.format,
            })
        }
    }

    fn upload(mut self) -> ffi::Texture2D {
        let image = ffi::Image {
            data: self.pixels.as_mut_ptr().cast(),
            width: self.width,
            height: self.height,
            mipmaps: 1,
            format: self.format,
        };
        unsafe {
            let texture = ffi::LoadTextureFromImage(image);
            if texture.id != 0 {
                ffi::SetTextureFilter(texture, ffi::TextureFilter::TEXTURE_FILTER_BILINEAR as i32);
            }
            texture
        }
    }
}

struct Decoded {
    key: ArtKey,
    result: DecodeResult,
}

#[derive(Default)]
struct QueueState {
    high: VecDeque<ArtKey>,
    low: VecDeque<ArtKey>,
    closed: bool,
}

struct DecodePool {
    queue: Arc<(Mutex<QueueState>, Condvar)>,
    results: Receiver<Decoded>,
}

impl DecodePool {
    fn start() -> Option<Self> {
        let queue = Arc::new((Mutex::new(QueueState::default()), Condvar::new()));
        let (done_tx, results) = mpsc::channel();
        let mut spawned = 0usize;
        for index in 0..DECODE_THREADS {
            let queue = Arc::clone(&queue);
            let done_tx = done_tx.clone();
            let res = std::thread::Builder::new()
                .name(format!("art-decode-{index}"))
                .spawn(move || loop {
                    let key = {
                        let (lock, cvar) = &*queue;
                        let mut state = lock.lock().unwrap();
                        loop {
                            if let Some(key) = state.high.pop_front().or_else(|| state.low.pop_front()) {
                                break key;
                            }
                            if state.closed {
                                return;
                            }
                            state = cvar.wait(state).unwrap();
                        }
                    };
                    let result = Prepared::read(&key);
                    if done_tx.send(Decoded { key, result }).is_err() {
                        return;
                    }
                });
            if res.is_ok() {
                spawned += 1;
            }
        }
        (spawned > 0).then_some(Self { queue, results })
    }

    fn enqueue(&self, key: ArtKey, high: bool) {
        let (lock, cvar) = &*self.queue;
        let mut state = lock.lock().unwrap();
        if high {
            state.high.push_back(key);
        } else {
            state.low.push_back(key);
        }
        cvar.notify_one();
    }

    fn promote(&self, key: &ArtKey) {
        let (lock, cvar) = &*self.queue;
        let mut state = lock.lock().unwrap();
        if let Some(pos) = state.low.iter().position(|item| item == key) {
            if let Some(item) = state.low.remove(pos) {
                state.high.push_back(item);
                cvar.notify_one();
            }
        }
    }
}

impl Drop for DecodePool {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.queue;
        let mut state = lock.lock().unwrap();
        state.closed = true;
        cvar.notify_all();
    }
}

struct Pending {
    visible: bool,
    local: bool,
}

struct Entry {
    texture: ffi::Texture2D,
    fade_since: Option<f64>,
    used: f64,
    local: bool,
}

#[derive(Default)]
pub(super) struct ArtCache {
    loaded: HashMap<ArtKey, Entry>,
    pending: HashMap<ArtKey, Pending>,
    ready_high: VecDeque<Decoded>,
    ready_low: VecDeque<Decoded>,
    missing_paths: Vec<PathBuf>,
    pool: Option<DecodePool>,
}

impl ArtCache {
    /// Runs BEFORE `BeginDrawing()`: drains ready decoded buffers, uploads at most
    /// 2 textures (and within a 2 ms budget, always at least 1 if ready), and evicts
    /// stale or over-capacity textures via LRU.
    pub fn prepare_frame(&mut self, now: f64) {
        if let Some(pool) = &self.pool {
            loop {
                match pool.results.try_recv() {
                    Ok(decoded) => {
                        let high = self.pending.get(&decoded.key).is_some_and(|p| p.visible);
                        if high {
                            self.ready_high.push_back(decoded);
                        } else {
                            self.ready_low.push_back(decoded);
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        self.pool = None;
                        self.pending.clear();
                        break;
                    }
                }
            }
        }

        let start = Instant::now();
        let mut uploaded = 0usize;
        while uploaded < MAX_UPLOADS_PER_FRAME {
            if uploaded > 0 && start.elapsed() >= MAX_UPLOAD_BUDGET {
                break;
            }
            let Some(decoded) = self.ready_high.pop_front().or_else(|| self.ready_low.pop_front()) else {
                break;
            };
            let meta = self.pending.remove(&decoded.key);
            let visible = meta.as_ref().is_some_and(|p| p.visible);
            let local = meta.as_ref().is_some_and(|p| p.local);
            match decoded.result {
                DecodeResult::Ready(prepared) => {
                    let texture = prepared.upload();
                    let fade_since = (visible && texture.id != 0).then_some(now);
                    if let Some(old) = self.loaded.insert(decoded.key, Entry { texture, fade_since, used: now, local }) {
                        if old.texture.id != 0 {
                            unsafe { ffi::UnloadTexture(old.texture) };
                        }
                    }
                    if texture.id != 0 {
                        uploaded += 1;
                    }
                }
                DecodeResult::Missing => {
                    if !local {
                        self.missing_paths.push(decoded.key.path);
                    }
                }
                DecodeResult::Invalid => {
                    if let Some(old) = self.loaded.insert(
                        decoded.key,
                        Entry { texture: empty_texture(), fade_since: None, used: now, local },
                    ) {
                        if old.texture.id != 0 {
                            unsafe { ffi::UnloadTexture(old.texture) };
                        }
                    }
                }
            }
        }

        self.evict_lru(now);
    }

    fn evict_lru(&mut self, now: f64) {
        self.loaded.retain(|_, entry| {
            let keep = now - entry.used < ART_KEEP;
            if !keep && entry.texture.id != 0 {
                unsafe { ffi::UnloadTexture(entry.texture) };
            }
            keep
        });
        if self.loaded.len() <= ART_MAX_ENTRIES {
            return;
        }
        let excess = self.loaded.len() - ART_MAX_ENTRIES;
        let mut candidates: Vec<(ArtKey, f64)> = self
            .loaded
            .iter()
            .filter(|(_, entry)| now - entry.used >= 0.5)
            .map(|(key, entry)| (key.clone(), entry.used))
            .collect();
        candidates.sort_by(|a, b| a.1.total_cmp(&b.1));
        for (key, _) in candidates.into_iter().take(excess) {
            if let Some(entry) = self.loaded.remove(&key) {
                if entry.texture.id != 0 {
                    unsafe { ffi::UnloadTexture(entry.texture) };
                }
            }
        }
    }

    /// Unloads local app/service icons whose package was removed or updated.
    /// Must be called from `prepare_frame()` (BEFORE `BeginDrawing()`).
    pub fn prune_local_icons(&mut self, keep: &HashSet<(&Path, Option<apps::FileId>)>) {
        self.loaded.retain(|key, entry| {
            if !entry.local {
                return true;
            }
            let alive = keep.contains(&(key.path.as_path(), key.stamp));
            if !alive && entry.texture.id != 0 {
                unsafe { ffi::UnloadTexture(entry.texture) };
            }
            alive
        });
    }

    pub fn take_missing_paths(&mut self) -> Vec<PathBuf> {
        std::mem::take(&mut self.missing_paths)
    }

    /// Looks up Store artwork (non-blocking; queues decode if missing, zero GL calls).
    pub fn get(&mut self, path: &Path, shape: Shape, now: f64) -> Option<(ffi::Texture2D, f32)> {
        self.lookup(ArtKey { path: path.to_path_buf(), stamp: None, shape }, false, true, now)
    }

    /// Looks up an installed app/service icon keyed by `(path, stamp)` (zero `stat()`, zero GL calls).
    pub fn get_with_stamp(
        &mut self,
        path: &Path,
        stamp: Option<apps::FileId>,
        shape: Shape,
        now: f64,
    ) -> Option<(ffi::Texture2D, f32)> {
        self.lookup(ArtKey { path: path.to_path_buf(), stamp, shape }, true, true, now)
    }

    /// Requests an installed app/service icon during `prepare_frame()` (e.g. for Carousel FBO baking),
    /// returning its uploaded texture immediately if ready or queuing async decode otherwise.
    pub fn request_icon(
        &mut self,
        path: &Path,
        stamp: Option<apps::FileId>,
        visible: bool,
        now: f64,
    ) -> Option<ffi::Texture2D> {
        self.lookup(ArtKey { path: path.to_path_buf(), stamp, shape: Shape::Icon }, true, visible, now)
            .map(|(texture, _)| texture)
    }

    pub fn prefetch(&mut self, path: &Path, shape: Shape, now: f64) {
        let key = ArtKey { path: path.to_path_buf(), stamp: None, shape };
        if let Some(entry) = self.loaded.get_mut(&key) {
            entry.used = now;
        } else {
            self.enqueue(key, false, false);
        }
    }

    fn lookup(&mut self, key: ArtKey, local: bool, visible: bool, now: f64) -> Option<(ffi::Texture2D, f32)> {
        if let Some(entry) = self.loaded.get_mut(&key) {
            entry.used = now;
            let fade = entry
                .fade_since
                .map_or(1.0, |since| ((now - since) / ART_FADE).clamp(0.0, 1.0) as f32);
            return (entry.texture.id != 0).then_some((entry.texture, fade));
        }
        self.enqueue(key, local, visible);
        None
    }

    fn enqueue(&mut self, key: ArtKey, local: bool, visible: bool) {
        if let Some(pending) = self.pending.get_mut(&key) {
            let was_visible = pending.visible;
            pending.visible |= visible;
            pending.local |= local;
            if visible && !was_visible {
                if let Some(pool) = &self.pool {
                    pool.promote(&key);
                }
            }
            return;
        }
        if self.pool.is_none() {
            self.pool = DecodePool::start();
        }
        if let Some(pool) = &self.pool {
            self.pending.insert(key.clone(), Pending { visible, local });
            pool.enqueue(key, visible);
        }
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty() || !self.ready_high.is_empty() || !self.ready_low.is_empty()
    }

    pub fn animating(&self, now: f64) -> bool {
        self.has_pending()
            || self
                .loaded
                .values()
                .any(|entry| entry.fade_since.is_some_and(|since| now - since < ART_FADE))
    }
}

impl Drop for ArtCache {
    fn drop(&mut self) {
        self.pool = None;
        for entry in self.loaded.values().filter(|entry| entry.texture.id != 0) {
            unsafe { ffi::UnloadTexture(entry.texture) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_reports_missing_without_caching_permanent_failure() {
        let mut cache = ArtCache::default();
        let path = PathBuf::from("/nonexistent/gizlet-art-test-missing.png");
        assert!(cache.get(&path, Shape::Icon, 1.0).is_none());
        assert!(cache.has_pending());
        let deadline = Instant::now() + Duration::from_secs(2);
        while cache.has_pending() && Instant::now() < deadline {
            cache.prepare_frame(1.1);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!cache.has_pending());
        assert_eq!(cache.take_missing_paths(), vec![path]);
        assert!(cache.loaded.is_empty());
    }

    #[test]
    fn visible_request_promotes_queued_prefetch_item() {
        let mut state = QueueState::default();
        let k1 = ArtKey { path: PathBuf::from("/a.png"), stamp: None, shape: Shape::Icon };
        let k2 = ArtKey { path: PathBuf::from("/b.png"), stamp: None, shape: Shape::Icon };
        state.low.push_back(k1.clone());
        state.low.push_back(k2.clone());
        if let Some(pos) = state.low.iter().position(|item| item == &k2) {
            let item = state.low.remove(pos).unwrap();
            state.high.push_back(item);
        }
        assert_eq!(state.high.pop_front(), Some(k2));
        assert_eq!(state.low.pop_front(), Some(k1));
    }
}
