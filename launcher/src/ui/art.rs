//! Unified asynchronous artwork cache for both installed app/service icons and Store art.
//!
//! - Decoupled [`Shape::Icon`] (lossless `256²` RGBA8 max, unclipped source alpha) and
//!   [`Shape::Frame`] (aspect-preserving lossless `640w` max on Gizlet OS / `960w` on desktop,
//!   shared across Featured covers, Detail headers, Screenshot thumbnails, and Fullscreen viewer).
//! - 32 MiB LRU lossless RGBA8 disk cache under `<prefix>/device/cache/launcher/art-v1/`
//!   validated by `(mtime, size)` and FNV-1a checksum so restarts skip PNG decoding & resizing.
//! - GPU fragment shader ([`FrameShader`]) performs smooth reading scrim, antialiased
//!   rounded corners, true `r=26` Featured rounded slide window clipping, `0.85×` cover
//!   parallax, and `1.04→1.00` Ken Burns settle without CPU per-pixel `powf` or `discard`.
//! - Persistent 64-slot local icon LRU (no 60 s expiry) + missing local icon tombstones keyed
//!   by `apps_revision` so missing icons never retry at 60 Hz.
//! - Motion-aware cover upload defer: caps `Shape::Frame` uploads at 1/frame and defers off-screen
//!   `low` frame uploads while `Store::Featured` is actively sliding (`|store_x - target| > 2.0`).

use super::{prepare_frame, prepare_frame_from_memory, prepare_icon};
use gizlet_packages::apps;
use rayui::ffi::{self, Color, ShaderUniformDataType};
use rayui::paint::Painter;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::CStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const ART_FADE: f64 = 0.25;
const ART_KEEP: f64 = 60.0;
const ART_ICON_KEEP: f64 = 300.0;
const ART_MAX_REMOTE_FRAMES: usize = 48;
const ART_MAX_REMOTE_ICONS: usize = 96;
const ART_MAX_LOCAL_ENTRIES: usize = 96;
const MAX_UPLOADS_PER_FRAME: usize = 2;
const MAX_FRAME_UPLOADS_PER_FRAME: usize = 1;
const MAX_UPLOAD_BUDGET: Duration = Duration::from_millis(2);
const DECODE_THREADS: usize = 2;

const ART_DISK_LIMIT: u64 = 32 * 1024 * 1024;
const ART_DISK_PRUNE_STEP: u64 = 4 * 1024 * 1024;
const CACHE_MAGIC: &[u8; 4] = b"GZAR";
const CACHE_VERSION: u32 = 2;
const CACHE_HEADER_LEN: usize = 4 + 4 + 4 + 4 + 8 + 4 + 8 + 1;
const CACHE_FOOTER_LEN: usize = 8;

static DISK_BYTES_SINCE_PRUNE: AtomicU64 = AtomicU64::new(ART_DISK_PRUNE_STEP);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Shape {
    Icon,
    Frame,
    /// Aspect-preserving local ROM boxart (max 256 px longest side, no square center-crop).
    BoxArt,
}

impl Shape {
    fn tag(self) -> u8 {
        match self {
            Shape::Icon => 1,
            Shape::Frame => 2,
            Shape::BoxArt => 3,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum SafeReadRoot {
    /// App-writable profile screenshot directory (`O_NOFOLLOW` contained).
    ProfileScreenshot(PathBuf),
    /// Mounted TF/SD card volume root for local ROM boxart (`O_NOFOLLOW` + `image_size` ≤ 4096²).
    RomVolume(PathBuf),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct ArtKey {
    pub path: PathBuf,
    pub stamp: Option<apps::FileId>,
    pub shape: Shape,
    // Capture the bucket at enqueue time. A resize during decoding cannot
    // change the lookup, decode or write destination for this request.
    max_dim: u32,
    /// When set, validate and decode from an `O_NOFOLLOW` descriptor strictly contained
    /// within this trusted root directory.
    safe_root: Option<SafeReadRoot>,
}

/// Parameters for drawing a [`Shape::Frame`] texture via [`FrameShader`].
#[derive(Clone, Copy, Debug)]
pub(super) struct FrameDraw {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub radius: f32,
    pub scrim: bool,
    pub tint: Color,
    /// Optional rounded slide window `(win_x, win_y, win_w, win_h, win_radius)` in screen logical units.
    pub window: Option<(f32, f32, f32, f32, f32)>,
    /// Horizontal parallax shift as fraction of card width (`0.0` = centered).
    pub parallax_x: f32,
    /// Ken Burns zoom (`>= 1.0`, `1.0` = neutral).
    pub zoom: f32,
    /// Optional 1 px SDF hairline border `(alpha, luma)` drawn in the fragment shader for opaque edges.
    pub border: Option<(f32, f32)>,
}

fn skip_disk_cache(path: &Path) -> bool {
    path.starts_with("/run/gizlet-inbox/icons")
}

pub(super) fn empty_texture() -> ffi::Texture2D {
    ffi::Texture2D { id: 0, width: 0, height: 0, mipmaps: 0, format: 0 }
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn file_stamp(path: &Path) -> Option<(u64, u32, u64)> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let dur = meta.modified().ok()?.duration_since(UNIX_EPOCH).unwrap_or_default();
    Some((dur.as_secs(), dur.subsec_nanos(), meta.len()))
}

fn cache_file_path(dir: &Path, key: &ArtKey) -> PathBuf {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in key.path.to_string_lossy().as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h ^= u64::from(key.shape.tag());
    h = h.wrapping_mul(0x0000_0100_0000_01b3);
    // Include quantized max-dim bucket so 640p / 768p / 1024p caches never serve blurry art on wider screens.
    for b in key.max_dim.to_le_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    dir.join(format!("{h:016x}-{}.rgba", key.shape.tag()))
}

fn read_cached_rgba(dir: &Path, key: &ArtKey, stamp: (u64, u32, u64)) -> Option<Prepared> {
    let path = cache_file_path(dir, key);
    let mut data = fs::read(&path).ok()?;
    if data.len() < CACHE_HEADER_LEN + CACHE_FOOTER_LEN {
        return None;
    }
    let payload_len = data.len() - CACHE_FOOTER_LEN;
    let stored_sum = u64::from_le_bytes(data[payload_len..].try_into().ok()?);
    if fnv1a(&data[..payload_len]) != stored_sum {
        return None;
    }
    if &data[0..4] != CACHE_MAGIC {
        return None;
    }
    let ver = u32::from_le_bytes(data[4..8].try_into().ok()?);
    let width = u32::from_le_bytes(data[8..12].try_into().ok()?) as i32;
    let height = u32::from_le_bytes(data[12..16].try_into().ok()?) as i32;
    let mtime_secs = u64::from_le_bytes(data[16..24].try_into().ok()?);
    let mtime_nanos = u32::from_le_bytes(data[24..28].try_into().ok()?);
    let file_size = u64::from_le_bytes(data[28..36].try_into().ok()?);
    let shape_tag = data[36];
    let expected_pixels = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
    if ver != CACHE_VERSION
        || width <= 0
        || height <= 0
        || (mtime_secs, mtime_nanos, file_size) != stamp
        || shape_tag != key.shape.tag()
        || payload_len != CACHE_HEADER_LEN + expected_pixels
    {
        return None;
    }
    // Truncate footer and remove header in-place without an extra allocation.
    data.truncate(payload_len);
    data.copy_within(CACHE_HEADER_LEN.., 0);
    data.truncate(expected_pixels);
    let opaque = pixels_opaque(&data);
    Some(Prepared {
        pixels: data,
        width,
        height,
        format: ffi::PixelFormat::PIXELFORMAT_UNCOMPRESSED_R8G8B8A8 as i32,
        opaque,
    })
}

fn write_cached_rgba(dir: &Path, key: &ArtKey, stamp: (u64, u32, u64), prepared: &Prepared) {
    if fs::create_dir_all(dir).is_err() {
        return;
    }
    let total_len = CACHE_HEADER_LEN + prepared.pixels.len() + CACHE_FOOTER_LEN;
    let mut buf = Vec::with_capacity(total_len);
    buf.extend_from_slice(CACHE_MAGIC);
    buf.extend_from_slice(&CACHE_VERSION.to_le_bytes());
    buf.extend_from_slice(&(prepared.width as u32).to_le_bytes());
    buf.extend_from_slice(&(prepared.height as u32).to_le_bytes());
    buf.extend_from_slice(&stamp.0.to_le_bytes());
    buf.extend_from_slice(&stamp.1.to_le_bytes());
    buf.extend_from_slice(&stamp.2.to_le_bytes());
    buf.push(key.shape.tag());
    buf.extend_from_slice(&prepared.pixels);
    buf.extend_from_slice(&fnv1a(&buf).to_le_bytes());
    let dst = cache_file_path(dir, key);
    let tid = format!("{:?}", std::thread::current().id()).replace(['(', ')'], "");
    let tmp = dir.join(format!(".art-{}-{tid}.tmp", std::process::id()));
    if fs::write(&tmp, &buf).is_ok() {
        if fs::rename(&tmp, &dst).is_err() {
            let _ = fs::remove_file(&tmp);
        } else {
            maybe_prune_disk(dir, buf.len() as u64);
        }
    }
}

fn maybe_prune_disk(dir: &Path, added: u64) {
    let prev = DISK_BYTES_SINCE_PRUNE.fetch_add(added, Ordering::AcqRel);
    if prev.saturating_add(added) >= ART_DISK_PRUNE_STEP
        && DISK_BYTES_SINCE_PRUNE.swap(0, Ordering::AcqRel) >= ART_DISK_PRUNE_STEP
    {
        prune_disk(dir, ART_DISK_LIMIT);
    }
}

fn prune_disk(dir: &Path, limit: u64) {
    let mut files: Vec<(SystemTime, u64, PathBuf)> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".rgba"))
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            Some((m.modified().unwrap_or(SystemTime::UNIX_EPOCH), m.len(), e.path()))
        })
        .collect();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    if total <= limit {
        return;
    }
    files.sort_by_key(|f| f.0);
    for (_, len, path) in files {
        if total <= limit {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}

fn pixels_opaque(pixels: &[u8]) -> bool {
    !pixels.is_empty() && pixels.len() % 4 == 0 && pixels.chunks_exact(4).all(|px| px[3] == 255)
}

struct Prepared {
    pixels: Vec<u8>,
    width: i32,
    height: i32,
    format: i32,
    opaque: bool,
}

enum DecodeResult {
    Ready(Prepared),
    Missing,
    Invalid,
}

impl Prepared {
    fn read(key: &ArtKey, cache_dir: Option<&Path>) -> DecodeResult {
        if let Some(safe_root) = &key.safe_root {
            let (ext, stamp, bytes) = match safe_root {
                SafeReadRoot::ProfileScreenshot(profile_root) => {
                    let Ok(validated) = gizlet_screenshots::store::open_validated_screenshot(
                        profile_root,
                        &key.path,
                    ) else {
                        return DecodeResult::Invalid;
                    };
                    let stamp = validated.stamp;
                    let disk_cache = cache_dir.filter(|_| !skip_disk_cache(&key.path));
                    if let Some(dir) = disk_cache {
                        if let Some(hit) = read_cached_rgba(dir, key, stamp) {
                            return DecodeResult::Ready(hit);
                        }
                    }
                    let ext = validated.ext.clone();
                    let Ok(bytes) = validated.read_bounded() else {
                        return DecodeResult::Invalid;
                    };
                    (ext, stamp, bytes)
                }
                SafeReadRoot::RomVolume(vol_root) => {
                    let Ok(validated) =
                        gizlet_packages::rom_media::open_validated_cover(vol_root, &key.path)
                    else {
                        return DecodeResult::Invalid;
                    };
                    let stamp = validated.stamp;
                    let disk_cache = cache_dir.filter(|_| !skip_disk_cache(&key.path));
                    if let Some(dir) = disk_cache {
                        if let Some(hit) = read_cached_rgba(dir, key, stamp) {
                            return DecodeResult::Ready(hit);
                        }
                    }
                    (validated.ext, stamp, validated.bytes)
                }
            };
            let disk_cache = cache_dir.filter(|_| !skip_disk_cache(&key.path));
            let Some(owned) = prepare_frame_from_memory(&ext, &bytes, key.max_dim) else {
                return DecodeResult::Invalid;
            };
            let prepared = unsafe {
                let image = &owned.0;
                let bytes = (image.width as usize).saturating_mul(image.height as usize).saturating_mul(4);
                if bytes == 0 || image.data.is_null() {
                    return DecodeResult::Invalid;
                }
                let pixels = std::slice::from_raw_parts(image.data.cast::<u8>(), bytes).to_vec();
                let opaque = pixels_opaque(&pixels);
                Self {
                    pixels,
                    width: image.width,
                    height: image.height,
                    format: image.format,
                    opaque,
                }
            };
            if let Some(dir) = disk_cache {
                write_cached_rgba(dir, key, stamp, &prepared);
            }
            return DecodeResult::Ready(prepared);
        }

        let Some(stamp) = file_stamp(&key.path) else {
            return DecodeResult::Missing;
        };
        let disk_cache = cache_dir.filter(|_| !skip_disk_cache(&key.path));
        if let Some(dir) = disk_cache {
            if let Some(hit) = read_cached_rgba(dir, key, stamp) {
                return DecodeResult::Ready(hit);
            }
        }
        let owned = match key.shape {
            Shape::Icon => prepare_icon(&key.path),
            Shape::Frame | Shape::BoxArt => prepare_frame(&key.path, key.max_dim),
        };
        let Some(owned) = owned else { return DecodeResult::Invalid };
        let prepared = unsafe {
            let image = &owned.0;
            let bytes = (image.width as usize).saturating_mul(image.height as usize).saturating_mul(4);
            if bytes == 0 || image.data.is_null() {
                return DecodeResult::Invalid;
            }
            let pixels = std::slice::from_raw_parts(image.data.cast::<u8>(), bytes).to_vec();
            let opaque = pixels_opaque(&pixels);
            Self {
                pixels,
                width: image.width,
                height: image.height,
                format: image.format,
                opaque,
            }
        };
        if let Some(dir) = disk_cache {
            write_cached_rgba(dir, key, stamp, &prepared);
        }
        DecodeResult::Ready(prepared)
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
                ffi::SetTextureWrap(texture, ffi::TextureWrap::TEXTURE_WRAP_CLAMP as i32);
            }
            texture
        }
    }
}

struct Decoded {
    key: ArtKey,
    result: DecodeResult,
}

/// CPU-decoded local icon buffer prepared off the GL thread (e.g. overlapping
/// `InitWindow()` at startup) and uploaded directly via [`ArtCache::install_predecoded_icons`].
pub(crate) struct PredecodedIcon(Decoded);

/// Decodes up to `MAX_STARTUP_PREDECODE_ICONS` local app icons purely on the CPU
/// (zero GL calls), hitting the `art-v1` RGBA8 disk cache whenever warm.
pub(crate) fn predecode_local_icons(
    items: &[(PathBuf, Option<apps::FileId>)],
    cache_dir: Option<&Path>,
) -> Vec<PredecodedIcon> {
    const MAX_STARTUP_PREDECODE_ICONS: usize = 12;
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (path, stamp) in items {
        if out.len() >= MAX_STARTUP_PREDECODE_ICONS {
            break;
        }
        let key = ArtKey {
            path: path.clone(),
            stamp: *stamp,
            shape: Shape::Icon,
            max_dim: 256,
            safe_profile_root: None,
        };
        if !seen.insert(key.clone()) {
            continue;
        }
        let result = Prepared::read(&key, cache_dir);
        out.push(PredecodedIcon(Decoded { key, result }));
    }
    out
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
    fn start(cache_dir: Option<PathBuf>) -> Option<Self> {
        let queue = Arc::new((Mutex::new(QueueState::default()), Condvar::new()));
        let (done_tx, results) = mpsc::channel();
        let mut spawned = 0usize;
        for index in 0..DECODE_THREADS {
            let queue = Arc::clone(&queue);
            let done_tx = done_tx.clone();
            let cache_dir = cache_dir.clone();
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
                    let result = Prepared::read(&key, cache_dir.as_deref());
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

    fn clear_low(&self) -> Vec<ArtKey> {
        let (lock, _) = &*self.queue;
        let mut state = lock.lock().unwrap();
        state.low.drain(..).collect()
    }

    fn clear_remote(&self, pending: &HashMap<ArtKey, Pending>) -> Vec<ArtKey> {
        let (lock, _) = &*self.queue;
        let mut state = lock.lock().unwrap();
        let mut removed = Vec::new();
        state.high.retain(|key| {
            let keep = pending.get(key).is_some_and(|p| p.local);
            if !keep {
                removed.push(key.clone());
            }
            keep
        });
        state.low.retain(|key| {
            let keep = pending.get(key).is_some_and(|p| p.local);
            if !keep {
                removed.push(key.clone());
            }
            keep
        });
        removed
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

/// GPU fragment shader for [`Shape::Frame`] artwork: aspect-preserving crop + `0.85×`
/// parallax + Ken Burns zoom, smooth quadratic text scrim, antialiased rounded
/// corners, and optional `r=26` rounded slide window clipping.
struct FrameShader {
    shader: ffi::Shader,
    loc_card: i32,
    loc_uv: i32,
    loc_win: i32,
    loc_fx: i32,
    /// `uFx2.x`: grayscale amount for unplayable tiles (`-1` when the driver dropped it).
    loc_fx2: i32,
}

impl FrameShader {
    fn load() -> Self {
        let empty = Self {
            shader: ffi::Shader { id: 0, locs: std::ptr::null_mut() },
            loc_card: -1,
            loc_uv: -1,
            loc_win: -1,
            loc_fx: -1,
            loc_fx2: -1,
        };
        if !unsafe { ffi::IsWindowReady() } {
            return empty;
        }
        let ver = unsafe { ffi::rlGetVersion() };
        let fs: &'static CStr = if ver == ffi::rlGlVersion::RL_OPENGL_33 as i32 {
            c"#version 330
in vec2 fragTexCoord;
in vec4 fragColor;
out vec4 finalColor;
uniform sampler2D texture0;
uniform vec4 colDiffuse;
uniform vec4 uCard;
uniform vec4 uUv;
uniform vec4 uWin;
uniform vec4 uFx;
uniform vec4 uFx2;
float sdRoundBox(vec2 p, vec2 b, float r) {
    vec2 q = abs(p) - b + vec2(r);
    return min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - r;
}
void main() {
    vec2 pos = fragTexCoord * uCard.xy;
    float invAa = uCard.w;
    float cardAlpha = 1.0;
    float d = -1000.0;
    if (uCard.z > 0.0) {
        d = sdRoundBox(pos - uCard.xy * 0.5, uCard.xy * 0.5, uCard.z);
        cardAlpha = clamp(0.5 - d * invAa, 0.0, 1.0);
    }
    float winAlpha = 1.0;
    if (uFx.x > 0.0) {
        vec2 winHalf = uWin.zw * 0.5;
        vec2 winCenter = uWin.xy + winHalf;
        float dw = sdRoundBox(pos - winCenter, winHalf, uFx.x);
        winAlpha = clamp(0.5 - dw * invAa, 0.0, 1.0);
    }
    float mask = cardAlpha * winAlpha;
    vec2 uv = clamp(uUv.xy + fragTexCoord * uUv.zw, vec2(0.001), vec2(0.999));
    vec4 texel = texture(texture0, uv);
    if (uFx2.x > 0.01) {
        float lum = dot(texel.rgb, vec3(0.299, 0.587, 0.114));
        texel.rgb = mix(texel.rgb, vec3(lum), uFx2.x);
    }
    if (uFx.y > 0.5) {
        float bt = clamp((fragTexCoord.y - 0.4) * 1.6666667, 0.0, 1.0);
        float bottom = 0.55 * bt * (0.52 + 0.48 * bt);
        float lt = clamp((0.75 - fragTexCoord.x) * 1.3333333, 0.0, 1.0);
        float left = 0.8 * lt * (0.77 + 0.23 * lt);
        texel.rgb *= (1.0 - left) * (1.0 - bottom);
    }
    vec4 base = texel * colDiffuse * fragColor;
    if (uFx.z > 0.0 && uCard.z > 0.0 && base.a > 0.99) {
        float edge = clamp((d + 1.0) * invAa + 0.5, 0.0, 1.0);
        base.rgb = mix(base.rgb, vec3(uFx.w), edge * uFx.z);
    }
    finalColor = vec4(base.rgb, base.a * mask);
}
"
        } else if ver == ffi::rlGlVersion::RL_OPENGL_ES_30 as i32 {
            c"#version 300 es
precision mediump float;
in vec2 fragTexCoord;
in vec4 fragColor;
out vec4 finalColor;
uniform sampler2D texture0;
uniform vec4 colDiffuse;
uniform vec4 uCard;
uniform vec4 uUv;
uniform vec4 uWin;
uniform vec4 uFx;
uniform vec4 uFx2;
float sdRoundBox(vec2 p, vec2 b, float r) {
    vec2 q = abs(p) - b + vec2(r);
    return min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - r;
}
void main() {
    vec2 pos = fragTexCoord * uCard.xy;
    float invAa = uCard.w;
    float cardAlpha = 1.0;
    float d = -1000.0;
    if (uCard.z > 0.0) {
        d = sdRoundBox(pos - uCard.xy * 0.5, uCard.xy * 0.5, uCard.z);
        cardAlpha = clamp(0.5 - d * invAa, 0.0, 1.0);
    }
    float winAlpha = 1.0;
    if (uFx.x > 0.0) {
        vec2 winHalf = uWin.zw * 0.5;
        vec2 winCenter = uWin.xy + winHalf;
        float dw = sdRoundBox(pos - winCenter, winHalf, uFx.x);
        winAlpha = clamp(0.5 - dw * invAa, 0.0, 1.0);
    }
    float mask = cardAlpha * winAlpha;
    vec2 uv = clamp(uUv.xy + fragTexCoord * uUv.zw, vec2(0.001), vec2(0.999));
    vec4 texel = texture(texture0, uv);
    if (uFx2.x > 0.01) {
        float lum = dot(texel.rgb, vec3(0.299, 0.587, 0.114));
        texel.rgb = mix(texel.rgb, vec3(lum), uFx2.x);
    }
    if (uFx.y > 0.5) {
        float bt = clamp((fragTexCoord.y - 0.4) * 1.6666667, 0.0, 1.0);
        float bottom = 0.55 * bt * (0.52 + 0.48 * bt);
        float lt = clamp((0.75 - fragTexCoord.x) * 1.3333333, 0.0, 1.0);
        float left = 0.8 * lt * (0.77 + 0.23 * lt);
        texel.rgb *= (1.0 - left) * (1.0 - bottom);
    }
    vec4 base = texel * colDiffuse * fragColor;
    if (uFx.z > 0.0 && uCard.z > 0.0 && base.a > 0.99) {
        float edge = clamp((d + 1.0) * invAa + 0.5, 0.0, 1.0);
        base.rgb = mix(base.rgb, vec3(uFx.w), edge * uFx.z);
    }
    finalColor = vec4(base.rgb, base.a * mask);
}
"
        } else {
            c"#version 100
precision mediump float;
varying vec2 fragTexCoord;
varying vec4 fragColor;
uniform sampler2D texture0;
uniform vec4 colDiffuse;
uniform vec4 uCard;
uniform vec4 uUv;
uniform vec4 uWin;
uniform vec4 uFx;
uniform vec4 uFx2;
float sdRoundBox(vec2 p, vec2 b, float r) {
    vec2 q = abs(p) - b + vec2(r);
    return min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - r;
}
void main() {
    vec2 pos = fragTexCoord * uCard.xy;
    float invAa = uCard.w;
    float cardAlpha = 1.0;
    float d = -1000.0;
    if (uCard.z > 0.0) {
        d = sdRoundBox(pos - uCard.xy * 0.5, uCard.xy * 0.5, uCard.z);
        cardAlpha = clamp(0.5 - d * invAa, 0.0, 1.0);
    }
    float winAlpha = 1.0;
    if (uFx.x > 0.0) {
        vec2 winHalf = uWin.zw * 0.5;
        vec2 winCenter = uWin.xy + winHalf;
        float dw = sdRoundBox(pos - winCenter, winHalf, uFx.x);
        winAlpha = clamp(0.5 - dw * invAa, 0.0, 1.0);
    }
    float mask = cardAlpha * winAlpha;
    vec2 uv = clamp(uUv.xy + fragTexCoord * uUv.zw, vec2(0.001), vec2(0.999));
    vec4 texel = texture2D(texture0, uv);
    if (uFx2.x > 0.01) {
        float lum = dot(texel.rgb, vec3(0.299, 0.587, 0.114));
        texel.rgb = mix(texel.rgb, vec3(lum), uFx2.x);
    }
    if (uFx.y > 0.5) {
        float bt = clamp((fragTexCoord.y - 0.4) * 1.6666667, 0.0, 1.0);
        float bottom = 0.55 * bt * (0.52 + 0.48 * bt);
        float lt = clamp((0.75 - fragTexCoord.x) * 1.3333333, 0.0, 1.0);
        float left = 0.8 * lt * (0.77 + 0.23 * lt);
        texel.rgb *= (1.0 - left) * (1.0 - bottom);
    }
    vec4 base = texel * colDiffuse * fragColor;
    if (uFx.z > 0.0 && uCard.z > 0.0 && base.a > 0.99) {
        float edge = clamp((d + 1.0) * invAa + 0.5, 0.0, 1.0);
        base.rgb = mix(base.rgb, vec3(uFx.w), edge * uFx.z);
    }
    gl_FragColor = vec4(base.rgb, base.a * mask);
}
"
        };
        let shader = unsafe { ffi::LoadShaderFromMemory(std::ptr::null(), fs.as_ptr()) };
        if shader.id == 0 {
            return empty;
        }
        let loc_card = unsafe { ffi::GetShaderLocation(shader, c"uCard".as_ptr()) };
        let loc_uv = unsafe { ffi::GetShaderLocation(shader, c"uUv".as_ptr()) };
        let loc_win = unsafe { ffi::GetShaderLocation(shader, c"uWin".as_ptr()) };
        let loc_fx = unsafe { ffi::GetShaderLocation(shader, c"uFx".as_ptr()) };
        let loc_fx2 = unsafe { ffi::GetShaderLocation(shader, c"uFx2".as_ptr()) };
        if loc_card < 0 || loc_uv < 0 || loc_fx < 0 {
            unsafe { ffi::UnloadShader(shader) };
            return empty;
        }
        Self { shader, loc_card, loc_uv, loc_win, loc_fx, loc_fx2 }
    }

    fn ready(&self) -> bool {
        self.shader.id != 0
    }
}

impl Drop for FrameShader {
    fn drop(&mut self) {
        if self.shader.id != 0 {
            unsafe { ffi::UnloadShader(self.shader) };
            self.shader.id = 0;
        }
    }
}

/// Computes normalized UV sub-rectangle `(u0, v0, u_span, v_span)` that aspect-fills
/// `(dst_w, dst_h)` from texture `(tex_w, tex_h)` with `zoom >= 1.0` and `parallax_x`.
pub(super) fn cover_uv_rect(tex_w: f32, tex_h: f32, dst_w: f32, dst_h: f32, zoom: f32, parallax_x: f32) -> [f32; 4] {
    if tex_w <= 0.0 || tex_h <= 0.0 || dst_w <= 0.0 || dst_h <= 0.0 {
        return [0.0, 0.0, 1.0, 1.0];
    }
    let tex_aspect = tex_w / tex_h;
    let dst_aspect = dst_w / dst_h;
    let (base_u, base_v) = if tex_aspect > dst_aspect {
        (dst_aspect / tex_aspect, 1.0)
    } else {
        (1.0, tex_aspect / dst_aspect)
    };
    let z = zoom.max(1.0).max(1.0 + parallax_x.abs().min(0.18));
    let u_span = (base_u / z).clamp(0.01, 1.0);
    let v_span = (base_v / z).clamp(0.01, 1.0);
    let u0 = (0.5 - u_span * 0.5 + parallax_x * 0.5).clamp(0.0, 1.0 - u_span);
    let v0 = (0.5 - v_span * 0.5).clamp(0.0, 1.0 - v_span);
    [u0, v0, u_span, v_span]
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
    opaque: bool,
}

pub(super) struct ArtCache {
    pub(super) frame_max_dim: u32,
    cache_dir: Option<PathBuf>,
    loaded: HashMap<ArtKey, Entry>,
    opaque_by_id: HashMap<u32, bool>,
    pending: HashMap<ArtKey, Pending>,
    /// Tombstones for missing/invalid local app/service icons, cleared on `prune_local_icons`.
    missing_local: HashSet<(PathBuf, Option<apps::FileId>)>,
    ready_high: VecDeque<Decoded>,
    ready_low: VecDeque<Decoded>,
    missing_paths: Vec<PathBuf>,
    pool: Option<DecodePool>,
    frame_shader: Option<FrameShader>,
    upload_gen: u64,
}

impl Default for ArtCache {
    fn default() -> Self {
        let dir = gizlet_base::paths::prefix().join("device/cache/launcher/art-v1");
        Self::with_cache_dir(Some(dir))
    }
}

impl ArtCache {
    pub fn with_cache_dir(cache_dir: Option<PathBuf>) -> Self {
        Self {
            frame_max_dim: 640,
            cache_dir,
            loaded: HashMap::new(),
            opaque_by_id: HashMap::new(),
            pending: HashMap::new(),
            missing_local: HashSet::new(),
            ready_high: VecDeque::new(),
            ready_low: VecDeque::new(),
            missing_paths: Vec::new(),
            pool: None,
            frame_shader: None,
            upload_gen: 0,
        }
    }

    /// Monotonic counter bumped whenever a decoded texture finishes uploading to GPU.
    pub fn generation(&self) -> u64 {
        self.upload_gen
    }

    /// Uploads icons pre-decoded on CPU before `InitWindow()` directly into the
    /// local icon cache with no fade-in delay so Frame 0 displays them immediately.
    pub fn install_predecoded_icons(&mut self, items: Vec<PredecodedIcon>, now: f64) {
        for PredecodedIcon(decoded) in items {
            match decoded.result {
                DecodeResult::Ready(prepared) => {
                    let opaque = prepared.opaque;
                    let texture = prepared.upload();
                    if let Some(old) = self.loaded.insert(
                        decoded.key,
                        Entry { texture, fade_since: None, used: now, local: true, opaque },
                    ) {
                        if old.texture.id != 0 {
                            self.opaque_by_id.remove(&old.texture.id);
                            unsafe { ffi::UnloadTexture(old.texture) };
                        }
                    }
                    if texture.id != 0 {
                        self.opaque_by_id.insert(texture.id, opaque);
                        self.upload_gen = self.upload_gen.wrapping_add(1);
                    }
                }
                DecodeResult::Missing | DecodeResult::Invalid => {
                    self.missing_local.insert((decoded.key.path, decoded.key.stamp));
                }
            }
        }
    }

    /// Runs BEFORE `BeginDrawing()`: drains ready decoded buffers, uploads at most
    /// 2 textures (and at most 1 `Shape::Frame` cover) within a 2 ms budget, defers
    /// off-screen `low` cover uploads while `defer_low_frames` is true (e.g. during
    /// active `Store::Featured` sliding), and evicts over-capacity textures via LRU.
    pub fn prepare_frame(&mut self, now: f64, defer_low_frames: bool) {
        if let Some(pool) = &self.pool {
            loop {
                match pool.results.try_recv() {
                    Ok(decoded) => {
                        if !self.pending.contains_key(&decoded.key) {
                            // Stale decode cancelled by `clear_low_priority`.
                            continue;
                        }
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
        let max_uploads = if defer_low_frames { 1 } else { MAX_UPLOADS_PER_FRAME };
        let mut uploaded = 0usize;
        let mut uploaded_frames = 0usize;
        let mut deferred_low = VecDeque::new();
        while uploaded < max_uploads {
            if uploaded > 0 && start.elapsed() >= MAX_UPLOAD_BUDGET {
                break;
            }
            let decoded = if let Some(item) = self.ready_high.pop_front() {
                item
            } else if defer_low_frames {
                break;
            } else {
                let Some(item) = self.ready_low.pop_front() else { break };
                item
            };
            if decoded.key.shape == Shape::Frame && uploaded_frames >= MAX_FRAME_UPLOADS_PER_FRAME {
                // Re-queue for next frame so large cover uploads never stack up in one frame.
                let is_high = self.pending.get(&decoded.key).is_some_and(|p| p.visible);
                if is_high {
                    self.ready_high.push_front(decoded);
                } else {
                    deferred_low.push_front(decoded);
                }
                break;
            }
            let meta = self.pending.remove(&decoded.key);
            let visible = meta.as_ref().is_some_and(|p| p.visible);
            let local = meta.as_ref().is_some_and(|p| p.local);
            let is_frame = decoded.key.shape == Shape::Frame;
            match decoded.result {
                DecodeResult::Ready(prepared) => {
                    let opaque = prepared.opaque;
                    let texture = prepared.upload();
                    let fade_since = (visible && texture.id != 0).then_some(now);
                    if let Some(old) = self.loaded.insert(decoded.key, Entry { texture, fade_since, used: now, local, opaque }) {
                        if old.texture.id != 0 {
                            self.opaque_by_id.remove(&old.texture.id);
                            unsafe { ffi::UnloadTexture(old.texture) };
                        }
                    }
                    if texture.id != 0 {
                        self.opaque_by_id.insert(texture.id, opaque);
                        uploaded += 1;
                        self.upload_gen = self.upload_gen.wrapping_add(1);
                        if is_frame {
                            uploaded_frames += 1;
                        }
                    }
                }
                DecodeResult::Missing => {
                    if local {
                        self.missing_local.insert((decoded.key.path, decoded.key.stamp));
                    } else {
                        self.missing_paths.push(decoded.key.path);
                    }
                }
                DecodeResult::Invalid => {
                    if local {
                        self.missing_local.insert((decoded.key.path, decoded.key.stamp));
                    } else if let Some(old) = self.loaded.insert(
                        decoded.key,
                        Entry { texture: empty_texture(), fade_since: None, used: now, local, opaque: false },
                    ) {
                        if old.texture.id != 0 {
                            self.opaque_by_id.remove(&old.texture.id);
                            unsafe { ffi::UnloadTexture(old.texture) };
                        }
                    }
                }
            }
        }
        while let Some(item) = deferred_low.pop_back() {
            self.ready_low.push_front(item);
        }

        self.evict_lru(now);
    }

    /// Drops queued low-priority prefetches (e.g. when switching Store tabs) so stale
    /// off-screen images do not starve the newly visible tab. Any ready item that was
    /// already promoted to visible is preserved in `ready_high` so its pending entry
    /// is never stranded.
    pub fn clear_low_priority(&mut self) {
        if let Some(pool) = &self.pool {
            for key in pool.clear_low() {
                if self.pending.get(&key).is_some_and(|p| !p.visible) {
                    self.pending.remove(&key);
                }
            }
        }
        for decoded in self.ready_low.drain(..) {
            if self.pending.get(&decoded.key).is_some_and(|p| p.visible) {
                self.ready_high.push_back(decoded);
            } else {
                self.pending.remove(&decoded.key);
            }
        }
    }

    /// Drops queued and ready remote artwork decodes (both low-priority prefetches and
    /// stale off-screen visible requests) when switching pages, cards, or platform tabs,
    /// while preserving local app icons. Any remote icon still visible on the next frame
    /// is immediately re-enqueued cleanly during `draw()`.
    pub fn clear_pending_remote(&mut self) {
        if let Some(pool) = &self.pool {
            let _ = pool.clear_remote(&self.pending);
        }
        self.ready_high
            .retain(|d| self.pending.get(&d.key).is_some_and(|p| p.local));
        self.ready_low
            .retain(|d| self.pending.get(&d.key).is_some_and(|p| p.local));
        self.pending.retain(|_, p| p.local);
    }

    fn evict_lru(&mut self, now: f64) {
        // Large remote Store covers expire after ART_KEEP; small remote icons (My ROMs
        // and Store grids) stay warm longer in their own LRU bucket so Store browsing
        // never evicts My ROMs icons. Local app/service icons stay resident.
        let opaque_by_id = &mut self.opaque_by_id;
        self.loaded.retain(|key, entry| {
            let ttl = if key.shape == Shape::Icon { ART_ICON_KEEP } else { ART_KEEP };
            let keep = entry.local || now - entry.used < ttl;
            if !keep && entry.texture.id != 0 {
                opaque_by_id.remove(&entry.texture.id);
                unsafe { ffi::UnloadTexture(entry.texture) };
            }
            keep
        });
        Self::evict_bucket(
            &mut self.loaded,
            &mut self.opaque_by_id,
            false,
            Some(Shape::Frame),
            ART_MAX_REMOTE_FRAMES,
            now,
        );
        Self::evict_bucket(
            &mut self.loaded,
            &mut self.opaque_by_id,
            false,
            Some(Shape::Icon),
            ART_MAX_REMOTE_ICONS,
            now,
        );
        Self::evict_bucket(
            &mut self.loaded,
            &mut self.opaque_by_id,
            true,
            None,
            ART_MAX_LOCAL_ENTRIES,
            now,
        );
    }

    fn evict_bucket(
        loaded: &mut HashMap<ArtKey, Entry>,
        opaque_by_id: &mut HashMap<u32, bool>,
        local: bool,
        shape: Option<Shape>,
        cap: usize,
        now: f64,
    ) {
        let matches = |key: &ArtKey, entry: &Entry| {
            entry.local == local && shape.is_none_or(|s| key.shape == s)
        };
        let count = loaded.iter().filter(|(k, e)| matches(k, e)).count();
        if count <= cap {
            return;
        }
        let excess = count - cap;
        let mut candidates: Vec<(ArtKey, f64)> = loaded
            .iter()
            .filter(|(key, entry)| matches(key, entry) && now - entry.used >= 0.5)
            .map(|(key, entry)| (key.clone(), entry.used))
            .collect();
        candidates.sort_by(|a, b| a.1.total_cmp(&b.1));
        for (key, _) in candidates.into_iter().take(excess) {
            if let Some(entry) = loaded.remove(&key) {
                if entry.texture.id != 0 {
                    opaque_by_id.remove(&entry.texture.id);
                    unsafe { ffi::UnloadTexture(entry.texture) };
                }
            }
        }
    }

    /// Unloads local app/service icons whose package was removed or updated, and clears
    /// stale local missing-icon tombstones so reinstalled icons can load.
    /// Must be called from `prepare_frame()` (BEFORE `BeginDrawing()`).
    pub fn prune_local_icons(&mut self, keep: &HashSet<(&Path, Option<apps::FileId>)>) {
        let opaque_by_id = &mut self.opaque_by_id;
        self.loaded.retain(|key, entry| {
            if !entry.local || key.shape == Shape::BoxArt {
                return true;
            }
            let alive = keep.contains(&(key.path.as_path(), key.stamp));
            if !alive && entry.texture.id != 0 {
                opaque_by_id.remove(&entry.texture.id);
                unsafe { ffi::UnloadTexture(entry.texture) };
            }
            alive
        });
        self.missing_local.retain(|(path, stamp)| keep.contains(&(path.as_path(), *stamp)));
    }

    /// Immediately unloads any cached GPU textures for `path` (called from `prepare_frame`
    /// after a screenshot is deleted) and clears matching pending/tombstone entries.
    pub fn evict_path(&mut self, path: &Path) {
        let opaque_by_id = &mut self.opaque_by_id;
        self.loaded.retain(|key, entry| {
            let keep = key.path != path;
            if !keep && entry.texture.id != 0 {
                opaque_by_id.remove(&entry.texture.id);
                unsafe { ffi::UnloadTexture(entry.texture) };
            }
            keep
        });
        self.pending.retain(|key, _| key.path != path);
        self.missing_local.retain(|(p, _)| p != path);
    }

    pub fn take_missing_paths(&mut self) -> Vec<PathBuf> {
        std::mem::take(&mut self.missing_paths)
    }

    /// True if the uploaded texture with `tex_id` has no transparent pixels.
    pub fn is_opaque(&self, tex_id: u32) -> bool {
        tex_id != 0 && self.opaque_by_id.get(&tex_id).copied().unwrap_or(false)
    }

    /// True unless the local icon at `(path, stamp)` is already loaded and has transparent pixels.
    pub fn local_icon_opaque(&self, path: &Path, stamp: Option<apps::FileId>) -> bool {
        let key = ArtKey { path: path.to_path_buf(), stamp, shape: Shape::Icon, max_dim: 256, safe_root: None };
        self.loaded.get(&key).map_or(true, |e| e.opaque)
    }

    /// Renders a local boxart texture inside a square tile `(x, y, side, side)` without cropping
    /// titles: near-square covers (`0.84..=1.19`) fill edge-to-edge; portrait (FC/SFC/GBA/PSP/MD)
    /// and landscape (SNES/N64/4:3) boxart renders aspect-fit centered over a soft platform-tinted matte card.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_box_art_tile(
        &mut self,
        p: &Painter,
        tex: ffi::Texture2D,
        x: f32,
        y: f32,
        side: f32,
        radius: f32,
        accent: Color,
        grayscale: f32,
        tint: Color,
    ) {
        if tex.id == 0 || side <= 0.0 || tex.width <= 0 || tex.height <= 0 {
            return;
        }
        let pal = p.colors();
        let border = if pal.dark { (0.09f32, 1.0f32) } else { (0.08f32, 0.0f32) };
        let aspect = tex.width as f32 / tex.height as f32;
        if (0.84..=1.19).contains(&aspect) {
            self.draw_frame_styled(
                p,
                tex,
                FrameDraw {
                    x,
                    y,
                    w: side,
                    h: side,
                    radius,
                    scrim: false,
                    tint,
                    window: None,
                    parallax_x: 0.0,
                    zoom: 1.0,
                    border: Some(border),
                },
                grayscale,
            );
            return;
        }

        // Aspect-fit matte card for portrait or landscape boxart (prevents title cropping).
        let base_accent = if grayscale > 0.5 {
            super::glyphs::grayscale_color(accent)
        } else {
            accent
        };
        let matte_top = if pal.dark {
            rayui::theme::mix(base_accent, rayui::theme::rgb(0x161b26), 0.72)
        } else {
            rayui::theme::mix(base_accent, rayui::theme::rgb(0xeef1f6), 0.78)
        };
        let matte_bot = if pal.dark {
            rayui::theme::mix(base_accent, rayui::theme::rgb(0x0d1018), 0.84)
        } else {
            rayui::theme::mix(base_accent, rayui::theme::rgb(0xdce2ec), 0.84)
        };
        super::glyphs::rounded_gradient(p, x, y, side, side, radius, matte_top, matte_bot);
        p.outline(x, y, side, side, radius, 1.0, super::glyphs::hairline(p));

        let pad = (side * 0.055).clamp(3.0, 8.0);
        let max_w = (side - pad * 2.0).max(8.0);
        let max_h = (side - pad * 2.0).max(8.0);
        let (dw, dh) = if aspect >= 1.0 {
            (max_w, (max_w / aspect).max(4.0))
        } else {
            ((max_h * aspect).max(4.0), max_h)
        };
        let dx = x + (side - dw) * 0.5;
        let dy = y + (side - dh) * 0.5;
        p.shadow(dx, dy + 1.0, dw, dh, 3.0, 6.0, 0.35);
        self.draw_frame_styled(
            p,
            tex,
            FrameDraw {
                x: dx,
                y: dy,
                w: dw,
                h: dh,
                radius: 3.0,
                scrim: false,
                tint,
                window: None,
                parallax_x: 0.0,
                zoom: 1.0,
                border: Some(border),
            },
            grayscale,
        );
    }

    /// Draws a texture with GPU smooth reading scrim, antialiased rounded corners,
    /// aspect-preserving crop, parallax, Ken Burns zoom, and optional rounded slide
    /// window clipping.
    pub fn draw_frame(&mut self, p: &Painter, texture: ffi::Texture2D, draw: FrameDraw) {
        self.draw_frame_styled(p, texture, draw, 0.0);
    }

    /// Like [`ArtCache::draw_frame`], with GPU desaturation (`grayscale` in `0.0..=1.0`).
    pub fn draw_frame_styled(&mut self, p: &Painter, texture: ffi::Texture2D, draw: FrameDraw, grayscale: f32) {
        if texture.id == 0 || draw.w <= 0.0 || draw.h <= 0.0 || draw.tint.a == 0 {
            return;
        }
        let tex_opaque = self.is_opaque(texture.id);
        let shader = self.frame_shader.get_or_insert_with(FrameShader::load);
        if !shader.ready() {
            p.texture(texture, draw.x, draw.y, draw.w, draw.h, draw.tint);
            return;
        }
        let uv = cover_uv_rect(
            texture.width as f32,
            texture.height as f32,
            draw.w,
            draw.h,
            draw.zoom,
            draw.parallax_x,
        );
        let aa = (1.0 / p.scale.max(0.5)).clamp(0.5, 2.0);
        let card = [draw.w, draw.h, draw.radius.max(0.0), 1.0 / aa];
        let (win, win_r) = match draw.window {
            Some((wx, wy, ww, wh, wr))
                if (wx - draw.x).abs() < 0.25
                    && (wy - draw.y).abs() < 0.25
                    && (ww - draw.w).abs() < 0.25
                    && (wh - draw.h).abs() < 0.25
                    && wr <= draw.radius + 0.25 =>
            {
                ([0.0, 0.0, draw.w, draw.h], 0.0)
            }
            Some((wx, wy, ww, wh, wr)) => ([wx - draw.x, wy - draw.y, ww, wh], wr.max(0.0)),
            None => ([0.0, 0.0, draw.w, draw.h], 0.0),
        };
        let (border_a, border_luma) = draw.border.unwrap_or((0.0, 0.0));
        let fx = [win_r, if draw.scrim { 1.0 } else { 0.0 }, border_a, border_luma];
        let fx2 = [grayscale.clamp(0.0, 1.0), 0.0f32, 0.0, 0.0];
        let opaque = tex_opaque && draw.radius <= 0.0 && win_r <= 0.0 && draw.tint.a == 255 && p.opacity >= 0.999;
        p.without_pass(|| unsafe {
            ffi::BeginShaderMode(shader.shader);
            if opaque {
                ffi::rlDisableColorBlend();
            }
            ffi::SetShaderValue(
                shader.shader,
                shader.loc_card,
                card.as_ptr().cast(),
                ShaderUniformDataType::SHADER_UNIFORM_VEC4 as i32,
            );
            ffi::SetShaderValue(
                shader.shader,
                shader.loc_uv,
                uv.as_ptr().cast(),
                ShaderUniformDataType::SHADER_UNIFORM_VEC4 as i32,
            );
            if shader.loc_win >= 0 {
                ffi::SetShaderValue(
                    shader.shader,
                    shader.loc_win,
                    win.as_ptr().cast(),
                    ShaderUniformDataType::SHADER_UNIFORM_VEC4 as i32,
                );
            }
            ffi::SetShaderValue(
                shader.shader,
                shader.loc_fx,
                fx.as_ptr().cast(),
                ShaderUniformDataType::SHADER_UNIFORM_VEC4 as i32,
            );
            if shader.loc_fx2 >= 0 {
                ffi::SetShaderValue(
                    shader.shader,
                    shader.loc_fx2,
                    fx2.as_ptr().cast(),
                    ShaderUniformDataType::SHADER_UNIFORM_VEC4 as i32,
                );
            }
            p.texture(texture, draw.x, draw.y, draw.w, draw.h, draw.tint);
            ffi::EndShaderMode();
            if opaque {
                ffi::rlEnableColorBlend();
            }
        });
    }

    /// Draws a batch of identically sized square icons under a single `FrameShader`
    /// bind, avoiding per-tile shader switches and rlgl VBO ring flushes on Mali GPUs.
    /// Any non-square texture falls back cleanly to [`ArtCache::draw_frame`].
    pub fn draw_square_frames_batch(
        &mut self,
        p: &Painter,
        side: f32,
        radius: f32,
        tiles: &[(ffi::Texture2D, f32, f32)],
    ) {
        self.draw_square_frames_batch_styled(
            p,
            side,
            radius,
            tiles,
            0.0,
            Color { r: 255, g: 255, b: 255, a: 255 },
        );
    }

    /// Like [`ArtCache::draw_square_frames_batch`], with GPU desaturation (`grayscale` in `0.0..=1.0`)
    /// and a uniform color `tint` applied to every tile in the batch.
    pub fn draw_square_frames_batch_styled(
        &mut self,
        p: &Painter,
        side: f32,
        radius: f32,
        tiles: &[(ffi::Texture2D, f32, f32)],
        grayscale: f32,
        tint: Color,
    ) {
        if tiles.is_empty() || side <= 0.0 {
            return;
        }
        let gray = grayscale.clamp(0.0, 1.0);
        let shader_ready = self.frame_shader.get_or_insert_with(FrameShader::load).ready();
        if !shader_ready {
            for &(tex, x, y) in tiles {
                if tex.id != 0 {
                    p.texture(tex, x, y, side, side, tint);
                }
            }
            return;
        }
        let mut non_square: Vec<(ffi::Texture2D, f32, f32)> = Vec::new();
        let aa = (1.0 / p.scale.max(0.5)).clamp(0.5, 2.0);
        let card = [side, side, radius.max(0.0), 1.0 / aa];
        let uv = [0.0f32, 0.0, 1.0, 1.0];
        let win = [0.0f32, 0.0, side, side];
        let border = if p.colors().dark { (0.09f32, 1.0f32) } else { (0.08f32, 0.0f32) };
        let fx = [0.0f32, 0.0, border.0, border.1];
        let fx2 = [gray, 0.0f32, 0.0, 0.0];
        let has_square = tiles.iter().any(|&(tex, _, _)| tex.id != 0 && tex.width == tex.height);
        if has_square {
            if let Some(shader) = self.frame_shader.as_ref() {
                p.without_pass(|| {
                    unsafe {
                        ffi::BeginShaderMode(shader.shader);
                        ffi::SetShaderValue(
                            shader.shader,
                            shader.loc_card,
                            card.as_ptr().cast(),
                            ShaderUniformDataType::SHADER_UNIFORM_VEC4 as i32,
                        );
                        ffi::SetShaderValue(
                            shader.shader,
                            shader.loc_uv,
                            uv.as_ptr().cast(),
                            ShaderUniformDataType::SHADER_UNIFORM_VEC4 as i32,
                        );
                        if shader.loc_win >= 0 {
                            ffi::SetShaderValue(
                                shader.shader,
                                shader.loc_win,
                                win.as_ptr().cast(),
                                ShaderUniformDataType::SHADER_UNIFORM_VEC4 as i32,
                            );
                        }
                        ffi::SetShaderValue(
                            shader.shader,
                            shader.loc_fx,
                            fx.as_ptr().cast(),
                            ShaderUniformDataType::SHADER_UNIFORM_VEC4 as i32,
                        );
                        if shader.loc_fx2 >= 0 {
                            ffi::SetShaderValue(
                                shader.shader,
                                shader.loc_fx2,
                                fx2.as_ptr().cast(),
                                ShaderUniformDataType::SHADER_UNIFORM_VEC4 as i32,
                            );
                        }
                    }
                    for &(tex, x, y) in tiles {
                        if tex.id == 0 {
                            continue;
                        }
                        if tex.width != tex.height {
                            non_square.push((tex, x, y));
                            continue;
                        }
                        p.texture(tex, x, y, side, side, tint);
                    }
                    unsafe { ffi::EndShaderMode() };
                });
            }
        } else {
            for &(tex, x, y) in tiles {
                if tex.id != 0 {
                    non_square.push((tex, x, y));
                }
            }
        }
        for (tex, x, y) in non_square {
            self.draw_frame_styled(
                p,
                tex,
                FrameDraw {
                    x,
                    y,
                    w: side,
                    h: side,
                    radius,
                    scrim: false,
                    tint,
                    window: None,
                    parallax_x: 0.0,
                    zoom: 1.0,
                    border: Some(border),
                },
                gray,
            );
        }
    }

    fn remote_key(&self, path: &Path, shape: Shape) -> ArtKey {
        let max_dim = if matches!(shape, Shape::Icon | Shape::BoxArt) { 256 } else { self.frame_max_dim };
        ArtKey { path: path.to_path_buf(), stamp: None, shape, max_dim, safe_root: None }
    }

    fn screenshot_key(&self, profile_dir: &Path, path: &Path) -> ArtKey {
        ArtKey {
            path: path.to_path_buf(),
            stamp: None,
            shape: Shape::Frame,
            max_dim: self.frame_max_dim,
            safe_root: Some(SafeReadRoot::ProfileScreenshot(profile_dir.to_path_buf())),
        }
    }

    fn rom_boxart_key(&self, vol_root: &Path, path: &Path) -> ArtKey {
        ArtKey {
            path: path.to_path_buf(),
            stamp: None,
            shape: Shape::BoxArt,
            max_dim: 256,
            safe_root: Some(SafeReadRoot::RomVolume(vol_root.to_path_buf())),
        }
    }

    /// Requests an aspect-preserving local ROM boxart cover validated via `O_NOFOLLOW`
    /// inside `vol_root` (≤ 16 MiB, ≤ 4096×4096) and cached in the 32 MiB `art-v1` RGBA8 cache.
    pub fn request_rom_boxart(
        &mut self,
        vol_root: &Path,
        path: &Path,
        visible: bool,
        now: f64,
    ) -> Option<ffi::Texture2D> {
        if self.missing_local.contains(&(path.to_path_buf(), None)) {
            return None;
        }
        let key = self.rom_boxart_key(vol_root, path);
        self.lookup(key, true, visible, now).map(|(tex, _)| tex)
    }

    /// Clears any local missing/invalid tombstones under `path` (e.g. when a user changes custom cover).
    pub fn clear_local_tombstone(&mut self, path: &Path) {
        self.missing_local.retain(|(p, _)| p != path);
    }

    pub fn get_screenshot(&mut self, profile_dir: &Path, path: &Path, now: f64) -> Option<(ffi::Texture2D, f32)> {
        let key = self.screenshot_key(profile_dir, path);
        self.lookup(key, false, true, now)
    }

    pub fn prefetch_screenshot(&mut self, profile_dir: &Path, path: &Path, now: f64) {
        let key = self.screenshot_key(profile_dir, path);
        if let Some(entry) = self.loaded.get_mut(&key) {
            entry.used = now;
        } else {
            self.enqueue(key, false, false);
        }
    }

    /// Looks up Store artwork (non-blocking; queues decode if missing, zero GL calls).
    pub fn get(&mut self, path: &Path, shape: Shape, now: f64) -> Option<(ffi::Texture2D, f32)> {
        self.lookup(self.remote_key(path, shape), false, true, now)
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
        if self.missing_local.contains(&(path.to_path_buf(), stamp)) {
            return None;
        }
        self.lookup(
            ArtKey { path: path.to_path_buf(), stamp, shape: Shape::Icon, max_dim: 256, safe_root: None },
            true,
            visible,
            now,
        )
            .map(|(texture, _)| texture)
    }

    pub fn prefetch(&mut self, path: &Path, shape: Shape, now: f64) {
        let key = self.remote_key(path, shape);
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
                if let Some(pos) = self.ready_low.iter().position(|d| d.key == key) {
                    if let Some(decoded) = self.ready_low.remove(pos) {
                        self.ready_high.push_back(decoded);
                    }
                } else if let Some(pool) = &self.pool {
                    pool.promote(&key);
                }
            }
            return;
        }
        if self.pool.is_none() {
            self.pool = DecodePool::start(self.cache_dir.clone());
        }
        if let Some(pool) = &self.pool {
            self.pending.insert(key.clone(), Pending { visible, local });
            pool.enqueue(key, visible);
        }
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty() || !self.ready_high.is_empty() || !self.ready_low.is_empty()
    }

    /// True while any decode/upload is pending or a visible texture is still fading in.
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
        self.frame_shader = None;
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
        let mut cache = ArtCache::with_cache_dir(None);
        let path = PathBuf::from("/nonexistent/gizlet-art-test-missing.png");
        assert!(cache.get(&path, Shape::Icon, 1.0).is_none());
        assert!(cache.has_pending());
        let deadline = Instant::now() + Duration::from_secs(2);
        while cache.has_pending() && Instant::now() < deadline {
            cache.prepare_frame(1.1, false);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!cache.has_pending());
        assert_eq!(cache.take_missing_paths(), vec![path]);
        assert!(cache.loaded.is_empty());
    }

    #[test]
    fn missing_local_icon_sets_tombstone_and_stops_retrying_until_pruned() {
        let mut cache = ArtCache::with_cache_dir(None);
        let path = PathBuf::from("/nonexistent/gizlet-local-icon.png");
        assert!(cache.request_icon(&path, None, true, 1.0).is_none());
        let deadline = Instant::now() + Duration::from_secs(2);
        while cache.has_pending() && Instant::now() < deadline {
            cache.prepare_frame(1.1, false);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!cache.has_pending());
        // Tombstone prevents 60 Hz retry.
        assert!(cache.request_icon(&path, None, true, 1.2).is_none());
        assert!(!cache.has_pending());
        // Pruning with empty keep-set clears the tombstone.
        cache.prune_local_icons(&HashSet::new());
        assert!(cache.missing_local.is_empty());
    }

    #[test]
    fn visible_request_promotes_queued_prefetch_item() {
        let mut state = QueueState::default();
        let k1 = ArtKey { path: PathBuf::from("/a.png"), stamp: None, shape: Shape::Icon, max_dim: 256, safe_root: None };
        let k2 = ArtKey { path: PathBuf::from("/b.png"), stamp: None, shape: Shape::Icon, max_dim: 256, safe_root: None };
        state.low.push_back(k1.clone());
        state.low.push_back(k2.clone());
        if let Some(pos) = state.low.iter().position(|item| item == &k2) {
            let item = state.low.remove(pos).unwrap();
            state.high.push_back(item);
        }
        assert_eq!(state.high.pop_front(), Some(k2));
        assert_eq!(state.low.pop_front(), Some(k1));
    }

    #[test]
    fn inbox_temp_icons_skip_persistent_disk_cache() {
        assert!(skip_disk_cache(Path::new("/run/gizlet-inbox/icons/demo.png")));
        assert!(!skip_disk_cache(Path::new("/data/device/store/cache/demo.png")));
    }

    #[test]
    fn disk_cache_roundtrips_and_invalidates_on_stamp_change() {
        let dir = std::env::temp_dir().join(format!("gizlet-art-disk-cache-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let key = ArtKey { path: PathBuf::from("/app/cover.png"), stamp: None, shape: Shape::Frame, max_dim: 640, safe_root: None };
        let prepared = Prepared {
            pixels: vec![12, 34, 56, 255, 78, 90, 12, 255, 1, 2, 3, 255, 4, 5, 6, 255],
            width: 2,
            height: 2,
            format: ffi::PixelFormat::PIXELFORMAT_UNCOMPRESSED_R8G8B8A8 as i32,
            opaque: true,
        };
        let stamp = (1_700_000_000, 123, 4096);
        write_cached_rgba(&dir, &key, stamp, &prepared);
        let hit = read_cached_rgba(&dir, &key, stamp).expect("disk cache hit");
        assert_eq!((hit.width, hit.height), (2, 2));
        assert_eq!(hit.pixels, prepared.pixels);
        assert!(hit.opaque);
        assert!(read_cached_rgba(&dir, &key, (1_700_000_001, 123, 4096)).is_none());

        // Bumped CACHE_VERSION must reject stale v1 cached icons (which were pre-clipped).
        let cached_path = cache_file_path(&dir, &key);
        let mut stale = fs::read(&cached_path).expect("read cached file");
        let payload_len = stale.len() - CACHE_FOOTER_LEN;
        stale[4..8].copy_from_slice(&1u32.to_le_bytes());
        let sum = fnv1a(&stale[..payload_len]).to_le_bytes();
        stale[payload_len..].copy_from_slice(&sum);
        fs::write(&cached_path, &stale).expect("write v1 file");
        assert!(read_cached_rgba(&dir, &key, stamp).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pixels_opaque_detects_transparent_pixels() {
        assert!(pixels_opaque(&[10, 20, 30, 255, 40, 50, 60, 255]));
        assert!(!pixels_opaque(&[10, 20, 30, 255, 40, 50, 60, 254]));
        assert!(!pixels_opaque(&[]));
    }

    #[test]
    fn clear_low_priority_retains_promoted_ready_items_and_clears_unpromoted_pending() {
        let mut cache = ArtCache::with_cache_dir(None);
        let promoted = cache.remote_key(Path::new("/promoted.png"), Shape::Frame);
        let stale = cache.remote_key(Path::new("/stale.png"), Shape::Frame);
        cache.pending.insert(promoted.clone(), Pending { visible: false, local: false });
        cache.pending.insert(stale.clone(), Pending { visible: false, local: false });
        cache.ready_low.push_back(Decoded { key: promoted.clone(), result: DecodeResult::Invalid });
        cache.ready_low.push_back(Decoded { key: stale.clone(), result: DecodeResult::Invalid });

        // Promote one ready_low entry to visible (e.g. card scrolled into view before upload),
        // then clear low-priority prefetches on a tab switch.
        cache.enqueue(promoted.clone(), false, true);
        cache.clear_low_priority();

        assert!(cache.ready_low.is_empty());
        assert!(!cache.pending.contains_key(&stale), "discarded low item must clear its pending entry");
        assert!(cache.pending.contains_key(&promoted), "promoted visible item must stay pending until uploaded");
        assert_eq!(cache.ready_high.len(), 1);
        assert_eq!(cache.ready_high[0].key, promoted);
    }

    #[test]
    fn cover_uv_rect_centers_aspect_crop_and_stays_in_unit_bounds() {
        let uv = cover_uv_rect(1280.0, 720.0, 600.0, 300.0, 1.04, 0.12);
        assert!(uv[0] >= 0.0 && uv[0] + uv[2] <= 1.0001);
        assert!(uv[1] >= 0.0 && uv[1] + uv[3] <= 1.0001);
        assert!(uv[2] > 0.0 && uv[3] > 0.0);
    }

    #[test]
    fn frame_max_dim_quantizes_and_namespaces_disk_cache_keys() {
        use crate::ui::quantized_frame_max_dim;
        assert_eq!(quantized_frame_max_dim(640), 640);
        assert_eq!(quantized_frame_max_dim(720), 768);
        assert_eq!(quantized_frame_max_dim(1024), 1024);
        assert_eq!(quantized_frame_max_dim(1920), 1024);
        let dir = Path::new("art-v1-test");
        let path = Path::new("hero.png");
        let mut cache = ArtCache::with_cache_dir(None);
        let old = cache.remote_key(path, Shape::Frame);
        let icon = cache.remote_key(path, Shape::Icon);
        let old_path = cache_file_path(dir, &old);
        cache.frame_max_dim = 1024;
        let new = cache.remote_key(path, Shape::Frame);
        assert_ne!(old, new);
        assert_eq!(old_path, cache_file_path(dir, &old));
        assert_ne!(old_path, cache_file_path(dir, &new));
        assert_eq!(icon, cache.remote_key(path, Shape::Icon));
    }

    #[test]
    fn clear_pending_remote_drops_remote_high_and_low_but_preserves_local_icons() {
        let mut cache = ArtCache::with_cache_dir(None);
        let remote_hi = cache.remote_key(Path::new("/remote-hi.png"), Shape::Icon);
        let remote_lo = cache.remote_key(Path::new("/remote-lo.png"), Shape::Icon);
        let local_hi = ArtKey {
            path: PathBuf::from("/local-icon.png"),
            stamp: None,
            shape: Shape::Icon,
            max_dim: 256,
            safe_root: None,
        };
        cache.pending.insert(remote_hi.clone(), Pending { visible: true, local: false });
        cache.pending.insert(remote_lo.clone(), Pending { visible: false, local: false });
        cache.pending.insert(local_hi.clone(), Pending { visible: true, local: true });
        cache.ready_high.push_back(Decoded { key: remote_hi.clone(), result: DecodeResult::Invalid });
        cache.ready_high.push_back(Decoded { key: local_hi.clone(), result: DecodeResult::Invalid });
        cache.ready_low.push_back(Decoded { key: remote_lo.clone(), result: DecodeResult::Invalid });

        cache.clear_pending_remote();

        assert!(!cache.pending.contains_key(&remote_hi));
        assert!(!cache.pending.contains_key(&remote_lo));
        assert!(cache.pending.contains_key(&local_hi));
        assert!(cache.ready_low.is_empty());
        assert_eq!(cache.ready_high.len(), 1);
        assert_eq!(cache.ready_high[0].key, local_hi);
    }

    #[test]
    fn remote_icon_lru_is_insulated_from_store_frames_and_keeps_longer_ttl() {
        let mut cache = ArtCache::with_cache_dir(None);
        let rom_icon = cache.remote_key(Path::new("/rom-icon.png"), Shape::Icon);
        cache.loaded.insert(
            rom_icon.clone(),
            Entry { texture: empty_texture(), fade_since: None, used: 10.0, local: false, opaque: true },
        );
        // Flood the Store Frame bucket beyond ART_MAX_REMOTE_FRAMES.
        for i in 0..(ART_MAX_REMOTE_FRAMES + 10) {
            let key = cache.remote_key(Path::new(&format!("/store-cover-{i}.png")), Shape::Frame);
            cache.loaded.insert(
                key,
                Entry {
                    texture: empty_texture(),
                    fade_since: None,
                    used: 20.0 + i as f64 * 0.1,
                    local: false,
                    opaque: true,
                },
            );
        }

        // At t = 75.0 (past 60 s Frame TTL for t=10, still within 300 s Icon TTL):
        // Store Frames are capped to ART_MAX_REMOTE_FRAMES, while the remote ROM icon stays warm.
        cache.evict_lru(75.0);
        assert!(
            cache.loaded.contains_key(&rom_icon),
            "Store Frame churn and 60 s Frame TTL must not evict remote Shape::Icon entries"
        );
        let frame_count = cache.loaded.keys().filter(|k| k.shape == Shape::Frame).count();
        assert_eq!(frame_count, ART_MAX_REMOTE_FRAMES);

        // At t = 90.0 (> 60 s past all Store Frames' last use): all Store Frames expire,
        // while the remote ROM icon (used at t = 10.0) remains warm.
        cache.evict_lru(90.0);
        assert_eq!(cache.loaded.keys().filter(|k| k.shape == Shape::Frame).count(), 0);
        assert!(cache.loaded.contains_key(&rom_icon));

        // Past ART_ICON_KEEP (300 s), unused remote icons expire cleanly.
        cache.evict_lru(315.0);
        assert!(!cache.loaded.contains_key(&rom_icon));
    }
}
