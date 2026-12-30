//! One icon contour for artwork, placeholders, shadows, and focus rings.
//!
//! All 7 tile sizes (`[162, 120, 60, 124, 108, 116, 186]`) are baked as 2×
//! supersampled 4-layer single-channel masks (0 = drop shadow, 1 = fill,
//! 2 = inner border, 3 = focus ring + outer halo), persisted to `masks-v1/`
//! as compact `.a8` files, and uploaded as `GRAY_ALPHA` (`[255, a]`, 2× less
//! VRAM than RGBA8) so every tile and its focus ring render in 4-vertex
//! `RL_QUADS` without `DrawTriangleStrip` batch breaks.

use rayui::ffi::{self, Color, Rectangle, Vector2};
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::{alpha, mix, rgb};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// The corners' radius as a fraction of the side: 1/φ², the golden-section
/// split. Each straight edge between two corners is then 1/φ³ of the side,
/// and radius : straight edge = φ.
const CORNER_SPAN: f32 = 0.381_966;
const CORNER_STEPS: usize = 24;
const PERIMETER_POINTS: usize = 4 * (CORNER_STEPS + 1) + 1;
const MASK_SCALE: usize = 2;
/// Padding around the tile contour (in logical units) — roomy enough for both
/// the drop shadow (offset 8+3.5) and the 4th-layer focus ring + outer halo (gap 2.5 + 9.0 = 11.5).
const MASK_PAD: usize = 14;
const MASK_LAYERS: usize = 4;
const CACHE_MAGIC: &[u8; 4] = b"GZTM";
const CACHE_VERSION: u32 = 2;

#[derive(Clone, Copy)]
struct Vertex {
    position: Vector2,
    normal: Vector2,
}

/// A square whose corners are quarter circles of radius [`CORNER_SPAN`],
/// starting at the golden-section split of each edge.
fn contour() -> &'static [Vertex; PERIMETER_POINTS] {
    static CONTOUR: OnceLock<[Vertex; PERIMETER_POINTS]> = OnceLock::new();
    CONTOUR.get_or_init(|| {
        let corner: [Vertex; CORNER_STEPS + 1] = std::array::from_fn(|index| {
            // From the top edge to the left edge, around the center (CORNER_SPAN, CORNER_SPAN).
            let angle = index as f32 / CORNER_STEPS as f32 * std::f32::consts::FRAC_PI_2;
            let (sin, cos) = angle.sin_cos();
            Vertex {
                position: Vector2 { x: CORNER_SPAN * (1.0 - sin), y: CORNER_SPAN * (1.0 - cos) },
                normal: Vector2 { x: -sin, y: -cos },
            }
        });
        std::array::from_fn(|index| {
            let Vertex { position, normal } = corner[index % corner.len()];
            let (position, normal) = match index / corner.len() {
                1 => (Vector2 { x: position.y, y: 1.0 - position.x }, Vector2 { x: normal.y, y: -normal.x }),
                2 => (Vector2 { x: 1.0 - position.x, y: 1.0 - position.y }, Vector2 { x: -normal.x, y: -normal.y }),
                3 => (Vector2 { x: 1.0 - position.y, y: position.x }, Vector2 { x: -normal.y, y: normal.x }),
                _ => (position, normal),
            };
            Vertex { position, normal }
        })
    })
}

/// Antialias the four corners while preserving the artwork's own transparency.
#[allow(dead_code)]
pub(super) fn clip_icon(pixels: &mut [Color], size: usize) {
    let corner = &contour()[..=CORNER_STEPS];
    let side = size as f32;
    for row in 0..(CORNER_SPAN * side).ceil() as usize {
        let y = row as f32 + 0.5;
        let next = corner.partition_point(|vertex| vertex.position.y * side < y);
        if next == corner.len() {
            break;
        }
        let start = corner[next - 1].position;
        let end = corner[next].position;
        let dx = end.x - start.x;
        let dy = end.y - start.y;
        let edge = start.x * side + (y - start.y * side) * dx / dy;
        let normal_x = dy / dx.hypot(dy);
        let end_column = ((edge + 0.5 / normal_x) as usize + 1).min(row + 1);
        for column in 0..end_column {
            let coverage = (0.5 + (column as f32 + 0.5 - edge) * normal_x).clamp(0.0, 1.0);
            let reflections = if row == column { 1 } else { 2 };
            for (row, column) in [(row, column), (column, row)].into_iter().take(reflections) {
                let opposite_row = size - 1 - row;
                let opposite_column = size - 1 - column;
                for index in [
                    row * size + column,
                    row * size + opposite_column,
                    opposite_row * size + column,
                    opposite_row * size + opposite_column,
                ] {
                    pixels[index].a = (pixels[index].a as f32 * coverage).round() as u8;
                }
            }
        }
    }
}

pub(super) struct Tile {
    pub x: f32,
    pub y: f32,
    pub size: f32,
}

const MAX_MASK_UPLOADS_PER_FRAME: usize = 3;
const MAX_MASK_UPLOAD_BUDGET: Duration = Duration::from_millis(2);

struct BakedMask {
    size: usize,
    side: i32,
    alpha: Vec<u8>,
}

struct MaskWorker {
    send: Sender<usize>,
    ready: Receiver<BakedMask>,
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn mask_cache_path(dir: &Path, size: usize) -> PathBuf {
    dir.join(format!("mask-{size}-v{CACHE_VERSION}.a8"))
}

fn read_cached_mask(dir: &Path, size: usize, expected_side: usize) -> Option<Vec<u8>> {
    let data = std::fs::read(mask_cache_path(dir, size)).ok()?;
    let expected_pixels = expected_side * expected_side * MASK_LAYERS;
    if data.len() != 24 + expected_pixels + 8 {
        return None;
    }
    let (payload, tail) = data.split_at(data.len() - 8);
    let stored_sum = u64::from_le_bytes(tail.try_into().ok()?);
    if fnv1a(payload) != stored_sum {
        return None;
    }
    if &payload[0..4] != CACHE_MAGIC {
        return None;
    }
    let ver = u32::from_le_bytes(payload[4..8].try_into().ok()?);
    let stored_size = u32::from_le_bytes(payload[8..12].try_into().ok()?) as usize;
    let stored_side = u32::from_le_bytes(payload[12..16].try_into().ok()?) as usize;
    let stored_pad = u32::from_le_bytes(payload[16..20].try_into().ok()?) as usize;
    let stored_layers = u32::from_le_bytes(payload[20..24].try_into().ok()?) as usize;
    if ver != CACHE_VERSION
        || stored_size != size
        || stored_side != expected_side
        || stored_pad != MASK_PAD
        || stored_layers != MASK_LAYERS
    {
        return None;
    }
    Some(payload[24..].to_vec())
}

fn write_cached_mask(dir: &Path, size: usize, side: usize, alpha: &[u8]) {
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let mut buf = Vec::with_capacity(24 + alpha.len() + 8);
    buf.extend_from_slice(CACHE_MAGIC);
    buf.extend_from_slice(&CACHE_VERSION.to_le_bytes());
    buf.extend_from_slice(&(size as u32).to_le_bytes());
    buf.extend_from_slice(&(side as u32).to_le_bytes());
    buf.extend_from_slice(&(MASK_PAD as u32).to_le_bytes());
    buf.extend_from_slice(&(MASK_LAYERS as u32).to_le_bytes());
    buf.extend_from_slice(alpha);
    buf.extend_from_slice(&fnv1a(&buf).to_le_bytes());
    let dst = mask_cache_path(dir, size);
    let tmp = dir.join(format!("mask-{size}-v{CACHE_VERSION}.tmp.{}", std::process::id()));
    if std::fs::write(&tmp, buf).is_ok() {
        if std::fs::rename(&tmp, &dst).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

fn load_or_bake_mask(cache_dir: Option<&Path>, size: usize) -> BakedMask {
    let side = mask_side(size);
    if let Some(dir) = cache_dir {
        if let Some(alpha) = read_cached_mask(dir, size, side) {
            return BakedMask { size, side: side as i32, alpha };
        }
    }
    let alpha = mask_alpha_layers(size);
    if let Some(dir) = cache_dir {
        write_cached_mask(dir, size, side, &alpha);
    }
    BakedMask { size, side: side as i32, alpha }
}

impl MaskWorker {
    fn start(cache_dir: Option<PathBuf>) -> Option<Self> {
        let (send, requests) = mpsc::channel::<usize>();
        let (done, ready) = mpsc::channel::<BakedMask>();
        std::thread::Builder::new()
            .name("tile-masks".into())
            .spawn(move || {
                while let Ok(size) = requests.recv() {
                    let baked = load_or_bake_mask(cache_dir.as_deref(), size);
                    if done.send(baked).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self { send, ready })
    }
}

pub(super) struct TileMasks {
    cache_dir: Option<PathBuf>,
    loaded: HashMap<usize, ffi::Texture2D>,
    requested: HashSet<usize>,
    ready_queue: VecDeque<BakedMask>,
    worker: Option<MaskWorker>,
}

impl Default for TileMasks {
    fn default() -> Self {
        let dir = gizlet_launcher::paths::prefix().join("device/cache/launcher/masks-v1");
        Self::with_cache_dir(Some(dir))
    }
}

#[derive(Clone, Copy)]
pub(super) struct TileMask(ffi::Texture2D);

fn mask_side(size: usize) -> usize {
    (size + MASK_PAD * 2) * MASK_SCALE
}

impl TileMasks {
    pub fn with_cache_dir(cache_dir: Option<PathBuf>) -> Self {
        Self {
            cache_dir,
            loaded: HashMap::new(),
            requested: HashSet::new(),
            ready_queue: VecDeque::new(),
            worker: None,
        }
    }

    fn enqueue(&mut self, size: usize) {
        if self.loaded.contains_key(&size) || !self.requested.insert(size) {
            return;
        }
        if self.worker.is_none() {
            self.worker = MaskWorker::start(self.cache_dir.clone());
        }
        if let Some(worker) = &self.worker {
            if worker.send.send(size).is_err() {
                self.worker = None;
                self.requested.remove(&size);
            }
        } else {
            self.requested.remove(&size);
        }
    }

    /// Uploads pre-baked tile masks before `BeginDrawing()` (zero rasterization or upload in draw).
    pub fn prepare_frame(&mut self) {
        if let Some(worker) = &self.worker {
            loop {
                match worker.ready.try_recv() {
                    Ok(baked) => self.ready_queue.push_back(baked),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        self.worker = None;
                        self.requested.retain(|size| self.loaded.contains_key(size));
                        break;
                    }
                }
            }
        }
        let start = Instant::now();
        let mut uploaded = 0usize;
        let mut scratch: Vec<u8> = Vec::new();
        while uploaded < MAX_MASK_UPLOADS_PER_FRAME {
            if uploaded > 0 && start.elapsed() >= MAX_MASK_UPLOAD_BUDGET {
                break;
            }
            let Some(baked) = self.ready_queue.pop_front() else { break };
            scratch.clear();
            scratch.reserve(baked.alpha.len() * 2);
            for &a in &baked.alpha {
                scratch.push(255);
                scratch.push(a);
            }
            let image = ffi::Image {
                data: scratch.as_mut_ptr().cast(),
                width: baked.side,
                height: baked.side * MASK_LAYERS as i32,
                mipmaps: 1,
                format: ffi::PixelFormat::PIXELFORMAT_UNCOMPRESSED_GRAY_ALPHA as i32,
            };
            let texture = unsafe {
                let texture = ffi::LoadTextureFromImage(image);
                if texture.id != 0 {
                    ffi::SetTextureFilter(texture, ffi::TextureFilter::TEXTURE_FILTER_BILINEAR as i32);
                    ffi::SetTextureWrap(texture, ffi::TextureWrap::TEXTURE_WRAP_CLAMP as i32);
                }
                texture
            };
            self.loaded.insert(baked.size, texture);
            uploaded += 1;
        }
    }

    pub fn has_pending(&self) -> bool {
        !self.ready_queue.is_empty() || self.requested.iter().any(|size| !self.loaded.contains_key(size))
    }

    /// Looks up the theme-shared mask for `size`. Never rasterizes or uploads on the render thread:
    /// an uncached size is queued for the background worker and falls back to vector drawing until ready.
    pub fn get(&mut self, size: usize) -> Option<TileMask> {
        if let Some(&texture) = self.loaded.get(&size) {
            return (texture.id != 0).then_some(TileMask(texture));
        }
        self.enqueue(size);
        None
    }
}

impl Drop for TileMasks {
    fn drop(&mut self) {
        self.worker = None;
        if !unsafe { ffi::IsWindowReady() } {
            return;
        }
        for texture in self.loaded.values().filter(|texture| texture.id != 0) {
            unsafe { ffi::UnloadTexture(*texture) };
        }
    }
}

/// Bakes a 4-layer single-channel alpha strip (shadow, fill, inner border, focus ring + halo)
/// so dark and light themes share the same texture and tint by `pal.shadow` / `focus_color`.
fn mask_alpha_layers(size: usize) -> Vec<u8> {
    let side = mask_side(size);
    let layer_len = side * side;
    let mut pixels = vec![0u8; layer_len * MASK_LAYERS];
    let shape = Tile { x: MASK_PAD as f32, y: MASK_PAD as f32, size: size as f32 };
    let shadow = Tile { y: shape.y + 3.5, ..shape };
    // Layer 0: soft 4-step drop shadow.
    for step in 1..=4 {
        let offset = step as f32 * 2.0;
        let opacity = alpha(Color { a: 255, ..rgb(0xffffff) }, 0.2 * (1.0 - offset / 10.0)).a;
        raster_mask(&shadow, side, offset, |index, coverage| {
            let a = &mut pixels[index];
            let over = coverage * f32::from(opacity);
            *a = (over + f32::from(*a) * (1.0 - over / 255.0)).round() as u8;
        });
    }
    // Layer 1 (fill) and Layer 2 (2 lu inner border).
    raster_mask(&shape, side, 0.0, |index, coverage| {
        let opacity = (coverage * 255.0).round() as u8;
        pixels[layer_len + index] = opacity;
        pixels[2 * layer_len + index] = opacity;
    });
    raster_mask(&shape, side, -2.0, |index, coverage| {
        let a = &mut pixels[2 * layer_len + index];
        *a = a.saturating_sub((coverage * 255.0).round() as u8);
    });

    // Layer 3: focus ring (gap = 2.5..7.5 at full alpha) + outer halo (5.5..11.5 at 0.18 alpha).
    let focus_base = 3 * layer_len;
    let mut outer_halo = vec![0u8; layer_len];
    let mut inner_ring = vec![0u8; layer_len];
    raster_mask(&shape, side, 11.5, |index, coverage| {
        outer_halo[index] = (coverage * 255.0).round() as u8;
    });
    raster_mask(&shape, side, 5.5, |index, coverage| {
        outer_halo[index] = outer_halo[index].saturating_sub((coverage * 255.0).round() as u8);
    });
    raster_mask(&shape, side, 7.5, |index, coverage| {
        inner_ring[index] = (coverage * 255.0).round() as u8;
    });
    raster_mask(&shape, side, 2.5, |index, coverage| {
        inner_ring[index] = inner_ring[index].saturating_sub((coverage * 255.0).round() as u8);
    });
    for i in 0..layer_len {
        let halo = f32::from(outer_halo[i]) * 0.18;
        let ring = f32::from(inner_ring[i]);
        // Porter-Duff over: crisp ring over soft halo.
        let combined = ring + halo * (1.0 - ring / 255.0);
        pixels[focus_base + i] = combined.round().clamp(0.0, 255.0) as u8;
    }
    pixels
}

fn raster_mask(shape: &Tile, side: usize, offset: f32, mut put: impl FnMut(usize, f32)) {
    let points = contour().map(|vertex| shape.point(vertex, offset, MASK_SCALE as f32));
    for row in 0..side {
        let height = row as f32 + 0.5;
        let (mut left, mut right) = (f32::INFINITY, f32::NEG_INFINITY);
        for edge in points.windows(2) {
            let (start, end) = (edge[0], edge[1]);
            if (start.y <= height && height < end.y) || (end.y <= height && height < start.y) {
                let x = start.x + (height - start.y) * (end.x - start.x) / (end.y - start.y);
                left = left.min(x);
                right = right.max(x);
            }
        }
        for column in left.floor().max(0.0) as usize..(right.ceil().max(0.0) as usize).min(side) {
            let start = column as f32;
            put(row * side + column, (right.min(start + 1.0) - left.max(start)).clamp(0.0, 1.0));
        }
    }
}

impl TileMask {
    fn draw(self, p: &Painter, shape: &Tile, layer: usize, expand: f32, tint: Color) {
        let width = self.0.width as f32;
        let source = Rectangle { x: 0.0, y: width * layer as f32, width, height: width };
        let padding = MASK_PAD as f32 + expand;
        let side = (shape.size + 2.0 * padding) * p.scale;
        let dest = Rectangle {
            x: (shape.x - padding + p.origin.0) * p.scale,
            y: (shape.y - padding + p.origin.1) * p.scale,
            width: side,
            height: side,
        };
        let tint = if p.opacity >= 1.0 { tint } else { alpha(tint, p.opacity) };
        unsafe { ffi::DrawTexturePro(self.0, source, dest, Vector2 { x: 0.0, y: 0.0 }, 0.0, tint) };
    }

    pub fn background(self, p: &Painter, shape: &Tile, color: Color) {
        self.draw(p, shape, 0, 0.0, p.theme.colors.shadow);
        self.draw(p, shape, 1, 0.0, color);
    }

    pub fn border(self, p: &Painter, shape: &Tile) {
        self.draw(p, shape, 2, 0.0, alpha(p.theme.colors.outline, 0.5));
    }

    pub fn shade(self, p: &Painter, shape: &Tile, color: Color) {
        self.draw(p, shape, 1, 0.0, color);
    }

    /// Draws the focus ring + outer halo in a single 4-vertex quad with a crisp
    /// one-shot arrival sheen brightening the ring during `pop`.
    pub fn focus(self, p: &Painter, shape: &Tile, pop: f32) {
        let sheen = (pop * (1.0 - pop) * 4.0).clamp(0.0, 1.0);
        let color = mix(p.focus_color(), rgb(0xffffff), sheen * 0.42);
        self.draw(p, shape, 3, pop.max(0.0) * 2.0, color);
    }
}

impl Tile {
    fn point(&self, vertex: Vertex, offset: f32, scale: f32) -> Vector2 {
        Vector2 {
            x: (self.x + self.size * vertex.position.x + offset * vertex.normal.x) * scale,
            y: (self.y + self.size * vertex.position.y + offset * vertex.normal.y) * scale,
        }
    }

    /// Places a circular badge inside the top-right curve, with room for the border.
    pub fn badge_center(&self, outer_radius: f32) -> (f32, f32) {
        let top_right = contour()[3 * (CORNER_STEPS + 1) + CORNER_STEPS / 2];
        let center = self.point(top_right, -(outer_radius + 4.0), 1.0);
        (center.x, center.y)
    }

    /// A label badge inside the top-left curve, opposite the star: "DEV" on a gizlet the Store
    /// updates from development releases, or "Dev" on a Store card that has only those.
    pub fn label_badge(&self, p: &mut Painter, text: &str) {
        let size = (self.size * 0.15).clamp(14.0, 19.0);
        let height = size + 9.0;
        let width = (p.measure(text, size, Weight::Bold) + 14.0).max(height);
        // The top-left curve's middle, as the star's top-right one, then the pill grows rightwards.
        let (right_x, y) = self.badge_center(height / 2.0);
        let x = 2.0 * self.x + self.size - right_x - height / 2.0;
        let top = y - height / 2.0;
        let black = Color { r: 0, g: 0, b: 0, a: 255 };
        p.rect(x - 1.0, top - 1.0 + height * 0.1, width + 2.0, height + 2.0, height / 2.0 + 1.0, alpha(black, 0.25));
        p.rect(x - 1.0, top - 1.0, width + 2.0, height + 2.0, height / 2.0 + 1.0, alpha(black, 0.35));
        p.rect(x, top, width, height, height / 2.0, rgb(0xff7a1a));
        p.text_center(text, x + width / 2.0, y, size, Weight::Bold, rgb(0xffffff));
    }

    fn fill(&self, p: &Painter, offset: f32, color: Color) {
        let shifted = Tile { x: self.x + p.origin.0, y: self.y + p.origin.1, size: self.size };
        let color = if p.opacity >= 1.0 { color } else { alpha(color, p.opacity) };
        let mut fan = [Vector2 { x: 0.0, y: 0.0 }; PERIMETER_POINTS + 1];
        fan[0] = Vector2 { x: (shifted.x + shifted.size / 2.0) * p.scale, y: (shifted.y + shifted.size / 2.0) * p.scale };
        for (point, vertex) in fan[1..].iter_mut().zip(contour()) {
            *point = shifted.point(*vertex, offset, p.scale);
        }
        unsafe { ffi::DrawTriangleFan(fan.as_ptr(), fan.len() as i32, color) };
    }

    fn stroke(&self, p: &Painter, inner: f32, outer: f32, color: Color) {
        let shifted = Tile { x: self.x + p.origin.0, y: self.y + p.origin.1, size: self.size };
        let color = if p.opacity >= 1.0 { color } else { alpha(color, p.opacity) };
        let mut strip = [Vector2 { x: 0.0, y: 0.0 }; 2 * PERIMETER_POINTS];
        for (pair, vertex) in strip.chunks_exact_mut(2).zip(contour()) {
            pair[0] = shifted.point(*vertex, inner, p.scale);
            pair[1] = shifted.point(*vertex, outer, p.scale);
        }
        unsafe { ffi::DrawTriangleStrip(strip.as_ptr(), strip.len() as i32, color) };
    }

    pub fn background(&self, p: &Painter, color: Color) {
        let shadow = Tile { y: self.y + 3.5, ..*self };
        for step in 1..=4 {
            let offset = step as f32 * 2.0;
            shadow.fill(p, offset, alpha(p.theme.colors.shadow, 0.2 * (1.0 - offset / 10.0)));
        }
        self.fill(p, 0.0, color);
    }

    pub fn border(&self, p: &Painter) {
        self.stroke(p, -2.0, 0.0, alpha(p.theme.colors.outline, 0.5));
    }

    /// Covers the tile, within its contour, with `color`.
    pub fn shade(&self, p: &Painter, color: Color) {
        self.fill(p, 0.0, color);
    }

    pub fn focus(&self, p: &Painter, pop: f32) {
        self.focus_with(p, pop, p.focus_color());
    }

    pub fn focus_with(&self, p: &Painter, pop: f32, color: Color) {
        let gap = 2.5 + pop * 2.0;
        let sheen = (pop * (1.0 - pop) * 4.0).clamp(0.0, 1.0);
        let color = mix(color, rgb(0xffffff), sheen * 0.42);
        self.stroke(p, gap + 3.0, gap + 9.0, alpha(color, 0.18));
        self.stroke(p, gap, gap + 5.0, color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reusable_mask_has_transparent_padding_border_and_focus_ring() {
        let size = 124;
        let side = mask_side(size);
        let layer_len = side * side;
        let pixels = mask_alpha_layers(size);
        let center = side / 2 * side + side / 2;
        let inside_top = MASK_PAD * MASK_SCALE * side + side / 2;
        let ring_top = (MASK_PAD - 5) * MASK_SCALE * side + side / 2;
        assert_eq!(pixels[0], 0);
        assert!(pixels[center] > 0);
        assert_eq!(pixels[layer_len + center], 255);
        assert_eq!(pixels[2 * layer_len + center], 0);
        assert_eq!(pixels[2 * layer_len + inside_top], 255);
        assert_eq!(pixels[3 * layer_len + center], 0);
        assert_eq!(pixels[3 * layer_len + ring_top], 255);
    }

    #[test]
    fn disk_cache_roundtrip_restores_exact_mask() {
        let dir = std::env::temp_dir().join(format!("gizlet-tile-mask-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let first = load_or_bake_mask(Some(&dir), 60);
        let second = load_or_bake_mask(Some(&dir), 60);
        assert_eq!(first.side, second.side);
        assert_eq!(first.alpha, second.alpha);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn store_badge_leaves_room_for_the_tile_border() {
        let outer_radius = 15.0;
        for size in [96.0, 108.0, 124.0] {
            let tile = Tile { x: 20.0, y: 30.0, size };
            let (center_x, center_y) = tile.badge_center(outer_radius);
            assert!(center_x > tile.x + size / 2.0);
            assert!(center_y < tile.y + size / 2.0);
            for edge in contour().windows(2) {
                let start = tile.point(edge[0], 0.0, 1.0);
                let end = tile.point(edge[1], 0.0, 1.0);
                let dx = end.x - start.x;
                let dy = end.y - start.y;
                let clearance = (dy * (center_x - start.x) - dx * (center_y - start.y)) / dx.hypot(dy);
                assert!(clearance >= outer_radius + 3.0, "tile {size}: clearance {clearance}");
            }
        }
    }
}
