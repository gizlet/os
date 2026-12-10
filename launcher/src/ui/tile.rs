//! One icon contour for artwork, placeholders, shadows, and focus rings.

use rayui::ffi::{self, Color, Rectangle, Vector2};
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::{alpha, rgb};
use std::collections::{HashMap, HashSet, VecDeque};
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
const MASK_PAD: usize = 12;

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

const PREBAKE_SIZES: [usize; 4] = [60, 120, 124, 162];
const MAX_MASK_UPLOADS_PER_FRAME: usize = 2;
const MAX_MASK_UPLOAD_BUDGET: Duration = Duration::from_millis(2);

struct BakedMask {
    size: usize,
    side: i32,
    pixels: Vec<Color>,
}

struct MaskWorker {
    send: Sender<usize>,
    ready: Receiver<BakedMask>,
}

impl MaskWorker {
    fn start() -> Option<Self> {
        let (send, requests) = mpsc::channel::<usize>();
        let (done, ready) = mpsc::channel::<BakedMask>();
        std::thread::Builder::new()
            .name("tile-masks".into())
            .spawn(move || {
                while let Ok(size) = requests.recv() {
                    let side = mask_side(size) as i32;
                    let pixels = mask_pixels(size);
                    if done.send(BakedMask { size, side, pixels }).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self { send, ready })
    }
}

pub(super) struct TileMasks {
    loaded: HashMap<usize, ffi::Texture2D>,
    requested: HashSet<usize>,
    ready_queue: VecDeque<BakedMask>,
    worker: Option<MaskWorker>,
}

impl Default for TileMasks {
    fn default() -> Self {
        let mut masks = Self {
            loaded: HashMap::new(),
            requested: HashSet::new(),
            ready_queue: VecDeque::new(),
            worker: MaskWorker::start(),
        };
        for size in PREBAKE_SIZES {
            masks.enqueue(size);
        }
        masks
    }
}

#[derive(Clone, Copy)]
pub(super) struct TileMask(ffi::Texture2D);

fn mask_side(size: usize) -> usize {
    (size + MASK_PAD * 2) * MASK_SCALE
}

impl TileMasks {
    fn enqueue(&mut self, size: usize) {
        if self.loaded.contains_key(&size) || !self.requested.insert(size) {
            return;
        }
        if self.worker.is_none() {
            self.worker = MaskWorker::start();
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
        while uploaded < MAX_MASK_UPLOADS_PER_FRAME {
            if uploaded > 0 && start.elapsed() >= MAX_MASK_UPLOAD_BUDGET {
                break;
            }
            let Some(mut baked) = self.ready_queue.pop_front() else { break };
            let image = ffi::Image {
                data: baked.pixels.as_mut_ptr().cast(),
                width: baked.side,
                height: baked.side * 3,
                mipmaps: 1,
                format: ffi::PixelFormat::PIXELFORMAT_UNCOMPRESSED_R8G8B8A8 as i32,
            };
            let texture = unsafe {
                let texture = ffi::LoadTextureFromImage(image);
                if texture.id != 0 {
                    ffi::SetTextureFilter(texture, ffi::TextureFilter::TEXTURE_FILTER_BILINEAR as i32);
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
        for texture in self.loaded.values().filter(|texture| texture.id != 0) {
            unsafe { ffi::UnloadTexture(*texture) };
        }
    }
}

/// Bakes a 3-layer RGBA8 mask with unit shadow opacity (`shadow_alpha = 255`) so
/// dark and light themes share the same texture and tint by `pal.shadow` at draw time.
fn mask_pixels(size: usize) -> Vec<Color> {
    let side = mask_side(size);
    let layer_len = side * side;
    let mut pixels = vec![alpha(rgb(0xffffff), 0.0); layer_len * 3];
    let shape = Tile { x: MASK_PAD as f32, y: MASK_PAD as f32, size: size as f32 };
    let shadow = Tile { y: shape.y + 3.5, ..shape };
    for step in 1..=4 {
        let offset = step as f32 * 2.0;
        let opacity = alpha(Color { a: 255, ..rgb(0xffffff) }, 0.2 * (1.0 - offset / 10.0)).a;
        raster_mask(&shadow, side, offset, |index, coverage| {
            let pixel = &mut pixels[index];
            let over = coverage * f32::from(opacity);
            pixel.a = (over + f32::from(pixel.a) * (1.0 - over / 255.0)).round() as u8;
        });
    }
    raster_mask(&shape, side, 0.0, |index, coverage| {
        let opacity = (coverage * 255.0).round() as u8;
        pixels[layer_len + index].a = opacity;
        pixels[2 * layer_len + index].a = opacity;
    });
    raster_mask(&shape, side, -2.0, |index, coverage| {
        let pixel = &mut pixels[2 * layer_len + index];
        pixel.a = pixel.a.saturating_sub((coverage * 255.0).round() as u8);
    });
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
        for column in left.floor() as usize..(right.ceil() as usize).min(side) {
            let start = column as f32;
            put(row * side + column, (right.min(start + 1.0) - left.max(start)).clamp(0.0, 1.0));
        }
    }
}

impl TileMask {
    fn draw(self, p: &Painter, shape: &Tile, layer: usize, tint: Color) {
        let width = self.0.width as f32;
        let source = Rectangle { x: 0.0, y: width * layer as f32, width, height: width };
        let padding = MASK_PAD as f32;
        let side = (shape.size + 2.0 * padding) * p.scale;
        let dest = Rectangle { x: (shape.x - padding) * p.scale, y: (shape.y - padding) * p.scale, width: side, height: side };
        unsafe { ffi::DrawTexturePro(self.0, source, dest, Vector2 { x: 0.0, y: 0.0 }, 0.0, tint) };
    }

    pub fn background(self, p: &Painter, shape: &Tile, color: Color) {
        self.draw(p, shape, 0, p.theme.colors.shadow);
        self.draw(p, shape, 1, color);
    }

    pub fn border(self, p: &Painter, shape: &Tile) {
        self.draw(p, shape, 2, alpha(p.theme.colors.outline, 0.5));
    }

    pub fn shade(self, p: &Painter, shape: &Tile, color: Color) {
        self.draw(p, shape, 1, color);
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
        let mut fan = [Vector2 { x: 0.0, y: 0.0 }; PERIMETER_POINTS + 1];
        fan[0] = Vector2 { x: (self.x + self.size / 2.0) * p.scale, y: (self.y + self.size / 2.0) * p.scale };
        for (point, vertex) in fan[1..].iter_mut().zip(contour()) {
            *point = self.point(*vertex, offset, p.scale);
        }
        unsafe { ffi::DrawTriangleFan(fan.as_ptr(), fan.len() as i32, color) };
    }

    fn stroke(&self, p: &Painter, inner: f32, outer: f32, color: Color) {
        let mut strip = [Vector2 { x: 0.0, y: 0.0 }; 2 * PERIMETER_POINTS];
        for (pair, vertex) in strip.chunks_exact_mut(2).zip(contour()) {
            pair[0] = self.point(*vertex, inner, p.scale);
            pair[1] = self.point(*vertex, outer, p.scale);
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
        let gap = 2.5 + pop * 2.0;
        let color = p.focus_color();
        self.stroke(p, gap + 3.0, gap + 9.0, alpha(color, 0.18));
        self.stroke(p, gap, gap + 5.0, color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reusable_mask_has_transparent_padding_and_an_inside_border() {
        let size = 124;
        let side = mask_side(size);
        let pixels = mask_pixels(size);
        let center = side / 2 * side + side / 2;
        let inside_top = MASK_PAD * MASK_SCALE * side + side / 2;
        assert_eq!(pixels[0].a, 0);
        assert!(pixels[center].a > 0);
        assert_eq!(pixels[side * side + center].a, 255);
        assert_eq!(pixels[2 * side * side + center].a, 0);
        assert_eq!(pixels[2 * side * side + inside_top].a, 255);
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
