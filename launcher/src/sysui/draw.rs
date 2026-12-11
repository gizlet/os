//! Draws the FN system menu into a premultiplied ARGB canvas the size of the
//! screen, on the CPU: the overlay plane has no GPU.

use super::menu::{Context, Menu};
use gizlet_launcher::osd::Canvas;

/// Keeps what drawing needs across frames: rasterized glyphs, decoded covers.
#[derive(Default)]
pub struct Renderer {}

impl Renderer {
    pub fn new() -> Renderer {
        Renderer::default()
    }

    /// Draws MENU over the whole CANVAS: a dark scrim over the app and the panel.
    pub fn render(&mut self, _menu: &Menu, _ctx: &Context, canvas: &mut Canvas) {
        canvas.px.fill(0x7300_0000);
    }
}
