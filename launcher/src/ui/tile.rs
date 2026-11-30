//! One icon contour for artwork, placeholders, shadows, and focus rings.

use super::home::focus_color;
use crate::painter::Painter;
use crate::theme::alpha;
use raylib_sys::{self as ffi, Color, Vector2};
use std::sync::OnceLock;

const CORNER_SPAN: f32 = 0.381_966;
const CORNER_STEPS: usize = 24;
const PERIMETER_POINTS: usize = 4 * (CORNER_STEPS + 1) + 1;

#[derive(Clone, Copy)]
struct Vertex {
    position: Vector2,
    normal: Vector2,
}

/// A quartic Bézier starting at the golden-section split, with curvature
/// falling to zero where it joins each straight edge.
fn contour() -> &'static [Vertex; PERIMETER_POINTS] {
    static CONTOUR: OnceLock<[Vertex; PERIMETER_POINTS]> = OnceLock::new();
    CONTOUR.get_or_init(|| {
        let corner: [Vertex; CORNER_STEPS + 1] = std::array::from_fn(|index| {
            let progress = index as f32 / CORNER_STEPS as f32;
            let remaining = 1.0 - progress;
            let dx = -remaining.powi(2) * (1.0 + 2.0 * progress);
            let dy = progress.powi(2) * (1.0 + 2.0 * remaining);
            let length = dx.hypot(dy);
            Vertex {
                position: Vector2 {
                    x: CORNER_SPAN * remaining.powi(3) * (1.0 + progress),
                    y: CORNER_SPAN * progress.powi(3) * (1.0 + remaining),
                },
                normal: Vector2 { x: -dy / length, y: dx / length },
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
            shadow.fill(p, offset, alpha(p.pal.shadow, 0.2 * (1.0 - offset / 10.0)));
        }
        self.fill(p, 0.0, color);
    }

    pub fn border(&self, p: &Painter) {
        self.stroke(p, -2.0, 0.0, alpha(p.pal.line, 0.5));
    }

    /// Covers the tile, within its contour, with `color`.
    pub fn shade(&self, p: &Painter, color: Color) {
        self.fill(p, 0.0, color);
    }

    pub fn focus(&self, p: &Painter, pop: f32) {
        let gap = 2.5 + pop * 2.0;
        let color = focus_color(p);
        self.stroke(p, gap + 3.0, gap + 9.0, alpha(color, 0.18));
        self.stroke(p, gap, gap + 5.0, color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
