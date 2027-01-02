//! The background, dual-tone ambient aura, status bar, page titles and button hints shared by every page.

use crate::app::{App, Page};
use crate::system::{Battery, LinkKind, Snapshot};
use gizlet_base::clock;
use gizlet_base::settings::Language;
use rayui::ffi::{self, Color, Texture2D};
use rayui::icons;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::{alpha, mix, ColorScheme};

pub const TOP_H: f32 = 44.0;
pub const BAND_H: f32 = 88.0;
pub const SIDE: f32 = 24.0;
pub const BOTTOM_H: f32 = 52.0;
pub const MARGIN: f32 = 24.0;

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

/// Pre-baked opaque background textures (`320×240` bilinear RGB8) cached per
/// palette (Light, Dark, Kids Light, Kids Dark) so toggling theme never stalls
/// the UI thread re-baking 76,800 pixels on CPU, paired with a smooth 0.35 s
/// Dual-Tone Ambient Aura matching the focused app's `manifest.rgb()` (settles
/// cleanly to 0 FPS idle sleep).
pub(super) struct BackgroundCache {
    entries: Vec<(BgKey, Texture2D)>,
    active: Option<usize>,
    aura_primary: [f32; 3],
    aura_secondary: [f32; 3],
    aura_strength: f32,
    aura_init: bool,
}

impl Default for BackgroundCache {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            active: None,
            aura_primary: [0.0; 3],
            aura_secondary: [0.0; 3],
            aura_strength: 0.0,
            aura_init: false,
        }
    }
}

impl Drop for BackgroundCache {
    fn drop(&mut self) {
        if unsafe { ffi::IsWindowReady() } {
            for &(_, tex) in &self.entries {
                if tex.id != 0 {
                    unsafe { ffi::UnloadTexture(tex) };
                }
            }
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
        Page::Home => {
            if app.in_home_list() {
                app.home_list_rows()
                    .get(app.redesign.search.home_list_sel)
                    .and_then(|row| match row.item {
                        crate::app::HomeItem::Installed(pkg) => pkg.manifest.rgb(),
                        crate::app::HomeItem::Downloading(job, _) => {
                            app.store.summary_for_job(job).and_then(|s| s.rgb())
                        }
                        crate::app::HomeItem::Unpacking(item, _) => item.rgb(),
                    })
            } else if app.home_on_platform_picker() {
                None
            } else if app.home_view_mode() == crate::app::ViewMode::Coverflow {
                app.home_scope_items().get(app.home_tile).and_then(|item| match item {
                    crate::app::HomeItem::Installed(pkg) => pkg.manifest.rgb(),
                    crate::app::HomeItem::Downloading(job, _) => {
                        app.store.summary_for_job(job).and_then(|s| s.rgb())
                    }
                    crate::app::HomeItem::Unpacking(item, _) => item.rgb(),
                })
            } else {
                app.home_scope_items().get(app.redesign.home_grid_sel).and_then(|item| match item {
                    crate::app::HomeItem::Installed(pkg) => pkg.manifest.rgb(),
                    crate::app::HomeItem::Downloading(job, _) => {
                        app.store.summary_for_job(job).and_then(|s| s.rgb())
                    }
                    crate::app::HomeItem::Unpacking(item, _) => item.rgb(),
                })
            }
        }
        Page::Roms => {
            if app.in_roms_list() {
                app.roms_list_rows()
                    .get(app.redesign.search.roms_list_sel)
                    .and_then(|row| row.game.rgb())
            } else if app.roms.showing_tools_pane() {
                None
            } else {
                app.roms.focused_game().and_then(|g| g.rgb())
            }
        }
        Page::Kids => app.kids_apps().get(app.home_tile).and_then(|pkg| pkg.manifest.rgb()),
        Page::Library | Page::Services => app.grid_package().and_then(|pkg| pkg.manifest.rgb()),
        Page::AppDetails => app
            .selected_app()
            .and_then(|pkg| pkg.manifest.rgb())
            .or_else(|| app.selected_pending_rom().and_then(|g| g.rgb())),
        Page::ServiceDetails => app.selected_service().and_then(|svc| svc.package.manifest.rgb()),
        #[cfg(unix)]
        Page::NowPlaying => app.now_playing_session().and_then(|s| app.installed_package(&s.id)).and_then(|pkg| pkg.manifest.rgb()),
        _ => None,
    }
}

impl BackgroundCache {
    /// Ensures a static background texture matching `pal` is cached (called BEFORE `BeginDrawing()`).
    pub fn prepare(&mut self, pal: &ColorScheme) {
        let key = BgKey::from_pal(pal);
        if let Some(idx) = self.entries.iter().position(|(k, t)| *k == key && t.id != 0) {
            self.active = Some(idx);
            return;
        }
        if !unsafe { ffi::IsWindowReady() } {
            self.active = None;
            return;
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
        if tex.id == 0 {
            self.active = None;
            return;
        }
        if self.entries.len() >= 4 {
            let (_, old) = self.entries.remove(0);
            if old.id != 0 {
                unsafe { ffi::UnloadTexture(old) };
            }
        }
        self.entries.push((key, tex));
        self.active = Some(self.entries.len() - 1);
    }

    /// True if the ambient aura still has distance left to ease toward `app`'s target.
    pub fn aura_would_move(&self, pal: &ColorScheme, app: &App) -> bool {
        if !self.aura_init {
            return true;
        }
        let target_rgb = focused_aura_rgb(app);
        let target_strength = if target_rgb.is_some() { 1.0f32 } else { 0.0f32 };
        if (target_strength - self.aura_strength).abs() >= 0.008 {
            return true;
        }
        let (target_a, target_b) = match target_rgb {
            Some(rgb) => derived_aura_pair(rgb, pal.primary),
            None => (
                [pal.primary.r as f32, pal.primary.g as f32, pal.primary.b as f32],
                [pal.primary.r as f32, pal.primary.g as f32, pal.primary.b as f32],
            ),
        };
        (0..3).any(|i| {
            (target_a[i] - self.aura_primary[i]).abs() >= 0.8
                || (target_b[i] - self.aura_secondary[i]).abs() >= 0.8
        })
    }

    /// Draws the pre-baked opaque background and smoothly transitions the dual-tone
    /// ambient aura (`0.35 s`) for carousel/detail pages. Returns true while the
    /// aura is still easing toward its target color (false when settled → 0 FPS).
    pub fn draw(&mut self, p: &mut Painter, app: &App, dt: f32) -> bool {
        let pal = p.colors();
        let active_tex = self.active.and_then(|i| self.entries.get(i)).map(|&(_, t)| t).filter(|t| t.id != 0);
        if let Some(tex) = active_tex {
            let opaque = p.opacity >= 0.999;
            if opaque {
                unsafe {
                    ffi::rlDrawRenderBatchActive();
                    ffi::rlDisableColorBlend();
                }
            }
            p.texture(tex, 0.0, 0.0, p.w, p.h, Color { r: 255, g: 255, b: 255, a: 255 });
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
}

/// Top-bar USB Computer Mode indicator state, if active.
pub(crate) fn usb_status_icon(snap: &Snapshot) -> Option<UsbStatusIcon> {
    let u = snap.active_usb_device_port()?;
    if snap.usb_internet() {
        Some(UsbStatusIcon::Internet)
    } else if u.relay_host.is_some() || u.cable_connected {
        Some(UsbStatusIcon::Connected)
    } else {
        Some(UsbStatusIcon::Waiting)
    }
}

/// Whether a non-gadget wired Ethernet or cellular/tethering link is active.
pub(crate) fn has_wired_network(snap: &Snapshot) -> bool {
    let gadget = snap
        .active_usb_device_port()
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

    // Active AirPlay screen mirroring or audio-only streaming indicator.
    if app.cast.is_casting() {
        x -= 28.0;
        let color = if app.cast.status.phase == gizlet_device::cast_status::CastPhase::Reconnecting {
            pal.warning
        } else {
            pal.primary
        };
        if app.cast.is_audio_casting() {
            icons::speaker(p, x + 14.0, cy, 24.0, color);
        } else {
            cast_glyph(p, x + 14.0, cy, 26.0, color, mix(pal.background_top, pal.background_bottom, 0.3));
        }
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
    p.text_mid("Gizlet", x, cy - 8.0, 22.0, Weight::Display, pal.on_surface);
    let date = clock::now().date(app.lang() == Language::ZhCn);
    p.text_mid(&date, x, cy + 12.0, 16.0, Weight::Regular, pal.on_surface_variant);
}

/// A page title at the top left, fitted cleanly before `status_left`.
pub fn page_title(p: &mut Painter, title: &str, status_left: f32) {
    let pal = p.colors();
    let max_w = (status_left - MARGIN - 16.0).min(p.w - MARGIN * 2.0 - 120.0).max(80.0);
    let title = p.fit(title, max_w, 26.0, Weight::Display);
    p.text_mid(&title, MARGIN, TOP_H / 2.0 + 1.0, 26.0, Weight::Display, pal.on_surface);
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

/// What the bottom frosted caption band displays about the currently focused item.
#[derive(Clone, Debug, PartialEq)]
pub struct Caption {
    pub title: String,
    pub kind: String,
    pub status: Option<(String, u32)>,
    pub meta: String,
    pub index: usize,
    pub count: usize,
    pub dots: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TopBarBattery {
    /// Percentage text next to the clock (`· 88%` or `· ⚡88%`), replacing the battery icon.
    Percent { percent: u8, charging: bool },
    /// Dynamic Phosphor (or vector fallback) battery icon in the status icon row.
    Icon { glyph: char, percent: u8, charging: bool },
}

pub(crate) fn battery_phosphor(b: Battery) -> char {
    use super::glyphs::{
        PHOSPHOR_BATTERY_CHARGING, PHOSPHOR_BATTERY_FULL, PHOSPHOR_BATTERY_HIGH, PHOSPHOR_BATTERY_LOW,
        PHOSPHOR_BATTERY_MEDIUM, PHOSPHOR_BATTERY_WARNING,
    };
    if b.charging() {
        PHOSPHOR_BATTERY_CHARGING
    } else if b.percent <= 15 {
        PHOSPHOR_BATTERY_WARNING
    } else if b.percent <= 35 {
        PHOSPHOR_BATTERY_LOW
    } else if b.percent <= 65 {
        PHOSPHOR_BATTERY_MEDIUM
    } else if b.percent <= 90 {
        PHOSPHOR_BATTERY_HIGH
    } else {
        PHOSPHOR_BATTERY_FULL
    }
}

pub(crate) fn top_bar_battery(bat: Option<Battery>, show_percent: bool) -> Option<TopBarBattery> {
    let b = bat?;
    if show_percent {
        Some(TopBarBattery::Percent { percent: b.percent, charging: b.charging() })
    } else {
        Some(TopBarBattery::Icon { glyph: battery_phosphor(b), percent: b.percent, charging: b.charging() })
    }
}

fn battery_color(pal: ColorScheme, percent: u8, charging: bool) -> Color {
    if charging {
        pal.success
    } else if percent <= 15 {
        pal.error
    } else {
        pal.on_surface_variant
    }
}

/// Whether the current page shows the top-bar bottom-edge screen indicator.
/// Shown on top-level module screens where `L`/`R` switches screens; hidden in Kids mode
/// and on drill-down pages (`AppDetails`, `StoreDetail`, etc.) where `L`/`R` is inactive.
pub(crate) fn top_bar_shows_indicator(page: Page, kids: bool) -> bool {
    !kids
        && matches!(
            page,
            Page::Home
                | Page::Library
                | Page::Roms
                | Page::NowPlaying
                | Page::Store
                | Page::Settings
                | Page::RuntimeDetails
        )
}

/// Spring-driven bottom-edge screen indicator state for the 44 px top bar.
pub(super) struct TopBarIndicator {
    springs: [super::glyphs::Spring; crate::app::NavModule::ALL.len()],
    alpha: f32,
    target_alpha: f32,
    last_mod: Option<crate::app::NavModule>,
    moved: f64,
    pulse_active: bool,
}

impl Default for TopBarIndicator {
    fn default() -> Self {
        Self {
            springs: [super::glyphs::Spring::default(); crate::app::NavModule::ALL.len()],
            alpha: 1.0,
            target_alpha: 1.0,
            last_mod: None,
            moved: -10.0,
            pulse_active: false,
        }
    }
}

impl TopBarIndicator {
    /// Lively spring (~5% elastic overshoot) so the active dash stretches smoothly on L/R switch.
    const SPRING: (f32, f32) = (290.0, 23.0);
    const PULSE_SEC: f64 = 0.30;

    pub fn tick(&mut self, app: &App, dt: f32) {
        use super::glyphs::{approach_unit, Spring};
        use crate::app::NavModule;

        let cur = NavModule::from_page(app.page());
        let want_alpha = if top_bar_shows_indicator(app.page(), app.kids) { 1.0 } else { 0.0 };
        self.target_alpha = want_alpha;
        if self.last_mod.is_none() {
            for (i, sp) in self.springs.iter_mut().enumerate() {
                let v = if i == cur.index() { 1.0 } else { 0.0 };
                *sp = Spring { value: v, velocity: 0.0, target: v };
            }
            self.alpha = want_alpha;
            self.last_mod = Some(cur);
            self.moved = app.time - 10.0;
            self.pulse_active = false;
            return;
        }
        if self.last_mod != Some(cur) {
            self.last_mod = Some(cur);
            self.moved = app.time;
            self.pulse_active = want_alpha > 0.5;
        }
        for (i, sp) in self.springs.iter_mut().enumerate() {
            sp.target = if i == cur.index() { 1.0 } else { 0.0 };
            sp.step(Self::SPRING, dt);
        }
        self.alpha = approach_unit(self.alpha, want_alpha, 16.0, dt);
        if self.pulse_active && app.time - self.moved >= Self::PULSE_SEC {
            self.pulse_active = false;
        }
    }

    pub fn moving(&self, now: f64) -> bool {
        self.springs.iter().any(super::glyphs::Spring::moving)
            || (self.alpha - self.target_alpha).abs() > 0.002
            || (self.pulse_active && now - self.moved < Self::PULSE_SEC)
    }

    fn pulse(&self, now: f64) -> f32 {
        if !self.pulse_active {
            return 0.0;
        }
        (1.0 - super::glyphs::ease_out(((now - self.moved).max(0.0) / Self::PULSE_SEC) as f32)).clamp(0.0, 1.0)
    }
}

const NAV_ITEM_D: f32 = 26.0;
const NAV_ITEM_GAP: f32 = 4.0;
const NAV_TRACK_PAD: f32 = 3.0;
const NAV_TRACK_H: f32 = NAV_ITEM_D + NAV_TRACK_PAD * 2.0;
const NAV_BUMPER_H: f32 = 20.0;
const NAV_BUMPER_MIN_W: f32 = 22.0;
const NAV_BUMPER_FONT: f32 = super::glyphs::SMALL * 0.85;

#[derive(Clone, Copy, Debug)]
struct TopBarNavLayout {
    /// Total width occupied by `[L] ( track ) [R]` (or `( track )` if bumpers are hidden).
    total_w: f32,
    /// Width of the inner rounded module track (excluding `L`/`R` bumpers and gaps).
    track_w: f32,
    /// Width of each flanking `L`/`R` bumper hint (`0.0` when hidden).
    bumper_w: f32,
    /// Gap between each bumper hint and the rounded track (`0.0` when hidden).
    bumper_gap: f32,
    /// Expanded label width for each `NavModule` slot.
    extra: [f32; crate::app::NavModule::ALL.len()],
}

impl Default for TopBarNavLayout {
    fn default() -> Self {
        Self {
            total_w: 0.0,
            track_w: 0.0,
            bumper_w: 0.0,
            bumper_gap: 0.0,
            extra: [0.0; crate::app::NavModule::ALL.len()],
        }
    }
}

/// Computes the center module nav strip width (including flanking `L`/`R` bumper hints)
/// and per-item expanded widths so the left status zone clips strictly ahead of it and
/// 640×480 stays overlap-free.
fn top_bar_nav_metrics(
    m: &mut dyn rayui::paint::Measure,
    app: &App,
    ind: &TopBarIndicator,
    max_nav_w: f32,
    compact_bar: bool,
) -> TopBarNavLayout {
    use super::glyphs::SMALL;
    use crate::app::NavModule;

    let mods = NavModule::visible(app.now_playing_shown());
    let n = mods.len();
    let base_w = NAV_TRACK_PAD * 2.0 + n as f32 * NAV_ITEM_D + (n.saturating_sub(1) as f32) * NAV_ITEM_GAP;

    let gap = if compact_bar { 5.0 } else { 6.0 };
    let l_lbl = glyph(app, "L");
    let r_lbl = glyph(app, "R");
    let raw_l_w = (m.text_width(l_lbl, NAV_BUMPER_FONT, Weight::Bold) + 12.0).max(NAV_BUMPER_MIN_W);
    let raw_r_w = (m.text_width(r_lbl, NAV_BUMPER_FONT, Weight::Bold) + 12.0).max(NAV_BUMPER_MIN_W);
    let raw_bumper_w = raw_l_w.max(raw_r_w);
    let raw_reserve = (raw_bumper_w + gap) * 2.0;
    let show_bumpers = n > 1 && max_nav_w >= base_w + raw_reserve + 24.0;
    let (bumper_w, bumper_gap, reserve) = if show_bumpers {
        (raw_bumper_w, gap, raw_reserve)
    } else {
        (0.0, 0.0, 0.0)
    };

    let max_track_w = (max_nav_w - reserve).max(base_w.min(max_nav_w));
    let mut extra = [0.0f32; NavModule::ALL.len()];
    let mut raw_extra_sum = 0.0f32;
    for &module in mods {
        let wt_len = ind.springs[module.index()].value.clamp(0.0, 1.08);
        if wt_len > 0.001 {
            let lbl_w = m.text_width(app.t(module.title()), SMALL, Weight::Bold);
            let e = (lbl_w + 10.0) * wt_len;
            extra[module.index()] = e;
            raw_extra_sum += e;
        }
    }
    let avail_extra = (max_track_w - base_w).max(0.0);
    if raw_extra_sum > avail_extra && raw_extra_sum > 0.0 {
        let scale = avail_extra / raw_extra_sum;
        for v in &mut extra {
            *v *= scale;
        }
        raw_extra_sum = avail_extra;
    }
    let track_w = (base_w + raw_extra_sum).min(max_track_w);
    TopBarNavLayout {
        total_w: (track_w + reserve).min(max_nav_w),
        track_w,
        bumper_w,
        bumper_gap,
        extra,
    }
}

/// Draws the center module icon navigation strip inside a translucent rounded track,
/// flanked by compact `L` / `R` shoulder-button hints.
fn draw_top_bar_nav_strip(
    p: &mut Painter,
    app: &App,
    ind: &TopBarIndicator,
    nav_x: f32,
    layout: &TopBarNavLayout,
    nav_alpha: f32,
) {
    use super::glyphs::{glyph as draw_glyph, hairline, pop_at, tight_ring, tone, ORANGE, SMALL, WHITE};
    use crate::app::{Drawer, NavModule};
    use rayui::geom::Rect;
    use rayui::theme::rgb;

    if nav_alpha <= 0.01 {
        return;
    }

    let pal = p.colors();
    let cy = TOP_H * 0.5;
    let mods = NavModule::visible(app.now_playing_shown());
    let active_mod = NavModule::from_page(app.page());
    let pulse = ind.pulse(app.time);
    let store_updates = app.store.app_updates_count() > 0;
    let nav_focused = app.redesign.top_nav_focused && app.redesign.drawer == Drawer::None;
    let nav_pop = if nav_focused { pop_at(app.time, app.redesign.top_nav_moved) } else { 0.0 };

    let before = p.opacity;
    p.opacity = before * nav_alpha;

    let track_x = nav_x + layout.bumper_w + layout.bumper_gap;
    if layout.bumper_w > 0.0 {
        let l_lbl = glyph(app, "L");
        let r_lbl = glyph(app, "R");
        let base_bg = alpha(pal.on_surface, if pal.dark { 0.22 } else { 0.78 });
        let base_fg = if pal.dark { pal.on_surface } else { pal.surface };
        let l_pulse = if app.redesign.module_dir < 0.0 { pulse } else { 0.0 };
        let r_pulse = if app.redesign.module_dir > 0.0 { pulse } else { 0.0 };
        let by = cy - NAV_BUMPER_H * 0.5;
        let rx = track_x + layout.track_w + layout.bumper_gap;

        let l_bg = mix(base_bg, pal.primary, l_pulse);
        let l_fg = mix(base_fg, pal.on_primary, l_pulse);
        p.rect(nav_x, by, layout.bumper_w, NAV_BUMPER_H, 6.0, l_bg);
        p.text_center(l_lbl, nav_x + layout.bumper_w * 0.5, cy, NAV_BUMPER_FONT, Weight::Bold, l_fg);

        let r_bg = mix(base_bg, pal.primary, r_pulse);
        let r_fg = mix(base_fg, pal.on_primary, r_pulse);
        p.rect(rx, by, layout.bumper_w, NAV_BUMPER_H, 6.0, r_bg);
        p.text_center(r_lbl, rx + layout.bumper_w * 0.5, cy, NAV_BUMPER_FONT, Weight::Bold, r_fg);
    }

    let track_bg = if pal.dark {
        alpha(pal.on_surface, if nav_focused { 0.14 } else { 0.09 })
    } else {
        alpha(pal.on_surface, if nav_focused { 0.10 } else { 0.065 })
    };
    let track_y = cy - NAV_TRACK_H * 0.5;
    p.rect(track_x, track_y, layout.track_w, NAV_TRACK_H, NAV_TRACK_H * 0.5, track_bg);
    let track_outline = if nav_focused { alpha(pal.primary, 0.55) } else { hairline(p) };
    p.outline(track_x, track_y, layout.track_w, NAV_TRACK_H, NAV_TRACK_H * 0.5, if nav_focused { 1.4 } else { 1.0 }, track_outline);

    let mut sx = track_x + NAV_TRACK_PAD;
    let iy = cy - NAV_ITEM_D * 0.5;
    let mut focus_rect: Option<(f32, f32, f32, f32)> = None;
    for &m in mods {
        let wt = ind.springs[m.index()].value.clamp(0.0, 1.0);
        let item_w = NAV_ITEM_D + layout.extra[m.index()];
        let base = rgb(m.hue());
        let accent = if pal.dark && m == NavModule::Settings {
            mix(base, WHITE, 0.26)
        } else {
            base
        };
        let p_boost = if m == active_mod { pulse } else { 0.0 };
        let idle_bg = alpha(accent, if pal.dark { 0.24 } else { 0.16 });
        let active_bg = mix(accent, WHITE, (if pal.dark { 0.06 } else { 0.0 }) + 0.14 * p_boost);
        let chip_bg = mix(idle_bg, active_bg, wt);
        p.rect(sx, iy, item_w, NAV_ITEM_D, NAV_ITEM_D * 0.5, chip_bg);
        if nav_focused && m == active_mod {
            focus_rect = Some((sx, iy, item_w, NAV_ITEM_D));
        }

        let icon_fg = mix(tone(p, accent), WHITE, wt);
        let icon_cx = sx + NAV_ITEM_D * 0.5;
        draw_glyph(p, super::panels::module_glyph(m), icon_cx, cy, 15.5, icon_fg, chip_bg);

        if wt > 0.15 && item_w > NAV_ITEM_D + 6.0 {
            let text_a = ((wt - 0.15) / 0.85).clamp(0.0, 1.0);
            let tx = sx + NAV_ITEM_D - 1.0;
            let text_room = (item_w - NAV_ITEM_D - 7.0).max(0.0);
            if text_room > 4.0 {
                let prev_op = p.opacity;
                p.opacity = before * nav_alpha * text_a;
                p.push_clip(Rect::new(tx, iy, text_room + 2.0, NAV_ITEM_D));
                let fitted = p.fit(app.t(m.title()), text_room, SMALL, Weight::Bold);
                p.text_mid(&fitted, tx, cy, SMALL, Weight::Bold, WHITE);
                p.pop_clip();
                p.opacity = prev_op;
            }
        }

        if m == NavModule::Store && store_updates {
            let (dx, dy) = (sx + NAV_ITEM_D - 4.5, iy + 4.5);
            let halo = if pal.dark { pal.background_bottom } else { pal.surface };
            p.circle(dx, dy, 4.6, halo);
            p.circle(dx, dy, 3.1, rgb(ORANGE));
        }

        sx += item_w + NAV_ITEM_GAP;
    }

    if let Some((fx, fy, fw, fh)) = focus_rect {
        tight_ring(p, fx, fy, fw, fh, fh * 0.5, nav_pop);
    }

    p.opacity = before;
}

/// Redesigned 44 px three-zone frosted top bar:
/// - Bottom edge: continuous 1 px hairline.
/// - Left: time + battery + Wi-Fi + download/unpack/search pills + optional USB/wired/BT/cast/remote/SSH
///   (omits redundant music note on top-level screens, strictly clipped ahead of the center zone).
/// - Center: spring-expanding module icon nav strip flanked by `L`/`R` shoulder-button hints on top-level
///   non-kids screens, smoothly cross-fading to the centered page title on drill-down / kids / diagnostic screens.
/// - Right: contextual `[X] [Y] | [Select] [Fn]` keycaps (lit when active).
pub(super) fn draw_top_bar(
    p: &mut Painter,
    app: &App,
    ind: &TopBarIndicator,
    settings_items: &[crate::app::Item],
    frosted: bool,
) {
    use super::glyphs::{
        draw_key, glyph as draw_glyph, hairline, key_w, Glyph, CAPTION, LABEL, PHOSPHOR_LIGHTNING, SMALL, TEAL, WHITE,
    };
    use crate::app::{Drawer, Page};
    use rayui::geom::Rect;
    use rayui::theme::rgb;

    let page = app.page();
    let drawer = app.redesign.drawer;
    let store_can_filter = if app.redesign.quick_list {
        app.redesign.pre_search_store.is_none_or(|(sec, ..)| {
            !matches!(
                sec,
                crate::storefront::StoreSection::Featured
                    | crate::storefront::StoreSection::Updates
                    | crate::storefront::StoreSection::Launchers
            )
        })
    } else {
        app.store.can_filter()
    };
    let (has_x, has_y) = match page {
        Page::Home | Page::Library => (
            app.home_can_filter() || app.screenshots_can_filter(),
            app.screenshots_has_actions(),
        ),
        Page::Roms => (
            app.roms_can_filter(),
            app.roms_can_add_manual() || app.roms_can_remove_offline_card(),
        ),
        Page::Store => (store_can_filter, !app.redesign.quick_list),
        Page::StoreSearch => (true, true),
        Page::Services => (false, app.redesign.services_sel < app.installed_services().len()),
        Page::Settings | Page::RuntimeDetails => {
            let (hx, hy) = app.settings_hints(settings_items);
            (hx.is_some(), hy.is_some())
        }
        _ => (false, false),
    };
    let store_refreshing = page == Page::Store && !app.redesign.quick_list && app.store.is_manual_refreshing();
    let x_lit = matches!(drawer, Drawer::HomeFilter | Drawer::StoreFilter | Drawer::RomsFilter);
    let y_lit = matches!(drawer, Drawer::HomeNav | Drawer::StoreNav)
        || page == Page::ServiceDetails
        || store_refreshing;
    let select_lit = drawer == Drawer::Nav || app.redesign.quick_list || drawer == Drawer::Search;
    let title = app.top_bar_title();
    let clock_str = clock::now().time(app.settings.clock_24h);
    let pal = p.colors();
    let w = p.w;
    let cy = TOP_H / 2.0;
    let compact_bar = w < 700.0;
    let edge = if compact_bar { 14.0 } else { SIDE };
    let key_gap = if compact_bar { 6.0 } else { 8.0 };
    let div_pad_r = if compact_bar { 4.0 } else { 6.0 };
    let div_pad_l = if compact_bar { 8.0 } else { 14.0 };

    if frosted {
        p.frosted(0.0, 0.0, w, TOP_H, 0.0, alpha(pal.background_bottom, 0.56));
    } else {
        p.rect(0.0, 0.0, w, TOP_H, 0.0, alpha(pal.background_bottom, if pal.dark { 0.78 } else { 0.76 }));
    }
    p.gradient_v(0.0, 0.0, w, TOP_H, alpha(WHITE, if pal.dark { 0.04 } else { 0.08 }), alpha(WHITE, 0.0));
    p.rect(0.0, TOP_H - 1.0, w, 1.0, 0.0, hairline(p));

    let show_select = !app.kids && matches!(page, Page::Home | Page::Library | Page::Roms | Page::Store);

    // 1. Measure right-side keycaps first so both center and left zones stay clear.
    let mut right_used = edge + key_w(p, "Fn");
    if show_select {
        right_used += key_gap + key_w(p, "Select");
    }
    let has_ctx = has_x || has_y;
    if has_ctx {
        right_used += key_gap + div_pad_r + 1.0 + div_pad_l;
        if has_y {
            right_used += key_w(p, "Y");
            if has_x {
                right_used += key_gap;
            }
        }
        if has_x {
            right_used += key_w(p, "X");
        }
    }
    let right_left = (w - right_used).max(edge + 120.0);

    // 2. Measure center zone (nav strip and/or centered title during fade transition).
    let clock_sz = if compact_bar { CAPTION } else { LABEL };
    let clock_w = p.measure(&clock_str, clock_sz, Weight::Bold);
    let min_left_zone = edge + clock_w + 10.0;
    let nav_alpha = ind.alpha.clamp(0.0, 1.0);
    let title_alpha = (1.0 - nav_alpha).clamp(0.0, 1.0);

    let max_nav_w = (right_left - min_left_zone - 16.0).max(120.0);
    let nav_layout = if nav_alpha > 0.01 {
        top_bar_nav_metrics(p, app, ind, max_nav_w, compact_bar)
    } else {
        TopBarNavLayout::default()
    };
    let nav_w = nav_layout.total_w;
    let ideal_nav_x = (w - nav_w) * 0.5;
    let nav_x = ideal_nav_x.clamp(min_left_zone + 8.0, (right_left - 8.0 - nav_w).max(min_left_zone + 8.0));

    let max_title_w = (right_left - min_left_zone - 16.0).clamp(60.0, 300.0);
    let title_fit = if title_alpha > 0.01 {
        super::fit_line(p, &title, max_title_w, LABEL, Weight::Bold)
    } else {
        std::borrow::Cow::Borrowed("")
    };
    let title_w = if title_alpha > 0.01 { p.measure(&title_fit, LABEL, Weight::Bold) } else { 0.0 };
    let title_x = ((w - title_w) * 0.5).clamp(min_left_zone + 8.0, (right_left - 8.0 - title_w).max(min_left_zone + 8.0));

    let center_left = match (nav_alpha > 0.01, title_alpha > 0.01) {
        (true, true) => nav_x.min(title_x),
        (true, false) => nav_x,
        (false, true) => title_x,
        (false, false) => right_left,
    };

    // 3. Left zone: time + status info strictly clipped ahead of center_left.
    let left_limit = (center_left - 10.0).max(edge + clock_w);
    let snap = app.snapshot.as_ref();
    let wifi_on = snap.and_then(|s| s.wifi.as_ref().ok()).is_some_and(|w| w.on && w.adapter);
    let wifi_bars = snap.and_then(|s| s.wifi.as_ref().ok()).map_or(0, |w| match (w.link.ssid.is_some(), w.link.signal) {
        (false, _) => 0,
        (true, Some(s)) => 1 + (s / 30).min(3),
        (true, None) => 4,
    });
    let bat = snap.and_then(|s| s.battery.as_ref().ok()).copied();
    let bat_mode = top_bar_battery(bat, app.settings.battery_percent);
    let bat_icon = match bat_mode {
        Some(TopBarBattery::Icon { glyph, percent, charging }) => Some((glyph, percent, charging)),
        _ => None,
    };
    let bat_pct = match bat_mode {
        Some(TopBarBattery::Percent { percent, charging }) => Some((format!("{percent}%"), percent, charging)),
        _ => None,
    };
    let dl_badge = app.active_download_badge();
    let dl_text: Option<String> = dl_badge.and_then(|(pct, count)| match pct {
        Some(pct) => Some(format!("{pct}%")),
        None if count > 1 => Some(count.to_string()),
        None => None,
    });
    let dl_pill_w = match (&dl_badge, &dl_text) {
        (Some(_), Some(txt)) => 8.0 + 16.0 + 3.0 + p.measure(txt, SMALL, Weight::Bold) + 8.0,
        (Some(_), None) => 26.0,
        (None, _) => 0.0,
    };
    let unpack_badge = app.active_unpack_badge();
    let unpack_text: Option<String> = unpack_badge.and_then(|(pct, count)| match pct {
        Some(pct) => Some(format!("{pct}%")),
        None if count > 1 => Some(count.to_string()),
        None => None,
    });
    let unpack_pill_w = match (&unpack_badge, &unpack_text) {
        (Some(_), Some(txt)) => 8.0 + 16.0 + 3.0 + p.measure(txt, SMALL, Weight::Bold) + 8.0,
        (Some(_), None) => 26.0,
        (None, _) => 0.0,
    };
    // Omit redundant music note on top-level screens where Now Playing is already in the center nav bar.
    let show_note_icon = app.now_playing_shown() && !top_bar_shows_indicator(page, app.kids);
    let has_bt = snap.and_then(|s| s.bluetooth.as_ref().ok()).is_some_and(|b| b.summary_name().is_some());
    let has_usb = snap.and_then(usb_status_icon);
    let has_wired = snap.is_some_and(has_wired_network);
    let has_cast = app.cast.is_casting();
    let has_remote = app.remote.running();
    let has_ssh = snap.and_then(|s| s.ssh.as_ref().ok()).is_some_and(|s| s.running);

    let both_badges = dl_badge.is_some() && unpack_badge.is_some() && w < 760.0;
    let combined_text: Option<String> = if both_badges {
        match (&dl_text, &unpack_text) {
            (Some(a), Some(b)) => Some(format!("{a}·{b}")),
            (Some(a), None) => Some(a.clone()),
            (None, Some(b)) => Some(b.clone()),
            (None, None) => {
                let total = dl_badge.map_or(0, |(_, c)| c) + unpack_badge.map_or(0, |(_, c)| c);
                Some(total.to_string())
            }
        }
    } else {
        None
    };
    let combined_pill_w = if both_badges {
        let tw = combined_text.as_deref().map_or(0.0, |t| p.measure(t, SMALL, Weight::Bold) + 3.0);
        8.0 + 16.0 + tw + 8.0
    } else {
        0.0
    };

    p.push_clip(Rect::new(0.0, 0.0, left_limit, TOP_H));
    let mut x = edge;
    x += p.text_mid(&clock_str, x, cy, clock_sz, Weight::Bold, pal.on_surface);

    let bat_bolt_w = if bat_pct.as_ref().is_some_and(|(_, _, charging)| *charging) { 14.0 } else { 0.0 };
    if let Some((label, percent, charging)) = &bat_pct {
        let sep = if compact_bar { "·" } else { " · " };
        let pct_w = p.measure(sep, clock_sz, Weight::Regular) + bat_bolt_w + p.measure(label, clock_sz, Weight::Regular);
        if x + pct_w <= left_limit {
            x += p.text_mid(sep, x, cy, clock_sz, Weight::Regular, alpha(pal.on_surface_variant, 0.55));
            let bc = battery_color(pal, *percent, *charging);
            if *charging {
                if p.fonts.has_phosphor() {
                    p.phosphor(PHOSPHOR_LIGHTNING, x + 6.5, cy, 18.0, Weight::Bold, bc);
                } else {
                    icons::bolt(p, x + 6.0, cy, 13.0, bc);
                }
                x += bat_bolt_w;
            }
            x += p.text_mid(label, x, cy, clock_sz, Weight::Regular, bc);
        }
    }
    x += if compact_bar { 6.0 } else { 10.0 };

    // Reserve room for the live search pill on dense lists when a query is active.
    let search_room = (left_limit - x).clamp(0.0, 140.0);
    let search_pill = super::dense_list::top_bar_search_pill(p, app, search_room);
    let search_pill_w = search_pill.as_ref().map_or(0.0, |(_, sw)| *sw);
    let icons_limit = if search_pill_w > 0.0 {
        (left_limit - search_pill_w - 6.0).max(x)
    } else {
        left_limit
    };

    if p.fonts.has_phosphor() {
        let icon_size = if compact_bar { 20.0 } else { 22.0 };
        let icon_step = if compact_bar { 21.0 } else { 24.0 };
        let half = icon_size * 0.5;
        let mut icx = x + half;
        let put_ch = |p: &mut Painter, icx: &mut f32, ch: char, col: Color| {
            if *icx + half <= icons_limit {
                p.phosphor(ch, *icx, cy, icon_size, Weight::Bold, col);
                *icx += icon_step;
            }
        };
        if wifi_on {
            let wc = if wifi_bars > 0 { pal.on_surface_variant } else { alpha(pal.on_surface_variant, 0.35) };
            put_ch(p, &mut icx, Glyph::Wifi.phosphor(), wc);
        }
        if let Some((glyph, percent, charging)) = bat_icon {
            put_ch(p, &mut icx, glyph, battery_color(pal, percent, charging));
        }
        if both_badges {
            let px0 = icx - half;
            if px0 + combined_pill_w <= icons_limit {
                let ph = 22.0;
                let fill = alpha(pal.primary, if pal.dark { 0.22 } else { 0.14 });
                p.rect(px0, cy - ph * 0.5, combined_pill_w, ph, ph * 0.5, fill);
                p.outline(px0, cy - ph * 0.5, combined_pill_w, ph, ph * 0.5, 1.0, alpha(pal.primary, 0.45));
                p.phosphor(Glyph::Download.phosphor(), px0 + 15.0, cy, 16.0, Weight::Bold, pal.primary);
                if let Some(txt) = &combined_text {
                    p.text_mid(txt, px0 + 25.0, cy, SMALL, Weight::Bold, pal.primary);
                }
                icx = px0 + combined_pill_w + 6.0 + half;
            } else {
                put_ch(p, &mut icx, Glyph::Download.phosphor(), pal.primary);
                put_ch(p, &mut icx, Glyph::Package.phosphor(), rgb(TEAL));
            }
        } else {
            if dl_badge.is_some() {
                let px0 = icx - half;
                if px0 + dl_pill_w <= icons_limit {
                    let ph = 22.0;
                    let fill = alpha(pal.primary, if pal.dark { 0.22 } else { 0.14 });
                    p.rect(px0, cy - ph * 0.5, dl_pill_w, ph, ph * 0.5, fill);
                    p.outline(px0, cy - ph * 0.5, dl_pill_w, ph, ph * 0.5, 1.0, alpha(pal.primary, 0.45));
                    if let Some(txt) = &dl_text {
                        p.phosphor(Glyph::Download.phosphor(), px0 + 15.0, cy, 16.0, Weight::Bold, pal.primary);
                        p.text_mid(txt, px0 + 25.0, cy, SMALL, Weight::Bold, pal.primary);
                    } else {
                        p.phosphor(Glyph::Download.phosphor(), px0 + dl_pill_w * 0.5, cy, 16.0, Weight::Bold, pal.primary);
                    }
                    icx = px0 + dl_pill_w + 6.0 + half;
                } else {
                    put_ch(p, &mut icx, Glyph::Download.phosphor(), pal.primary);
                }
            }
            if unpack_badge.is_some() {
                let uc = rgb(TEAL);
                let px0 = icx - half;
                if px0 + unpack_pill_w <= icons_limit {
                    let ph = 22.0;
                    let fill = alpha(uc, if pal.dark { 0.22 } else { 0.14 });
                    p.rect(px0, cy - ph * 0.5, unpack_pill_w, ph, ph * 0.5, fill);
                    p.outline(px0, cy - ph * 0.5, unpack_pill_w, ph, ph * 0.5, 1.0, alpha(uc, 0.48));
                    if let Some(txt) = &unpack_text {
                        p.phosphor(Glyph::Package.phosphor(), px0 + 15.0, cy, 16.0, Weight::Bold, uc);
                        p.text_mid(txt, px0 + 25.0, cy, SMALL, Weight::Bold, uc);
                    } else {
                        p.phosphor(Glyph::Package.phosphor(), px0 + unpack_pill_w * 0.5, cy, 16.0, Weight::Bold, uc);
                    }
                    icx = px0 + unpack_pill_w + 6.0 + half;
                } else {
                    put_ch(p, &mut icx, Glyph::Package.phosphor(), uc);
                }
            }
        }
        if show_note_icon {
            put_ch(p, &mut icx, Glyph::Note.phosphor(), pal.primary);
        }
        if let Some(st) = has_usb {
            let uc = match st {
                UsbStatusIcon::Internet => pal.success,
                UsbStatusIcon::Connected => pal.on_surface_variant,
                UsbStatusIcon::Waiting => alpha(pal.on_surface_variant, 0.35),
            };
            put_ch(p, &mut icx, Glyph::Usb.phosphor(), uc);
        }
        if has_wired {
            put_ch(p, &mut icx, Glyph::Network.phosphor(), pal.on_surface_variant);
        }
        if has_bt {
            put_ch(p, &mut icx, Glyph::Bluetooth.phosphor(), pal.primary);
        }
        if has_cast {
            let color = if app.cast.status.phase == gizlet_device::cast_status::CastPhase::Reconnecting {
                pal.warning
            } else {
                pal.primary
            };
            let g = if app.cast.is_audio_casting() {
                Glyph::Speaker.phosphor()
            } else {
                Glyph::Cast.phosphor()
            };
            put_ch(p, &mut icx, g, color);
        }
        if has_remote {
            put_ch(p, &mut icx, Glyph::Globe.phosphor(), pal.primary);
        }
        if has_ssh {
            put_ch(p, &mut icx, Glyph::Terminal.phosphor(), pal.success);
        }
        x = (icx - half).max(x);
    } else {
        let mut ix = x;
        if wifi_on && ix + 22.0 <= icons_limit {
            icons::wifi(p, ix + 9.5, cy, 18.0, wifi_bars, pal.on_surface_variant, alpha(pal.on_surface_variant, 0.25));
            ix += 24.0;
        }
        if let Some((_, percent, charging)) = bat_icon {
            if ix + 26.0 <= icons_limit {
                let fill = battery_color(pal, percent, charging);
                icons::battery(p, ix, cy, 11.0, percent, charging, pal.on_surface_variant, fill);
                ix += 28.0;
            }
        }
        if both_badges {
            if ix + combined_pill_w <= icons_limit {
                let ph = 22.0;
                let fill = alpha(pal.primary, if pal.dark { 0.22 } else { 0.14 });
                p.rect(ix, cy - ph * 0.5, combined_pill_w, ph, ph * 0.5, fill);
                p.outline(ix, cy - ph * 0.5, combined_pill_w, ph, ph * 0.5, 1.0, alpha(pal.primary, 0.45));
                draw_glyph(p, Glyph::Download, ix + 14.0, cy, 14.0, pal.primary, pal.surface);
                if let Some(txt) = &combined_text {
                    p.text_mid(txt, ix + 24.0, cy, SMALL, Weight::Bold, pal.primary);
                }
                ix += combined_pill_w + 6.0;
            } else if ix + 18.0 <= icons_limit {
                draw_glyph(p, Glyph::Download, ix + 8.0, cy, 15.0, pal.primary, pal.surface);
                ix += 20.0;
            }
        } else {
            if dl_badge.is_some() {
                if ix + dl_pill_w <= icons_limit {
                    let ph = 22.0;
                    let fill = alpha(pal.primary, if pal.dark { 0.22 } else { 0.14 });
                    p.rect(ix, cy - ph * 0.5, dl_pill_w, ph, ph * 0.5, fill);
                    p.outline(ix, cy - ph * 0.5, dl_pill_w, ph, ph * 0.5, 1.0, alpha(pal.primary, 0.45));
                    if let Some(txt) = &dl_text {
                        draw_glyph(p, Glyph::Download, ix + 14.0, cy, 14.0, pal.primary, pal.surface);
                        p.text_mid(txt, ix + 24.0, cy, SMALL, Weight::Bold, pal.primary);
                    } else {
                        draw_glyph(p, Glyph::Download, ix + dl_pill_w * 0.5, cy, 14.0, pal.primary, pal.surface);
                    }
                    ix += dl_pill_w + 6.0;
                } else if ix + 18.0 <= icons_limit {
                    draw_glyph(p, Glyph::Download, ix + 8.0, cy, 15.0, pal.primary, pal.surface);
                    ix += 20.0;
                }
            }
            if unpack_badge.is_some() {
                let uc = rgb(TEAL);
                if ix + unpack_pill_w <= icons_limit {
                    let ph = 22.0;
                    let fill = alpha(uc, if pal.dark { 0.22 } else { 0.14 });
                    p.rect(ix, cy - ph * 0.5, unpack_pill_w, ph, ph * 0.5, fill);
                    p.outline(ix, cy - ph * 0.5, unpack_pill_w, ph, ph * 0.5, 1.0, alpha(uc, 0.48));
                    if let Some(txt) = &unpack_text {
                        draw_glyph(p, Glyph::Package, ix + 14.0, cy, 14.0, uc, pal.surface);
                        p.text_mid(txt, ix + 24.0, cy, SMALL, Weight::Bold, uc);
                    } else {
                        draw_glyph(p, Glyph::Package, ix + unpack_pill_w * 0.5, cy, 14.0, uc, pal.surface);
                    }
                    ix += unpack_pill_w + 6.0;
                } else if ix + 18.0 <= icons_limit {
                    draw_glyph(p, Glyph::Package, ix + 8.0, cy, 15.0, uc, pal.surface);
                    ix += 20.0;
                }
            }
        }
        if show_note_icon && ix + 18.0 <= icons_limit {
            draw_glyph(p, Glyph::Note, ix + 8.0, cy, 15.0, pal.primary, pal.surface);
            ix += 20.0;
        }
        if let Some(st) = has_usb {
            if ix + 18.0 <= icons_limit {
                let uc = match st {
                    UsbStatusIcon::Internet => pal.success,
                    UsbStatusIcon::Connected => pal.on_surface_variant,
                    UsbStatusIcon::Waiting => alpha(pal.on_surface_variant, 0.35),
                };
                draw_glyph(p, Glyph::Usb, ix + 8.0, cy, 15.0, uc, pal.surface);
                ix += 20.0;
            }
        }
        if has_wired && ix + 18.0 <= icons_limit {
            draw_glyph(p, Glyph::Network, ix + 8.0, cy, 15.0, pal.on_surface_variant, pal.surface);
            ix += 20.0;
        }
        if has_bt && ix + 18.0 <= icons_limit {
            draw_glyph(p, Glyph::Bluetooth, ix + 8.0, cy, 15.0, pal.primary, pal.surface);
            ix += 20.0;
        }
        if has_cast && ix + 18.0 <= icons_limit {
            draw_glyph(p, Glyph::Cast, ix + 8.0, cy, 15.0, pal.primary, pal.surface);
            ix += 20.0;
        }
        if has_remote && ix + 18.0 <= icons_limit {
            draw_glyph(p, Glyph::Globe, ix + 8.0, cy, 15.0, pal.primary, pal.surface);
            ix += 20.0;
        }
        if has_ssh && ix + 18.0 <= icons_limit {
            draw_glyph(p, Glyph::Terminal, ix + 8.0, cy, 15.0, pal.success, pal.surface);
            ix += 20.0;
        }
        x = ix;
    }

    if let Some((label, width)) = search_pill {
        let sx = x.min((left_limit - width).max(edge));
        if sx + width <= left_limit + 0.5 {
            super::dense_list::draw_top_bar_search_pill(p, &label, sx, cy, width);
        }
    }
    p.pop_clip();

    // 4. Center zone: module icon navigation bar (top-level) cross-fading with centered page title.
    if nav_alpha > 0.01 {
        draw_top_bar_nav_strip(p, app, ind, nav_x, &nav_layout, nav_alpha);
    }
    if title_alpha > 0.01 && !title_fit.is_empty() {
        let before = p.opacity;
        p.opacity = before * title_alpha;
        p.text_mid(&title_fit, title_x, cy, LABEL, Weight::Bold, pal.on_surface);
        p.opacity = before;
    }

    // 5. Right zone: contextual keycaps `[X] [Y] | [Select] [Fn]`.
    let mut rx = w - edge;
    rx -= key_w(p, "Fn");
    draw_key(p, "Fn", rx, cy, drawer == Drawer::Quick);
    rx -= key_gap;
    if show_select {
        rx -= key_w(p, "Select");
        draw_key(p, "Select", rx, cy, select_lit);
        rx -= key_gap;
    }
    if has_ctx {
        rx -= div_pad_r;
        p.rect(rx, cy - 9.0, 1.0, 18.0, 0.0, alpha(pal.on_surface, 0.22));
        rx -= div_pad_l;
        if has_y {
            rx -= key_w(p, "Y");
            let yw = draw_key(p, "Y", rx, cy, y_lit);
            if store_refreshing {
                rayui::icons::spinner(p, rx + yw * 0.5, cy, yw * 0.5 + 3.0, 2.0, pal.primary);
            }
            if has_x {
                rx -= key_gap;
            }
        }
        if has_x {
            rx -= key_w(p, "X");
            draw_key(p, "X", rx, cy, x_lit);
        }
    }
}

const TITLE_GAP: f32 = 12.0;
const CHIP_GAP: f32 = 8.0;

struct BandHeading<'a> {
    title: std::borrow::Cow<'a, str>,
    kind: &'a str,
    status: std::borrow::Cow<'a, str>,
}

/// The counter has already been reserved. Keep enough of the title to identify
/// the game, then prefer its status over a platform chip if both won't fit.
fn band_heading<'a>(p: &mut dyn rayui::paint::Measure, c: &'a Caption, room: f32) -> BandHeading<'a> {
    use super::glyphs::{chip_w, status_chip_w, CAPTION, HEADLINE, STATUS_CHIP_PADDING};
    let keep = p.text_width(&c.title, HEADLINE, Weight::Bold).min(160.0);
    let status_room = room - keep - TITLE_GAP - STATUS_CHIP_PADDING;
    let status = c.status.as_ref()
        .map(|(s, _)| super::fit_line(p, s, status_room, CAPTION, Weight::Bold))
        .unwrap_or_default();
    let mut left = room;
    if !status.is_empty() {
        left -= TITLE_GAP + status_chip_w(p, &status);
    }
    let mut kind = "";
    if !c.kind.is_empty() {
        let cost = chip_w(p, &c.kind) + if status.is_empty() { TITLE_GAP } else { CHIP_GAP };
        if cost + keep <= left {
            kind = &c.kind;
            left -= cost;
        }
    }
    BandHeading { title: super::fit_line(p, &c.title, left, HEADLINE, Weight::Bold), kind, status }
}

/// The kids carousel has no item limit. Switch to the grid's progress bar
/// before its dots consume more than a quarter of the caption row.
fn band_dots(count: usize, width: f32) -> Option<(f32, f32, f32)> {
    let (step, pill, radius) = if count > 10 { (9.0, 11.0, 2.4) } else { (12.0, 14.0, 3.0) };
    let span = count.saturating_sub(1) as f32 * step + pill;
    (count > 0 && span <= width * 0.25).then_some((step, pill, radius))
}

/// Redesigned 88 px frosted bottom caption band (fades out when a drawer opens or on full-height pages).
pub fn draw_band(p: &mut Painter, c: &Caption, a: f32, frosted: bool) {
    use super::glyphs::{chip, hairline, status_chip, HEADLINE, LABEL};
    use rayui::theme::rgb;

    if a <= 0.01 {
        return;
    }
    let pal = p.colors();
    let (w, h) = (p.w, p.h);
    let top = h - BAND_H;
    let before = p.opacity;
    p.opacity = before * a;
    if frosted {
        p.frosted(0.0, top, w, BAND_H, 0.0, alpha(pal.background_bottom, 0.62));
    } else {
        p.rect(0.0, top, w, BAND_H, 0.0, alpha(pal.background_bottom, if pal.dark { 0.82 } else { 0.80 }));
    }
    p.rect(0.0, top, w, 1.0, 0.0, hairline(p));

    let (x, right) = (SIDE, w - SIDE);
    let title_cy = top + 30.0;
    let meta_cy = top + 66.0;
    let mut title_room = right - x;
    let mut meta_room = right - x;
    if c.count > 0 {
        let index = format!("{} / {}", c.index + 1, c.count);
        let iw = p.measure(&index, LABEL, Weight::Bold);
        p.text_right(&index, right, title_cy, LABEL, Weight::Bold, pal.on_surface);
        title_room -= iw + 20.0;
        let dots = band_dots(c.count, meta_room).filter(|_| c.dots);
        let ind_w = if let Some((step, pill, dot_r)) = dots {
            let x0 = right - (c.count as f32 - 1.0) * step - pill * 0.5;
            for i in 0..c.count {
                if i == c.index {
                    p.rect(x0 + i as f32 * step - pill / 2.0, meta_cy - 3.0, pill, 6.0, 3.0, pal.primary);
                } else {
                    p.circle(x0 + i as f32 * step, meta_cy, dot_r, alpha(pal.on_surface, 0.32));
                }
            }
            (c.count as f32 - 1.0) * step + pill
        } else {
            let bw = 96.0;
            let f = (c.index as f32 + 1.0) / c.count.max(1) as f32;
            p.rect(right - bw, meta_cy - 2.0, bw, 4.0, 2.0, alpha(pal.on_surface, 0.16));
            p.rect(right - bw, meta_cy - 2.0, bw * f, 4.0, 2.0, pal.primary);
            bw
        };
        meta_room -= ind_w + 20.0;
    }
    let heading = band_heading(p, c, title_room);
    let tw = p.text_mid(&heading.title, x, title_cy, HEADLINE, Weight::Bold, pal.on_surface);
    let mut cx = x + tw + TITLE_GAP;
    if !heading.kind.is_empty() {
        cx += chip(p, heading.kind, cx, title_cy + 1.0, pal.on_surface_variant, false) + CHIP_GAP;
    }
    if let Some((_, color)) = c.status.as_ref().filter(|_| !heading.status.is_empty()) {
        status_chip(p, &heading.status, cx, title_cy + 1.0, rgb(*color));
    }
    let meta = super::fit_line(p, &c.meta, meta_room, LABEL, Weight::Regular);
    p.text_mid(&meta, x, meta_cy, LABEL, Weight::Regular, pal.on_surface_variant);
    p.opacity = before;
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
    use crate::system::{Link, UsbPortMode, UsbPortState};

    #[test]
    fn band_reserves_the_counter_even_for_oversized_chips() {
        use crate::ui::glyphs::{chip_w, status_chip_w, HEADLINE, LABEL};
        use crate::ui::tests::TestMeasure;
        use rayui::paint::Measure;
        let mut m = TestMeasure;
        let room = 640.0 - 2.0 * SIDE - m.text_width("999 / 999", LABEL, Weight::Bold) - 20.0;
        let long = "长".repeat(80);
        for (kind, status) in [("PSP", "缺资源"), ("PC Engine", "Downloading 100%"), ("", ""), ("PSP", long.as_str())] {
            let c = Caption {
                title: "Long title 游戏名".repeat(6), kind: kind.into(),
                status: (!status.is_empty()).then(|| (status.into(), 0)),
                meta: String::new(), index: 998, count: 999, dots: false,
            };
            let h = band_heading(&mut m, &c, room);
            let mut used = m.text_width(&h.title, HEADLINE, Weight::Bold);
            assert!(used >= 100.0);
            if !h.kind.is_empty() {
                used += TITLE_GAP + chip_w(&mut m, h.kind);
            }
            if !status.is_empty() {
                assert!(!h.status.is_empty());
                used += if h.kind.is_empty() { TITLE_GAP } else { CHIP_GAP };
                used += status_chip_w(&mut m, &h.status);
            }
            assert!(used <= room, "{kind} {status}: {used} > {room}");
        }
        assert!(band_dots(14, 640.0 - 2.0 * SIDE).is_some());
        assert!(band_dots(100, 640.0 - 2.0 * SIDE).is_none());
    }

    fn base_snap() -> Snapshot {
        let mut s = crate::system::probe(std::env::temp_dir());
        s.network.clear();
        s.usb_ports = Ok(vec![UsbPortState::default()]);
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
        snap.usb_ports = Ok(vec![UsbPortState { mode: UsbPortMode::Device, ..Default::default() }]);
        assert_eq!(usb_status_icon(&snap), Some(UsbStatusIcon::Waiting));

        // Cable attached / direct link only (link-local address, sharing off).
        snap.usb_ports = Ok(vec![UsbPortState {
            mode: UsbPortMode::Device,
            iface: Some("usb0".into()),
            cable_connected: true,
            ipv4: Some("169.254.12.34".into()),
            relay_host: Some("MacBook".into()),
            relay_sharing: false,
            ..Default::default()
        }]);
        snap.network = vec![link("usb0", LinkKind::Ethernet, "169.254.12.34")];
        assert_eq!(usb_status_icon(&snap), Some(UsbStatusIcon::Connected));
        assert!(!has_wired_network(&snap), "gadget usb0 must not duplicate as wired icon");

        // Desktop sharing internet via usb-relay.
        snap.usb_ports.as_mut().unwrap()[0].relay_sharing = true;
        assert_eq!(usb_status_icon(&snap), Some(UsbStatusIcon::Internet));
        assert!(!has_wired_network(&snap));

        // OS Internet Sharing via DHCP on usb0 even without desktop relay.
        snap.usb_ports = Ok(vec![UsbPortState {
            mode: UsbPortMode::Device,
            iface: Some("usb0".into()),
            cable_connected: true,
            ipv4: Some("192.168.2.5".into()),
            relay_host: None,
            relay_sharing: false,
            ..Default::default()
        }]);
        snap.network = vec![link("usb0", LinkKind::Ethernet, "192.168.2.5")];
        assert_eq!(usb_status_icon(&snap), Some(UsbStatusIcon::Internet));
        assert!(!has_wired_network(&snap));

        // Disabled mode hides the top-bar USB device indicator.
        snap.usb_ports = Ok(vec![UsbPortState {
            mode: UsbPortMode::Disabled,
            ..Default::default()
        }]);
        snap.network.clear();
        assert_eq!(usb_status_icon(&snap), None);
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

    #[test]
    fn top_bar_battery_switches_between_percent_and_dynamic_icon() {
        use super::super::glyphs::{
            phosphor_seed, PHOSPHOR_BATTERY_CHARGING, PHOSPHOR_BATTERY_FULL, PHOSPHOR_BATTERY_HIGH,
            PHOSPHOR_BATTERY_LOW, PHOSPHOR_BATTERY_MEDIUM, PHOSPHOR_BATTERY_WARNING, PHOSPHOR_LIGHTNING,
        };
        use crate::system::Charge;

        let bat = |percent, charge| Battery { percent, charge, power_mw: None, minutes_left: None };

        assert_eq!(top_bar_battery(None, true), None);
        assert_eq!(top_bar_battery(None, false), None);

        // Percentage enabled: replaces the battery icon with text (+ charging flag).
        assert_eq!(
            top_bar_battery(Some(bat(88, Charge::Discharging)), true),
            Some(TopBarBattery::Percent { percent: 88, charging: false }),
        );
        assert_eq!(
            top_bar_battery(Some(bat(88, Charge::Charging)), true),
            Some(TopBarBattery::Percent { percent: 88, charging: true }),
        );
        assert_eq!(
            top_bar_battery(Some(bat(100, Charge::Full)), true),
            Some(TopBarBattery::Percent { percent: 100, charging: true }),
        );

        // Percentage disabled: shows dynamic battery icon for charging and each level bucket.
        for (b, expected_glyph, expected_charging) in [
            (bat(10, Charge::Charging), PHOSPHOR_BATTERY_CHARGING, true),
            (bat(100, Charge::Full), PHOSPHOR_BATTERY_CHARGING, true),
            (bat(60, Charge::Plugged), PHOSPHOR_BATTERY_CHARGING, true),
            (bat(0, Charge::Discharging), PHOSPHOR_BATTERY_WARNING, false),
            (bat(15, Charge::Discharging), PHOSPHOR_BATTERY_WARNING, false),
            (bat(16, Charge::Discharging), PHOSPHOR_BATTERY_LOW, false),
            (bat(35, Charge::Discharging), PHOSPHOR_BATTERY_LOW, false),
            (bat(36, Charge::Discharging), PHOSPHOR_BATTERY_MEDIUM, false),
            (bat(65, Charge::Discharging), PHOSPHOR_BATTERY_MEDIUM, false),
            (bat(66, Charge::Discharging), PHOSPHOR_BATTERY_HIGH, false),
            (bat(90, Charge::Discharging), PHOSPHOR_BATTERY_HIGH, false),
            (bat(91, Charge::Discharging), PHOSPHOR_BATTERY_FULL, false),
            (bat(100, Charge::Discharging), PHOSPHOR_BATTERY_FULL, false),
        ] {
            assert_eq!(
                top_bar_battery(Some(b), false),
                Some(TopBarBattery::Icon {
                    glyph: expected_glyph,
                    percent: b.percent,
                    charging: expected_charging,
                }),
            );
        }

        // Every dynamic battery / lightning glyph must be pre-seeded in the Phosphor atlas.
        let seed = phosphor_seed();
        for ch in [
            PHOSPHOR_BATTERY_CHARGING,
            PHOSPHOR_BATTERY_FULL,
            PHOSPHOR_BATTERY_HIGH,
            PHOSPHOR_BATTERY_LOW,
            PHOSPHOR_BATTERY_MEDIUM,
            PHOSPHOR_BATTERY_WARNING,
            PHOSPHOR_LIGHTNING,
        ] {
            assert!(seed.contains(ch), "missing phosphor seed for U+{:04X}", ch as u32);
        }
    }

    #[test]
    fn top_bar_indicator_visibility_matches_top_level_non_kids_pages() {
        for page in [
            Page::Home,
            Page::Library,
            Page::Roms,
            Page::NowPlaying,
            Page::Store,
            Page::Settings,
            Page::RuntimeDetails,
        ] {
            assert!(top_bar_shows_indicator(page, false), "{page:?} should show indicator");
            assert!(!top_bar_shows_indicator(page, true), "{page:?} must hide indicator in kids mode");
        }
        for page in [
            Page::Kids,
            Page::Welcome,
            Page::Services,
            Page::AppDetails,
            Page::RomMatchPicker,
            Page::ServiceDetails,
            Page::StoreDetail,
            Page::StoreComments,
            Page::StoreSearch,
            Page::ProfileDetails,
            Page::BtRemoteConfig,
            Page::GamepadConfig,
            Page::ButtonTest,
            Page::AppButtonMap,
            Page::UsbGamepad,
            Page::DisplayTest,
            Page::AudioTest,
            Page::Diagnostics,
            Page::Power,
        ] {
            assert!(!top_bar_shows_indicator(page, false), "{page:?} must hide indicator");
        }
    }

    #[test]
    fn top_bar_indicator_springs_animate_and_settle_to_idle_sleep() {
        use crate::app::NavModule;

        let prefix = std::env::temp_dir().join(format!("gizlet-top-ind-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&prefix);
        std::fs::create_dir_all(&prefix).unwrap();
        let mut app = App::with_prefix(prefix.clone(), None);
        app.go_module(NavModule::Home, -1.0);
        let mut ind = TopBarIndicator::default();

        // First frame snaps to Home without spawning an idle redraw loop.
        ind.tick(&app, 1.0 / 60.0);
        assert!(!ind.moving(app.time));
        assert!((ind.springs[NavModule::Home.index()].value - 1.0).abs() < 1e-4);
        assert!((ind.alpha - 1.0).abs() < 1e-4);

        // Switching to Store activates spring + arrival pulse.
        app.switch_module(1);
        assert_eq!(app.page(), Page::Store);
        ind.tick(&app, 0.0);
        assert!(ind.moving(app.time), "switch must request redraws even on dt=0 frame");
        assert!(ind.pulse(app.time) > 0.9);

        for _ in 0..90 {
            app.time += 1.0 / 60.0;
            ind.tick(&app, 1.0 / 60.0);
        }
        assert!(!ind.moving(app.time), "springs and pulse must settle for 0 FPS idle sleep");
        assert!((ind.springs[NavModule::Store.index()].value - 1.0).abs() < 1e-3);
        assert!(ind.springs[NavModule::Home.index()].value.abs() < 1e-3);

        // Entering a detail page fades indicator alpha cleanly to 0 and settles.
        app.open_for_launcher("store/detail/github.com/gizlet/overeaten", None);
        assert_eq!(app.page(), Page::StoreDetail);
        ind.tick(&app, 0.0);
        assert!(ind.moving(app.time), "alpha fade-out must animate");
        for _ in 0..60 {
            app.time += 1.0 / 60.0;
            ind.tick(&app, 1.0 / 60.0);
        }
        assert!(!ind.moving(app.time), "fade-out must settle to 0 FPS idle sleep");
        assert_eq!(ind.alpha, 0.0);

        let _ = std::fs::remove_dir_all(&prefix);
    }

    #[test]
    fn top_bar_nav_metrics_includes_symmetrical_lr_bumpers_and_respects_bounds() {
        use crate::app::NavModule;
        use crate::ui::tests::TestMeasure;

        let prefix = std::env::temp_dir().join(format!("gizlet-top-lr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&prefix);
        std::fs::create_dir_all(&prefix).unwrap();
        let mut app = App::with_prefix(prefix.clone(), None);
        let mut m = TestMeasure;

        for lang in [Language::ZhCn, Language::En] {
            app.settings.language = lang;
            for module in [NavModule::Home, NavModule::Store, NavModule::Roms, NavModule::Settings] {
                app.go_module(module, 1.0);
                let mut ind = TopBarIndicator::default();
                ind.tick(&app, 1.0 / 60.0);

                // Tight 640×480 budget (clock + X + Y + Select + Fn reserved).
                let compact = top_bar_nav_metrics(&mut m, &app, &ind, 340.0, true);
                assert!(compact.bumper_w >= NAV_BUMPER_MIN_W);
                assert_eq!(compact.bumper_gap, 5.0);
                assert!(compact.total_w <= 340.0);
                assert!(
                    (compact.total_w - (compact.track_w + (compact.bumper_w + compact.bumper_gap) * 2.0)).abs() < 0.01,
                    "total_w must wrap track_w + symmetrical L/R bumpers"
                );
                assert!(compact.extra[module.index()] > 10.0);

                // Wide desktop budget uses 6 px bumper gap.
                let wide = top_bar_nav_metrics(&mut m, &app, &ind, 600.0, false);
                assert!(wide.bumper_w >= NAV_BUMPER_MIN_W);
                assert_eq!(wide.bumper_gap, 6.0);
                assert!(wide.total_w <= 600.0);
            }
        }

        // Ultra-narrow viewport hides L/R bumpers rather than overflowing `max_nav_w`.
        app.go_module(NavModule::Home, 1.0);
        let mut ind = TopBarIndicator::default();
        ind.tick(&app, 1.0 / 60.0);
        let squeezed = top_bar_nav_metrics(&mut m, &app, &ind, 150.0, true);
        assert_eq!(squeezed.bumper_w, 0.0);
        assert_eq!(squeezed.bumper_gap, 0.0);
        assert!(squeezed.total_w <= 150.0);

        let _ = std::fs::remove_dir_all(&prefix);
    }
}
