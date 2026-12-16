//! The background, dual-tone ambient aura, status bar, page titles and button hints shared by every page.

use crate::app::{App, Page};
use crate::clock;
use crate::settings::Language;
use crate::system::{LinkKind, Snapshot, UsbDeviceMode};
use rayui::ffi::{self, Color, Texture2D};
use rayui::icons;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::{alpha, mix, ColorScheme};

pub const TOP_H: f32 = 92.0;
pub const BOTTOM_H: f32 = 72.0;
pub const MARGIN: f32 = 64.0;

const BG_TEX_W: usize = 320;
const BG_TEX_H: usize = 240;

#[derive(Clone, Copy, PartialEq, Eq)]
struct BgKey {
    top: [u8; 4],
    bottom: [u8; 4],
    primary: [u8; 4],
    dark: bool,
}

impl BgKey {
    fn from_pal(pal: &ColorScheme) -> Self {
        Self {
            top: [pal.background_top.r, pal.background_top.g, pal.background_top.b, pal.background_top.a],
            bottom: [pal.background_bottom.r, pal.background_bottom.g, pal.background_bottom.b, pal.background_bottom.a],
            primary: [pal.primary.r, pal.primary.g, pal.primary.b, pal.primary.a],
            dark: pal.dark,
        }
    }
}

/// Pre-baked opaque background texture (`320×240` bilinear RGB8) eliminating
/// 1.5M blended pixels/frame of full-screen gradient + 730 px radial glow overdraw,
/// paired with a smooth 0.35 s Dual-Tone Ambient Aura matching the focused app's
/// `manifest.rgb()` (settles cleanly to 0 FPS idle sleep).
pub(super) struct BackgroundCache {
    key: Option<BgKey>,
    tex: Texture2D,
    aura_primary: [f32; 3],
    aura_secondary: [f32; 3],
    aura_strength: f32,
    aura_init: bool,
}

impl Default for BackgroundCache {
    fn default() -> Self {
        Self {
            key: None,
            tex: Texture2D { id: 0, width: 0, height: 0, mipmaps: 0, format: 0 },
            aura_primary: [0.0; 3],
            aura_secondary: [0.0; 3],
            aura_strength: 0.0,
            aura_init: false,
        }
    }
}

impl Drop for BackgroundCache {
    fn drop(&mut self) {
        if self.tex.id != 0 && unsafe { ffi::IsWindowReady() } {
            unsafe { ffi::UnloadTexture(self.tex) };
        }
    }
}

fn bake_bg_rgb(pal: &ColorScheme) -> Vec<u8> {
    let mut buf = vec![0u8; BG_TEX_W * BG_TEX_H * 3];
    let glow_a = if pal.dark { 0.09f32 } else { 0.10f32 };
    let cx = BG_TEX_W as f32 * 0.5;
    let cy = -(BG_TEX_H as f32) * 0.15;
    let rad = BG_TEX_H as f32 * 0.95;
    for y in 0..BG_TEX_H {
        let vy = (y as f32 + 0.5) / BG_TEX_H as f32;
        let br = pal.background_top.r as f32 + (pal.background_bottom.r as f32 - pal.background_top.r as f32) * vy;
        let bg = pal.background_top.g as f32 + (pal.background_bottom.g as f32 - pal.background_top.g as f32) * vy;
        let bb = pal.background_top.b as f32 + (pal.background_bottom.b as f32 - pal.background_top.b as f32) * vy;
        let dy = y as f32 + 0.5 - cy;
        for x in 0..BG_TEX_W {
            let dx = x as f32 + 0.5 - cx;
            let dist = (dx * dx + dy * dy).sqrt();
            let t = (1.0 - dist / rad).clamp(0.0, 1.0);
            let a = glow_a * t;
            let r = (br * (1.0 - a) + pal.primary.r as f32 * a).round().clamp(0.0, 255.0) as u8;
            let g = (bg * (1.0 - a) + pal.primary.g as f32 * a).round().clamp(0.0, 255.0) as u8;
            let b = (bb * (1.0 - a) + pal.primary.b as f32 * a).round().clamp(0.0, 255.0) as u8;
            let off = (y * BG_TEX_W + x) * 3;
            buf[off] = r;
            buf[off + 1] = g;
            buf[off + 2] = b;
        }
    }
    buf
}

fn derived_aura_pair(accent: [u8; 3], primary: Color) -> ([f32; 3], [f32; 3]) {
    let a = [accent[0] as f32, accent[1] as f32, accent[2] as f32];
    // Secondary complementary glow blends channel-shifted accent with theme primary.
    let b = [
        accent[2] as f32 * 0.45 + primary.r as f32 * 0.55,
        accent[0] as f32 * 0.35 + primary.g as f32 * 0.65,
        accent[1] as f32 * 0.45 + primary.b as f32 * 0.55,
    ];
    (a, b)
}

fn focused_aura_rgb(app: &App) -> Option<[u8; 3]> {
    match app.page() {
        Page::Home => app.home_package_at(app.home_tile).and_then(|pkg| pkg.manifest.rgb()),
        Page::Kids => app.kids_apps().get(app.home_tile).and_then(|pkg| pkg.manifest.rgb()),
        Page::Library | Page::Services => app.grid_package().and_then(|pkg| pkg.manifest.rgb()),
        Page::AppDetails => app.selected_app().and_then(|pkg| pkg.manifest.rgb()),
        Page::ServiceDetails => app.selected_service().and_then(|svc| svc.package.manifest.rgb()),
        #[cfg(unix)]
        Page::NowPlaying => app.now_playing_session().and_then(|s| app.installed_package(&s.id)).and_then(|pkg| pkg.manifest.rgb()),
        _ => None,
    }
}

impl BackgroundCache {
    /// Ensures the static background texture matches `pal` (called BEFORE `BeginDrawing()`).
    pub fn prepare(&mut self, pal: &ColorScheme) {
        let key = BgKey::from_pal(pal);
        if self.key == Some(key) && self.tex.id != 0 {
            return;
        }
        if !unsafe { ffi::IsWindowReady() } {
            return;
        }
        if self.tex.id != 0 {
            unsafe { ffi::UnloadTexture(self.tex) };
            self.tex.id = 0;
        }
        let mut pixels = bake_bg_rgb(pal);
        let image = ffi::Image {
            data: pixels.as_mut_ptr().cast(),
            width: BG_TEX_W as i32,
            height: BG_TEX_H as i32,
            mipmaps: 1,
            format: ffi::PixelFormat::PIXELFORMAT_UNCOMPRESSED_R8G8B8 as i32,
        };
        let tex = unsafe {
            let tex = ffi::LoadTextureFromImage(image);
            if tex.id != 0 {
                ffi::SetTextureFilter(tex, ffi::TextureFilter::TEXTURE_FILTER_BILINEAR as i32);
                ffi::SetTextureWrap(tex, ffi::TextureWrap::TEXTURE_WRAP_CLAMP as i32);
            }
            tex
        };
        self.tex = tex;
        self.key = Some(key);
    }

    /// Draws the pre-baked opaque background and smoothly transitions the dual-tone
    /// ambient aura (`0.35 s`) for carousel/detail pages. Returns true while the
    /// aura is still easing toward its target color (false when settled → 0 FPS).
    pub fn draw(&mut self, p: &mut Painter, app: &App, dt: f32) -> bool {
        let pal = p.colors();
        if self.tex.id != 0 {
            let opaque = p.opacity >= 0.999;
            if opaque {
                unsafe {
                    ffi::rlDrawRenderBatchActive();
                    ffi::rlDisableColorBlend();
                }
            }
            p.texture(self.tex, 0.0, 0.0, p.w, p.h, Color { r: 255, g: 255, b: 255, a: 255 });
            if opaque {
                unsafe {
                    ffi::rlDrawRenderBatchActive();
                    ffi::rlEnableColorBlend();
                }
            }
        } else {
            p.gradient_v(0.0, 0.0, p.w, p.h, pal.background_top, pal.background_bottom);
            let glow = alpha(pal.primary, if pal.dark { 0.09 } else { 0.1 });
            p.circle_gradient(p.w * 0.5, -p.h * 0.15, p.h * 0.95, glow, alpha(pal.primary, 0.0));
        }

        let target_rgb = focused_aura_rgb(app);
        let target_strength = if target_rgb.is_some() { 1.0f32 } else { 0.0f32 };
        let (target_a, target_b) = match target_rgb {
            Some(rgb) => derived_aura_pair(rgb, pal.primary),
            None => (
                [pal.primary.r as f32, pal.primary.g as f32, pal.primary.b as f32],
                [pal.primary.r as f32, pal.primary.g as f32, pal.primary.b as f32],
            ),
        };

        let mut moving = false;
        if !self.aura_init {
            self.aura_primary = target_a;
            self.aura_secondary = target_b;
            self.aura_strength = target_strength;
            self.aura_init = true;
        } else {
            // Rate ~10.0 converges >97% in 0.35 s, then snaps to exact target for 0 FPS sleep.
            let step = 1.0 - (-10.0 * dt).exp();
            for i in 0..3 {
                let da = target_a[i] - self.aura_primary[i];
                if da.abs() < 0.8 {
                    self.aura_primary[i] = target_a[i];
                } else {
                    self.aura_primary[i] += da * step;
                    moving = true;
                }
                let db = target_b[i] - self.aura_secondary[i];
                if db.abs() < 0.8 {
                    self.aura_secondary[i] = target_b[i];
                } else {
                    self.aura_secondary[i] += db * step;
                    moving = true;
                }
            }
            let ds = target_strength - self.aura_strength;
            if ds.abs() < 0.008 {
                self.aura_strength = target_strength;
            } else {
                self.aura_strength += ds * step;
                moving = true;
            }
        }

        if self.aura_strength > 0.005 {
            let ca = Color {
                r: self.aura_primary[0].round().clamp(0.0, 255.0) as u8,
                g: self.aura_primary[1].round().clamp(0.0, 255.0) as u8,
                b: self.aura_primary[2].round().clamp(0.0, 255.0) as u8,
                a: 255,
            };
            let cb = Color {
                r: self.aura_secondary[0].round().clamp(0.0, 255.0) as u8,
                g: self.aura_secondary[1].round().clamp(0.0, 255.0) as u8,
                b: self.aura_secondary[2].round().clamp(0.0, 255.0) as u8,
                a: 255,
            };
            // Keep alpha subtle so dark/light text contrast stays crisp (dark 14%/10%, light 9%/6%).
            let (a1, a2) = if pal.dark { (0.14, 0.10) } else { (0.09, 0.06) };
            let r1 = (p.h * 0.42).min(240.0 / p.scale.max(0.25));
            let r2 = (p.h * 0.36).min(220.0 / p.scale.max(0.25));
            p.circle_gradient(p.w * 0.36, p.h * 0.36, r1, alpha(ca, a1 * self.aura_strength), alpha(ca, 0.0));
            p.circle_gradient(p.w * 0.66, p.h * 0.44, r2, alpha(cb, a2 * self.aura_strength), alpha(cb, 0.0));
        }

        moving
    }
}

/// The controller button for a hint. Hints name the confirm button "A" and
/// the back button "B"; when the resolved gamepad mapping swaps A and B they
/// are the other physical buttons.
pub fn glyph<'a>(app: &App, g: &'a str) -> &'a str {
    match (app.swap_ab_hints, g) {
        (true, "A") => "B",
        (true, "B") => "A",
        _ => g,
    }
}

/// Only the battery at the top right, as on the Now Playing page, whose
/// sources take the room. Returns the left edge used.
pub fn battery(p: &mut Painter, app: &App) -> f32 {
    let pal = p.colors();
    let cy = TOP_H / 2.0;
    let mut x = p.w - MARGIN;
    if let Some(Ok(b)) = app.snapshot.as_ref().map(|s| &s.battery) {
        let h = 18.0;
        x -= h * 2.0 + 6.0;
        let fill = if b.charging() {
            pal.success
        } else if b.percent <= 15 {
            pal.error
        } else {
            pal.on_surface
        };
        icons::battery(p, x, cy, h, b.percent, b.charging(), pal.on_surface, fill);
        if app.settings.battery_percent {
            let label = format!("{}%", b.percent);
            x -= p.measure(&label, 24.0, Weight::Regular) + 10.0;
            p.text_mid(&label, x, cy, 24.0, Weight::Regular, pal.on_surface);
        }
        x -= 26.0;
    }
    x
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UsbStatusIcon {
    /// USB Computer Mode is providing internet access (desktop relay or routable DHCP).
    Internet,
    /// Connected to a computer over USB, direct link only (no internet sharing).
    Connected,
    /// USB Computer Mode is on and waiting for a computer cable.
    Waiting,
    /// Turning off USB Computer Mode; waiting for the cable to be unplugged safely.
    AwaitingUnplug,
}

/// Top-bar USB Computer Mode indicator state, if active.
pub(crate) fn usb_status_icon(snap: &Snapshot) -> Option<UsbStatusIcon> {
    let Ok(u) = &snap.usb_device else {
        return None;
    };
    match u.mode {
        UsbDeviceMode::Host => None,
        UsbDeviceMode::AwaitingUnplug => Some(UsbStatusIcon::AwaitingUnplug),
        UsbDeviceMode::Device => {
            if snap.usb_internet() {
                Some(UsbStatusIcon::Internet)
            } else if u.relay_host.is_some() || u.cable_connected {
                Some(UsbStatusIcon::Connected)
            } else {
                Some(UsbStatusIcon::Waiting)
            }
        }
    }
}

/// Whether a non-gadget wired Ethernet or cellular/tethering link is active.
pub(crate) fn has_wired_network(snap: &Snapshot) -> bool {
    let gadget = snap
        .usb_device
        .as_ref()
        .ok()
        .filter(|u| u.on())
        .map(|u| u.iface.as_deref().unwrap_or("usb0"));
    snap.network.iter().any(|link| {
        Some(link.name.as_str()) != gadget
            && matches!(link.kind, LinkKind::Ethernet | LinkKind::Cellular)
    })
}

/// The clock, network (Wi-Fi, USB, wired), Bluetooth, Cast, Remote Access, SSH and battery at the top right. Returns the left edge used.
pub fn status(p: &mut Painter, app: &App) -> f32 {
    let pal = p.colors();
    let cy = TOP_H / 2.0;
    let mut x = battery(p, app);
    let snap = app.snapshot.as_ref();

    if let Some(Ok(w)) = snap.map(|s| &s.wifi) {
        if w.on && w.adapter {
            let bars = match (w.link.ssid.is_some(), w.link.signal) {
                (false, _) => 0,
                (true, Some(s)) => 1 + (s / 30).min(3),
                (true, None) => 4,
            };
            x -= 28.0;
            icons::wifi(p, x + 14.0, cy, 28.0, bars, pal.on_surface, alpha(pal.on_surface, 0.25));
            x -= 22.0;
        }
    }

    if let Some(state) = snap.and_then(usb_status_icon) {
        x -= 26.0;
        let color = match state {
            UsbStatusIcon::Internet => pal.success,
            UsbStatusIcon::Connected => pal.on_surface,
            UsbStatusIcon::Waiting => alpha(pal.on_surface, 0.30),
            UsbStatusIcon::AwaitingUnplug => pal.warning,
        };
        usb(p, x + 13.0, cy, 26.0, color);
        x -= 20.0;
    }

    if snap.is_some_and(has_wired_network) {
        x -= 26.0;
        wired_network(p, x + 13.0, cy, 26.0, pal.on_surface);
        x -= 20.0;
    }

    if let Some(Ok(bt)) = snap.map(|s| &s.bluetooth) {
        if bt.summary_name().is_some() {
            x -= 26.0;
            let color = if bt.audio_speaker().is_some() { pal.primary } else { pal.on_surface };
            bluetooth(p, x + 13.0, cy, 26.0, color);
            x -= 20.0;
        }
    }

    // Active AirPlay screen mirroring indicator.
    if app.cast.is_casting() {
        x -= 28.0;
        let color = if app.cast.status.phase == gizlet_launcher::cast::CastPhase::Reconnecting {
            pal.warning
        } else {
            pal.primary
        };
        cast_glyph(p, x + 14.0, cy, 26.0, color, mix(pal.background_top, pal.background_bottom, 0.3));
        x -= 22.0;
    }

    // Wi-Fi Access: computers (and browsers, once allowed) of the handheld's account can use it while this shows.
    if app.remote.running() {
        x -= 28.0;
        globe(p, x + 14.0, cy, 26.0, pal.primary);
        x -= 22.0;
    }

    if let Some(Ok(s)) = snap.map(|s| &s.ssh) {
        if s.running {
            x -= 28.0;
            icons::terminal(p, x + 14.0, cy, 28.0, pal.success, mix(pal.background_top, pal.background_bottom, 0.3));
            x -= 22.0;
        }
    }

    let time = clock::now().time(app.settings.clock_24h);
    x -= p.measure(&time, 28.0, Weight::Display);
    p.text_mid(&time, x, cy, 28.0, Weight::Display, pal.on_surface);
    x
}

/// Gizlet's mark and today's date at the top left.
pub fn brand(p: &mut Painter, app: &App) {
    let pal = p.colors();
    let cy = TOP_H / 2.0;
    icons::logo(p, MARGIN + 20.0, cy, 40.0, pal.primary, pal.on_primary);
    let x = MARGIN + 54.0;
    p.text_mid("Gizlet", x, cy - 11.0, 25.0, Weight::Display, pal.on_surface);
    let date = clock::now().date(app.lang() == Language::ZhCn);
    p.text_mid(&date, x, cy + 14.0, 20.0, Weight::Regular, pal.on_surface_variant);
}

/// A page title at the top left.
pub fn page_title(p: &mut Painter, title: &str) {
    let pal = p.colors();
    p.text_mid(title, MARGIN, TOP_H / 2.0 + 2.0, 34.0, Weight::Display, pal.on_surface);
}

pub fn divider(p: &mut Painter, y: f32) {
    let pal = p.colors();
    p.rect(MARGIN * 0.5, y, p.w - MARGIN, 1.5, 0.0, mix(pal.outline, pal.background_bottom, 0.2));
}

/// Button hints along the bottom right, listed left to right, and the controllers on the left.
pub fn hints(p: &mut Painter, app: &App, items: &[(&str, &str)]) {
    let pal = p.colors();
    let top = p.h - BOTTOM_H;
    divider(p, top);
    let cy = top + BOTTOM_H / 2.0;
    let hole = mix(pal.background_bottom, pal.background_top, 0.5);

    let r = 14.0;
    let glyph_w = |p: &mut Painter, g: &str| {
        if g.chars().count() == 1 && g.chars().all(|c| c.is_ascii_alphabetic()) {
            r * 2.0
        } else {
            icons::pill_width(p, g, r * 2.0)
        }
    };
    let width = |p: &mut Painter, size: f32, gap: f32| -> f32 {
        items.iter().map(|(g, label)| p.measure(label, size, Weight::Regular) + 8.0 + glyph_w(p, glyph(app, g)) + gap).sum::<f32>() - gap
    };
    let controllers = if app.gamepads.is_empty() { String::new() } else { format!("× {}", app.gamepads.len()) };
    let controllers_end = MARGIN + 44.0 + p.measure(&controllers, 21.0, Weight::Regular) + 24.0;
    // Hints close up, then shrink, to keep clear of the controllers at the
    // left; past that the controllers make way.
    let room = p.w - MARGIN - controllers_end;
    let (mut size, mut gap) = (24.0, 30.0);
    while width(p, size, gap) > room && (gap > 16.0 || size > 19.0) {
        if gap > 16.0 {
            gap -= 2.0;
        } else {
            size -= 1.0;
        }
    }
    if width(p, size, gap) <= room {
        icons::gamepad(p, MARGIN + 18.0, cy, 34.0, pal.on_surface_variant, hole);
        if !controllers.is_empty() {
            p.text_mid(&controllers, MARGIN + 44.0, cy, 21.0, Weight::Regular, pal.on_surface_variant);
        }
    }

    let mut x = p.w - MARGIN;
    for (g, label) in items.iter().rev() {
        let g = glyph(app, g);
        x -= p.measure(label, size, Weight::Regular);
        p.text_mid(label, x, cy, size, Weight::Regular, pal.on_surface);
        x -= 8.0;
        let gw = glyph_w(p, g);
        if g.chars().count() == 1 && g.chars().all(|c| c.is_ascii_alphabetic()) {
            icons::button_glyph(p, g, x - r, cy, r, pal.on_surface, hole);
        } else {
            icons::pill_glyph(p, g, x - gw / 2.0, cy, r * 2.0, pal.on_surface, hole);
        }
        x -= gw + gap;
    }
}

/// A globe: Phosphor's, else rayui's.
fn globe(p: &mut Painter, cx: f32, cy: f32, s: f32, c: rayui::ffi::Color) {
    if p.fonts.has_phosphor() {
        p.phosphor('\u{e288}', cx, cy, s, Weight::Bold, c);
    } else {
        icons::globe(p, cx, cy, s, c);
    }
}

/// Bluetooth mark: Phosphor's, else our vector rune.
fn bluetooth(p: &mut Painter, cx: f32, cy: f32, s: f32, c: rayui::ffi::Color) {
    if p.fonts.has_phosphor() {
        p.phosphor('\u{e0da}', cx, cy, s, Weight::Bold, c);
    } else {
        super::settings::bluetooth_glyph(p, cx, cy, s, c);
    }
}

/// USB trident: Phosphor's, else our vector mark.
fn usb(p: &mut Painter, cx: f32, cy: f32, s: f32, c: rayui::ffi::Color) {
    if p.fonts.has_phosphor() {
        p.phosphor('\u{e956}', cx, cy, s, Weight::Bold, c);
    } else {
        super::settings::usb_glyph(p, cx, cy, s, c);
    }
}

/// Wired network mark: Phosphor's, else rayui's.
fn wired_network(p: &mut Painter, cx: f32, cy: f32, s: f32, c: rayui::ffi::Color) {
    if p.fonts.has_phosphor() {
        p.phosphor('\u{edde}', cx, cy, s, Weight::Bold, c);
    } else {
        icons::network(p, cx, cy, s, c);
    }
}

/// Crisp vector screen-cast icon (TV frame + broadcast corner waves).
pub(super) fn cast_glyph(p: &Painter, cx: f32, cy: f32, s: f32, c: rayui::ffi::Color, bg: rayui::ffi::Color) {
    let w = s * 0.96;
    let h = s * 0.72;
    let x = cx - w / 2.0;
    let y = cy - h / 2.0;
    let t = (s * 0.09).max(2.0);
    // Outer monitor frame
    p.rect(x, y, w, h, s * 0.14, c);
    p.rect(x + t, y + t, w - t * 2.0, h - t * 2.0, s * 0.08, bg);
    // Cut bottom-left corner for broadcast waves
    let cut_w = w * 0.56;
    let cut_h = h * 0.62;
    p.rect(x - 0.5, y + h - cut_h + 0.5, cut_w, cut_h, 0.0, bg);
    // Broadcast dot + two diagonal wave bars radiating from bottom-left
    let ox = x + t * 0.55;
    let oy = y + h - t * 0.55;
    p.circle(ox, oy, (s * 0.09).max(1.8), c);
    let r1 = s * 0.25;
    p.line(ox, oy - r1, ox + r1 * 0.72, oy - r1 * 0.72, t * 0.9, c);
    p.line(ox + r1 * 0.72, oy - r1 * 0.72, ox + r1, oy, t * 0.9, c);
    let r2 = s * 0.43;
    p.line(ox, oy - r2, ox + r2 * 0.72, oy - r2 * 0.72, t * 0.9, c);
    p.line(ox + r2 * 0.72, oy - r2 * 0.72, ox + r2, oy, t * 0.9, c);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::{Link, UsbDeviceState};

    fn base_snap() -> Snapshot {
        let mut s = crate::system::probe(std::env::temp_dir());
        s.network.clear();
        s.usb_device = Ok(UsbDeviceState::default());
        s
    }

    fn link(name: &str, kind: LinkKind, addr: &str) -> Link {
        Link { name: name.into(), kind, addresses: vec![addr.parse().unwrap()], connection: 1 }
    }

    #[test]
    fn usb_status_icon_tracks_device_and_internet_sharing_states() {
        let mut snap = base_snap();
        assert_eq!(usb_status_icon(&snap), None);
        assert!(!has_wired_network(&snap));

        // Device mode turned on, waiting for cable.
        snap.usb_device = Ok(UsbDeviceState { mode: UsbDeviceMode::Device, ..Default::default() });
        assert_eq!(usb_status_icon(&snap), Some(UsbStatusIcon::Waiting));

        // Cable attached / direct link only (link-local address, sharing off).
        snap.usb_device = Ok(UsbDeviceState {
            mode: UsbDeviceMode::Device,
            iface: Some("usb0".into()),
            cable_connected: true,
            ipv4: Some("169.254.12.34".into()),
            relay_host: Some("MacBook".into()),
            relay_sharing: false,
            ..Default::default()
        });
        snap.network = vec![link("usb0", LinkKind::Ethernet, "169.254.12.34")];
        assert_eq!(usb_status_icon(&snap), Some(UsbStatusIcon::Connected));
        assert!(!has_wired_network(&snap), "gadget usb0 must not duplicate as wired icon");

        // Desktop sharing internet via usb-relay.
        snap.usb_device.as_mut().unwrap().relay_sharing = true;
        assert_eq!(usb_status_icon(&snap), Some(UsbStatusIcon::Internet));
        assert!(!has_wired_network(&snap));

        // OS Internet Sharing via DHCP on usb0 even without desktop relay.
        snap.usb_device = Ok(UsbDeviceState {
            mode: UsbDeviceMode::Device,
            iface: Some("usb0".into()),
            cable_connected: true,
            ipv4: Some("192.168.2.5".into()),
            relay_host: None,
            relay_sharing: false,
            ..Default::default()
        });
        snap.network = vec![link("usb0", LinkKind::Ethernet, "192.168.2.5")];
        assert_eq!(usb_status_icon(&snap), Some(UsbStatusIcon::Internet));
        assert!(!has_wired_network(&snap));

        // Turning off while cable is still plugged in.
        snap.usb_device = Ok(UsbDeviceState {
            mode: UsbDeviceMode::AwaitingUnplug,
            cable_connected: true,
            ..Default::default()
        });
        snap.network.clear();
        assert_eq!(usb_status_icon(&snap), Some(UsbStatusIcon::AwaitingUnplug));
    }

    #[test]
    fn wired_network_icon_covers_host_ethernet_and_tethering() {
        let mut snap = base_snap();
        snap.network = vec![link("wlan0", LinkKind::Wifi, "192.168.1.5")];
        assert!(!has_wired_network(&snap));

        snap.network = vec![link("eth0", LinkKind::Ethernet, "10.0.0.2")];
        assert!(has_wired_network(&snap));

        // Host-mode phone USB tethering named usb0 still shows the wired indicator.
        snap.network = vec![link("usb0", LinkKind::Ethernet, "172.20.10.2")];
        assert!(has_wired_network(&snap));

        snap.network = vec![link("wwan0", LinkKind::Cellular, "100.64.1.9")];
        assert!(has_wired_network(&snap));
    }
}
