//! Toasts, menus and the on-screen keyboard, drawn over the page.
//!
//! `keyboard()` and `dialog()` use two-pass submission (shapes/icons in Pass 1
//! while `ShapeAtlas` stays bound, then grouped text faces in Pass 2) to collapse
//! ~90 alternating draw calls down to ≤ 3 draw calls with zero per-key heap allocations.

use super::chrome;
use super::ease_out;
use super::home::focus_ring;
use crate::app::{App, BtVoiceUi, DialogAction, TOAST_SECONDS, USB_HOST_HOLD_SECONDS};
use crate::i18n::T;
use crate::keyboard::{key_center, Key, COLUMNS};
use crate::system::PowerAction;
use rayui::icons;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::{alpha, rgb};

pub fn toasts(p: &mut Painter, app: &App) {
    let pal = p.colors();
    let mut y = p.h - chrome::BAND_H - 16.0;
    for toast in app.toasts.iter().rev() {
        let fade_in = ease_out(toast.age / 0.2);
        let fade_out = ((TOAST_SECONDS - toast.age) / 0.3).clamp(0.0, 1.0);
        let a = fade_in.min(fade_out);
        // A long message takes more lines rather than being cut short.
        let mut lines = p.wrap(&toast.text, p.w * 0.8, 23.0, Weight::Regular);
        if lines.len() > 3 {
            let rest = lines[2..].join(" ");
            lines.truncate(2);
            lines.push(p.fit(&rest, p.w * 0.8, 23.0, Weight::Regular));
        }
        let tw = lines.iter().map(|line| p.measure(line, 23.0, Weight::Regular)).fold(0.0, f32::max);
        let (w, h) = (tw + 48.0, 20.0 + lines.len().max(1) as f32 * 30.0);
        let x = p.w / 2.0 - w / 2.0;
        let ty = y - h + (1.0 - fade_in) * 14.0;
        let bg = if pal.dark { rgb(0x3a404c) } else { rgb(0x262a32) };
        let radius = 25.0;
        p.shadow(x, ty, w, h, radius, 10.0, a * 0.8);
        p.rect(x, ty, w, h, radius, alpha(bg, a * 0.97));
        for (index, line) in lines.iter().enumerate() {
            p.text_center(line, p.w / 2.0, ty + 25.0 + index as f32 * 30.0, 23.0, Weight::Regular, alpha(rgb(0xf3f5f8), a));
        }
        y -= h + 12.0;
    }
}

/// A menu of choices, such as the power options. Two-pass batched so all
/// backgrounds, focus ring, and icons stay in one `ShapeAtlas` batch before text.
pub fn dialog(p: &mut Painter, app: &App) {
    let Some(d) = &app.dialog else { return };
    let pal = p.colors();
    let t = ease_out(((app.time - d.opened) as f32) / 0.18);
    p.rect(0.0, 0.0, p.w, p.h, 0.0, alpha(pal.scrim, t));

    let w = 600.0f32.min(p.w - 64.0);
    let pad = if p.h < 540.0 { 26.0 } else { 36.0 };
    let title_sz = if p.h < 540.0 { 25.0 } else { 28.0 };
    let title_stride = if p.h < 540.0 { 34.0 } else { 38.0 };
    let mut title_lines = p.wrap(&d.title, w - pad * 2.0, title_sz, Weight::Display);
    let max_title_lines = if p.h < 540.0 { 4 } else { 6 };
    if title_lines.len() > max_title_lines {
        let rest = title_lines[max_title_lines - 1..].join(" ");
        title_lines.truncate(max_title_lines - 1);
        title_lines.push(p.fit(&rest, w - pad * 2.0, title_sz, Weight::Display));
    }
    let head_h = title_lines.len() as f32 * title_stride;
    let row_h = if p.h < 540.0 && title_lines.len() >= 3 { 56.0 } else { 64.0 };
    let avail_h = (p.h - chrome::BOTTOM_H - 24.0).max(200.0);
    let visible = (((avail_h - pad * 1.6 - head_h - 16.0) / row_h).floor() as usize)
        .clamp(1, d.buttons.len().max(1));
    let first = d.focus.saturating_sub(visible / 2).min(d.buttons.len().saturating_sub(visible));
    let buttons_h = visible as f32 * row_h + 16.0;
    let h = pad + head_h + pad * 0.6 + buttons_h;
    let x = p.w / 2.0 - w / 2.0;
    let y = ((p.h - chrome::BOTTOM_H) / 2.0 - h / 2.0).max(12.0) + (1.0 - t) * 24.0;

    // Pass 1: panel shadow, surface, divider, focused row, and all row icons (all ShapeAtlas).
    p.shadow_under_opaque(x, y, w, h, 22.0, 24.0, t, t >= 0.99);
    p.rect(x, y, w, h, 22.0, alpha(pal.surface, t.max(0.01)));
    let by = y + h - buttons_h;
    p.rect(x, by, w, 1.5, 0.0, alpha(pal.outline, 0.9));

    for (i, (_, action)) in d.buttons.iter().enumerate().skip(first).take(visible) {
        let ry = by + 8.0 + (i - first) as f32 * row_h;
        let focused = i == d.focus;
        let bh = row_h - 8.0;
        if focused {
            p.rect(x + 12.0, ry + 4.0, w - 24.0, bh, 12.0, pal.surface_variant);
            if matches!(action, DialogAction::SetUsbHost { .. }) {
                let progress = app.dialog_hold_progress();
                if progress > 0.0 {
                    let fill_w = ((w - 24.0) * progress).clamp(16.0, w - 24.0);
                    p.rect(x + 12.0, ry + 4.0, fill_w, bh, 12.0, alpha(pal.primary, 0.30));
                }
            }
            super::glyphs::tight_ring(p, x + 12.0, ry + 4.0, w - 24.0, bh, 12.0, 0.0);
        }
        let danger = is_danger_action(action);
        let ic = if danger { pal.error } else { pal.on_surface_variant };
        let (icon_x, cy) = (x + pad + 6.0, ry + row_h * 0.5);
        match action {
            DialogAction::Power(PowerAction::Sleep) => {
                icons::moon(p, icon_x, cy, 26.0, ic, if focused { pal.surface_variant } else { pal.surface })
            }
            DialogAction::Power(PowerAction::Reboot) => icons::restart(p, icon_x, cy, 26.0, ic),
            DialogAction::Power(PowerAction::PowerOff) | DialogAction::SetUsbHost { .. } => {
                icons::power(p, icon_x, cy, 26.0, ic)
            }
            DialogAction::InstallUpdate
            | DialogAction::SiteRegion(_)
            | DialogAction::SiteMirror(_)
            | DialogAction::StoreLink(_)
            | DialogAction::StoreInstall { .. }
            | DialogAction::ConfirmInstall(_)
            | DialogAction::WifiIp(_)
            | DialogAction::BtConnect(_)
            | DialogAction::BtConfigureRemote(_)
            | DialogAction::AssetScanNow
            | DialogAction::AssetScanRoot { .. }
            | DialogAction::AssetOpenDetails(_)
            | DialogAction::AssetOpenStore(_)
            | DialogAction::AssetDownload { .. }
            | DialogAction::AssetBrowse { .. }
            | DialogAction::AssetEnterPath { .. }
            | DialogAction::AssetImportPrompt { .. } => icons::chevron(p, icon_x, cy, 26.0, true, ic),
            DialogAction::ProfileSwitch(_) | DialogAction::ConfirmStorageMigrateV2 => {
                icons::restart(p, icon_x, cy, 26.0, ic)
            }
            DialogAction::PrinterTestPage(_) => {
                icons::printer(p, icon_x, cy, 26.0, ic, if focused { pal.surface_variant } else { pal.surface })
            }
            DialogAction::PrinterDefault(_) | DialogAction::AssetBindPath { .. } => {
                icons::check(p, icon_x, cy, 26.0, ic)
            }
            DialogAction::PrinterRemoveAsk(_)
            | DialogAction::PrinterRemove(_)
            | DialogAction::PrintCancel(_)
            | DialogAction::RemoteDisconnect(_)
            | DialogAction::WifiForget(_)
            | DialogAction::WifiDisconnect
            | DialogAction::BtDisconnect(_)
            | DialogAction::BtForget(_)
            | DialogAction::ProfileDelete(_)
            | DialogAction::ClearShared(_)
            | DialogAction::RuntimeCleanUnused
            | DialogAction::StoreRemove { .. }
            | DialogAction::StoreRemoveWithShared { .. }
            | DialogAction::AssetUninstall { .. }
            | DialogAction::AssetUnbind { .. }
            | DialogAction::AssetRemoveVolume(_)
            | DialogAction::AssetIgnoreVolume(_)
            | DialogAction::ConfirmDecline(_)
            | DialogAction::Close => icons::cross_circle(p, icon_x, cy, 26.0, ic),
        }
    }

    // Pass 2: title text and button labels (grouped by font weight).
    let mut ty = y + pad;
    for line in &title_lines {
        p.text(line, x + pad, ty, title_sz, Weight::Display, pal.on_surface);
        ty += title_stride;
    }
    for (i, (label, action)) in d.buttons.iter().enumerate().skip(first).take(visible) {
        let ry = by + 8.0 + (i - first) as f32 * row_h;
        let focused = i == d.focus;
        let c = if is_danger_action(action) { pal.error } else { pal.on_surface };
        let weight = if focused { Weight::Bold } else { Weight::Regular };
        let hold_active = focused
            && matches!(action, DialogAction::SetUsbHost { .. })
            && app.dialog_hold.elapsed > 0.0;
        let right_reserve = if hold_active { 112.0 } else { 0.0 };
        let label = p.fit(label, w - pad * 2.0 - 34.0 - right_reserve, 24.0, weight);
        p.text_mid(&label, x + pad + 34.0, ry + row_h * 0.5, 24.0, weight, c);
        if hold_active {
            let secs = app.dialog_hold.elapsed.min(USB_HOST_HOLD_SECONDS);
            let badge = format!("{secs:.1}/{USB_HOST_HOLD_SECONDS:.0}s");
            p.text_right(&badge, x + w - pad, ry + row_h * 0.5, 21.0, Weight::Bold, pal.primary);
        }
    }

    // The page's hints would show through the scrim under these.
    p.rect(0.0, p.h - chrome::BOTTOM_H, p.w, chrome::BOTTOM_H, 0.0, pal.background_bottom);
    p.rect(0.0, p.h - chrome::BOTTOM_H, p.w, chrome::BOTTOM_H, 0.0, alpha(pal.scrim, t));
    if matches!(d.buttons.first(), Some((_, DialogAction::SiteRegion(None)))) {
        chrome::hints(p, app, &[("L/R", app.t(T::SiteRegionJump)), ("B", app.t(T::Back)), ("A", app.t(T::Ok))]);
    } else if d.buttons.iter().any(|(_, action)| matches!(action, DialogAction::ConfirmDecline(_))) {
        // An app's install request: B is its Cancel.
        chrome::hints(p, app, &[("B", app.t(T::Cancel)), ("A", app.t(T::Ok))]);
    } else if matches!(d.buttons.get(d.focus), Some((_, DialogAction::SetUsbHost { .. }))) {
        chrome::hints(p, app, &[("B", app.t(T::Cancel)), ("A", app.t(T::UsbHostHoldHint))]);
    } else {
        chrome::hints(p, app, &[("B", app.t(T::Back)), ("A", app.t(T::Ok))]);
    }
}

fn is_danger_action(action: &DialogAction) -> bool {
    matches!(
        action,
        DialogAction::WifiForget(_)
            | DialogAction::WifiDisconnect
            | DialogAction::BtDisconnect(_)
            | DialogAction::BtForget(_)
            | DialogAction::ProfileDelete(_)
            | DialogAction::ClearShared(_)
            | DialogAction::RuntimeCleanUnused
            | DialogAction::StoreRemove { .. }
            | DialogAction::StoreRemoveWithShared { .. }
            | DialogAction::AssetUninstall { .. }
            | DialogAction::AssetUnbind { unpacked: true, .. }
            | DialogAction::AssetRemoveVolume(_)
            | DialogAction::PrinterRemoveAsk(_)
            | DialogAction::PrinterRemove(_)
            | DialogAction::PrintCancel(_)
            | DialogAction::RemoteDisconnect(_)
    )
}

struct KbLayout {
    compact: bool,
    side_pad: f32,
    key_h: f32,
    gap: f32,
    title_size: f32,
    title_stride: f32,
    title: Vec<String>,
    field_h: f32,
    panel_h: f32,
    top: f32,
    title_y0: f32,
    fy: f32,
    grid_top: f32,
    hint_y: f32,
}

fn keyboard_layout(p: &mut Painter, kb: &crate::keyboard::Keyboard) -> KbLayout {
    let compact = p.h <= 520.0;
    let side_pad = if compact { 32.0 } else { 60.0 };
    let avail_w = (p.w - side_pad * 2.0).max(200.0);
    let mut title_size = if compact { 21.0 } else { 24.0 };
    let title_stride = if compact { 24.0 } else { 28.0 };
    let mut title = vec![kb.title.clone()];
    if p.measure(&kb.title, title_size, Weight::Display) > avail_w {
        title_size = if compact { 19.0 } else { 21.0 };
        title = p.wrap(&kb.title, avail_w, title_size, Weight::Display);
        if title.len() > 2 {
            let rest = title[1..].join(" ");
            title.truncate(1);
            title.push(p.fit(&rest, avail_w, title_size, Weight::Display));
        }
    }
    let (key_h, gap, field_h, top_pad, head_to_field, panel_h, top, hint_y) =
        keyboard_panel_metrics(p.h, kb.rows().len(), title.len(), title_stride);
    let title_y0 = top + top_pad;
    let fy = top + head_to_field;
    let grid_top = fy + field_h + if compact { 12.0 } else { 18.0 };
    KbLayout {
        compact,
        side_pad,
        key_h,
        gap,
        title_size,
        title_stride,
        title,
        field_h,
        panel_h,
        top,
        title_y0,
        fy,
        grid_top,
        hint_y,
    }
}

fn keyboard_panel_metrics(
    screen_h: f32,
    rows_n: usize,
    title_lines: usize,
    title_stride: f32,
) -> (f32, f32, f32, f32, f32, f32, f32, f32) {
    let compact = screen_h <= 520.0;
    let rows_f = rows_n as f32;
    let extra = (title_lines.saturating_sub(1) as f32) * title_stride;
    let (key_h, gap, field_h, top_pad, field_top_gap, grid_gap, bot_h) = if compact {
        let kh = if rows_n >= 5 { 42.0 } else { 46.0 };
        (kh, 6.0, 44.0, 24.0, 20.0, 12.0, 40.0)
    } else {
        (54.0, 8.0, 54.0, 38.0, 26.0, 18.0, 62.0)
    };
    let head_to_field = top_pad + extra + field_top_gap;
    let panel_h = (head_to_field + field_h + grid_gap + rows_f * (key_h + gap) + bot_h)
        .min((screen_h - 20.0).max(320.0));
    let top = (screen_h - panel_h).max(12.0);
    let hint_y = screen_h - if compact { 20.0 } else { 32.0 };
    (key_h, gap, field_h, top_pad, head_to_field, panel_h, top, hint_y)
}

/// Computes the top Y coordinate of the opaque lower keyboard panel so the
/// caller can clip the underlying page to `[0, top]` and avoid occluded overdraw.
pub fn keyboard_opaque_top(p: &mut Painter, app: &App) -> Option<f32> {
    let kb = app.keyboard.as_ref()?;
    let lay = keyboard_layout(p, kb);
    // Leave 26 lu for the top rounded corners of the keyboard panel.
    Some((lay.top + 26.0).clamp(0.0, p.h))
}

/// Two-pass batched on-screen keyboard: all key tiles and vector icons batch in
/// `ShapeAtlas` first, followed by single-char keys (zero `String` allocations via
/// `char::encode_utf8`) and then word keys, cutting ~90 draw calls down to ≤ 3.
pub fn keyboard(p: &mut Painter, app: &App) {
    let Some(kb) = &app.keyboard else { return };
    let pal = p.colors();
    let rows = kb.rows();
    let lay = keyboard_layout(p, kb);
    let (key_h, gap) = (lay.key_h, lay.gap);
    let unit = ((p.w - lay.side_pad * 2.0 + gap) / COLUMNS - gap).min(76.0);
    let top = lay.top;
    let (fx, fw, fy) = (lay.side_pad, p.w - lay.side_pad * 2.0, lay.fy);
    let grid_top = lay.grid_top;

    // Pass 1: scrim (upper exposed strip only + corner band), opaque panel,
    // input field box, ALL 45 key backgrounds, and vector key icons (all ShapeAtlas).
    p.rect(0.0, 0.0, p.w, (top + 26.0).min(p.h), 0.0, pal.scrim);
    p.rect(0.0, top, p.w, lay.panel_h + 30.0, 26.0, pal.surface);
    p.rect(fx, fy, fw, lay.field_h, 12.0, pal.surface_variant);

    let key_fg = |focused: bool, key: Key| {
        if focused || matches!(key, Key::Done) {
            pal.on_primary
        } else {
            pal.on_surface
        }
    };

    for (r, &row) in rows.iter().enumerate() {
        let ky = grid_top + r as f32 * (key_h + gap);
        for (c, &key) in row.iter().enumerate() {
            let center = p.w / 2.0 + key_center(row, c) * (unit + gap);
            let kw = key.width() * (unit + gap) - gap;
            let focused = r == kb.row && c == kb.col;
            let special = !matches!(key, Key::Char(_) | Key::Space);
            let bg = if focused {
                p.focus_color()
            } else if matches!(key, Key::Done) {
                alpha(pal.primary, 0.85)
            } else if special {
                pal.surface_variant
            } else if pal.dark {
                alpha(rgb(0xffffff), 0.08)
            } else {
                rgb(0xe9ecf1)
            };
            p.rect(center - kw / 2.0, ky, kw, key_h, 12.0, bg);
        }
    }

    // Vector icons stay right in the same ShapeAtlas batch as the key backgrounds.
    for (r, &row) in rows.iter().enumerate() {
        let ky = grid_top + r as f32 * (key_h + gap);
        let cy = ky + key_h / 2.0;
        for (c, &key) in row.iter().enumerate() {
            if !matches!(key, Key::Backspace | Key::Shift) {
                continue;
            }
            let center = p.w / 2.0 + key_center(row, c) * (unit + gap);
            let fg = key_fg(r == kb.row && c == kb.col, key);
            match key {
                Key::Backspace => icons::backspace(p, center, cy, 30.0, fg),
                Key::Shift => icons::shift(p, center, cy, 26.0, kb.shift, if kb.shift { pal.primary } else { fg }),
                _ => {}
            }
        }
    }

    // Pass 2a: single-character key faces (28 Regular, zero String allocation).
    let mut utf8_buf = [0u8; 4];
    for (r, &row) in rows.iter().enumerate() {
        let ky = grid_top + r as f32 * (key_h + gap);
        let cy = ky + key_h / 2.0;
        for (c, &key) in row.iter().enumerate() {
            if let Key::Char(ch) = key {
                let center = p.w / 2.0 + key_center(row, c) * (unit + gap);
                let fg = key_fg(r == kb.row && c == kb.col, key);
                p.text_center(ch.encode_utf8(&mut utf8_buf), center, cy, 28.0, Weight::Regular, fg);
            }
        }
    }

    // Pass 2b: word keys (Space / Symbols / Done).
    for (r, &row) in rows.iter().enumerate() {
        let ky = grid_top + r as f32 * (key_h + gap);
        let cy = ky + key_h / 2.0;
        for (c, &key) in row.iter().enumerate() {
            if !matches!(key, Key::Space | Key::Symbols | Key::Done) {
                continue;
            }
            let center = p.w / 2.0 + key_center(row, c) * (unit + gap);
            let fg = key_fg(r == kb.row && c == kb.col, key);
            match key {
                Key::Space => {
                    p.text_center(app.t(T::KbSpace), center, cy, 22.0, Weight::Regular, fg);
                }
                Key::Symbols => {
                    p.text_center(if kb.symbols { "ABC" } else { "#+=" }, center, cy, 22.0, Weight::Bold, fg);
                }
                Key::Done => {
                    p.text_center(app.t(T::KbDone), center, cy, 23.0, Weight::Bold, fg);
                }
                _ => {}
            }
        }
    }

    // Title, clipped/scrolling input field text, blinking cursor, and hide toggle.
    for (index, line) in lay.title.iter().enumerate() {
        p.text_mid(line, fx, lay.title_y0 + index as f32 * lay.title_stride, lay.title_size, Weight::Display, pal.on_surface);
    }
    if kb.invalid_ipv4 {
        let title_w = p.measure(&kb.title, lay.title_size, Weight::Display);
        let error = p.fit(app.t(T::WifiIpBadInput), (fw - title_w - 16.0).max(0.0), 19.0, Weight::Bold);
        p.text_right(&error, fx + fw, lay.title_y0, 19.0, Weight::Bold, pal.error);
    }
    let field_cy = fy + lay.field_h * 0.5;
    let toggle_reserve = if kb.hideable() || kb.is_ipv4() {
        let toggle = app.t(if kb.is_ipv4() { T::WifiIpClear } else if kb.masked { T::KbShow } else { T::KbHide });
        let toggle_w = p.measure(toggle, 20.0, Weight::Regular);
        p.text_right(toggle, fx + fw - 16.0, field_cy, 20.0, Weight::Regular, pal.on_surface_variant);
        icons::button_glyph(p, "X", fx + fw - 34.0 - toggle_w, field_cy, 10.5, pal.on_surface_variant, pal.surface_variant);
        toggle_w + 54.0
    } else {
        16.0
    };
    let text_x = fx + 16.0;
    let text_room = (fw - 16.0 - toggle_reserve).max(40.0);
    let text_sz = if lay.compact { 23.0 } else { 26.0 };
    let shown = if kb.masked { "•".repeat(kb.text.chars().count()) } else { kb.text.clone() };
    let full_tw = p.measure(&shown, text_sz, Weight::Regular);
    let scroll_x = (full_tw + 6.0 - text_room).max(0.0);
    p.push_clip(rayui::geom::Rect::new(text_x, fy + 2.0, text_room, (lay.field_h - 4.0).max(1.0)));
    let tw = p.text_mid(&shown, text_x - scroll_x, field_cy, text_sz, Weight::Regular, pal.on_surface);
    if (app.time * 2.0) as i64 % 2 == 0 {
        let cur_h = (lay.field_h - 18.0).max(20.0);
        p.rect(text_x - scroll_x + tw + 2.0, field_cy - cur_h * 0.5, 2.5, cur_h, 1.0, pal.primary);
    }
    p.pop_clip();

    // Keyboard hints (drawn right-aligned first so ATVV voice strip on the left never collides).
    let hy = lay.hint_y;
    let hint_sz = if lay.compact { 18.0 } else { 21.0 };
    let hint_r = if lay.compact { 10.0 } else { 11.5 };
    let hint_step = if lay.compact { 42.0 } else { 54.0 };
    let mut x = p.w - lay.side_pad;
    let select = T::KbSelectOrHold.fmt(app.lang(), &[&crate::keyboard::DONE_HOLD_SECONDS.to_string()]);
    let y_key = app.t(if kb.is_ipv4() { T::WifiIpDot } else { T::KbSpace });
    for (g, label) in [("Y", y_key), ("B", app.t(T::Delete)), ("A", select.as_str())].iter().rev() {
        let g = chrome::glyph(app, g);
        x -= p.measure(label, hint_sz, Weight::Regular);
        p.text_mid(label, x, hy, hint_sz, Weight::Regular, pal.on_surface_variant);
        icons::button_glyph(p, g, x - hint_r - 7.0, hy, hint_r, pal.on_surface_variant, pal.surface);
        x -= hint_step;
    }
    let hints_left = x + hint_step - hint_r * 2.0 - 12.0;

    // Keyboard ATVV wireless mic voice strip (bottom-left, strictly fitted before hints).
    if matches!(&app.bt_voice, BtVoiceUi::Recording { .. } | BtVoiceUi::Transcribing) || app.bt_has_atvv_mic() {
        let vx = lay.side_pad;
        let voice_room = (hints_left - vx - 12.0).max(0.0);
        if voice_room >= 64.0 {
            let voice_sz = if lay.compact { 17.0 } else { 19.0 };
            match &app.bt_voice {
                BtVoiceUi::Recording { level } => {
                    for b in 0..5 {
                        let phase = ((app.time as f32 * 9.0 + b as f32 * 1.1).sin().abs() * 0.6 + 0.4) * (0.35 + level * 0.65);
                        let bh = (6.0 + phase * 14.0).min(20.0);
                        p.rect(vx + b as f32 * 6.0, hy - bh / 2.0, 3.5, bh, 1.8, pal.primary);
                    }
                    let lbl = p.fit(app.t(T::KbVoiceRecording), (voice_room - 36.0).max(20.0), voice_sz, Weight::Bold);
                    p.text_mid(&lbl, vx + 36.0, hy, voice_sz, Weight::Bold, pal.primary);
                }
                BtVoiceUi::Transcribing => {
                    icons::spinner(p, vx + 8.0, hy, 7.5, 2.0, pal.primary);
                    let lbl = p.fit(app.t(T::KbVoiceTranscribing), (voice_room - 24.0).max(20.0), voice_sz, Weight::Bold);
                    p.text_mid(&lbl, vx + 24.0, hy, voice_sz, Weight::Bold, pal.primary);
                }
                BtVoiceUi::Idle => {
                    p.circle(vx + 6.0, hy, 4.5, pal.success);
                    let lbl = p.fit(app.t(T::KbVoiceHold), (voice_room - 18.0).max(20.0), voice_sz, Weight::Regular);
                    p.text_mid(&lbl, vx + 18.0, hy, voice_sz, Weight::Regular, pal.on_surface_variant);
                }
            }
        }
    }
}

/// 4-digit D-pad PIN prompt for AirPlay 2 screen pairing.
pub fn cast_pin(p: &mut Painter, app: &App) {
    let Some(pin) = &app.cast_pin else { return };
    let pal = p.colors();
    let t = ease_out(((app.time - pin.opened) as f32) / 0.18);
    p.rect(0.0, 0.0, p.w, p.h, 0.0, alpha(pal.scrim, t));

    let w = 560.0f32.min(p.w - 80.0);
    let h = 336.0;
    let x = p.w / 2.0 - w / 2.0;
    let y = (p.h - chrome::BOTTOM_H) / 2.0 - h / 2.0 + (1.0 - t) * 24.0;

    p.shadow_under_opaque(x, y, w, h, 22.0, 24.0, t, t >= 0.99);
    p.rect(x, y, w, h, 22.0, alpha(pal.surface, t.max(0.01)));

    let cx = x + w / 2.0;
    let box_w = 78.0;
    let box_h = 96.0;
    let gap = 20.0;
    let total_w = box_w * 4.0 + gap * 3.0;
    let start_x = cx - total_w / 2.0;
    let box_y = y + 132.0;

    // Pass 1: digit boxes, focus ring, and directional chevrons (ShapeAtlas).
    for i in 0..4 {
        let bx = start_x + i as f32 * (box_w + gap);
        let focused = !pin.submitting && i == pin.cursor;
        let bg = if focused { pal.surface_variant } else { alpha(pal.outline, 0.35) };
        p.rect(bx, box_y, box_w, box_h, 16.0, bg);
        if focused {
            focus_ring(p, bx, box_y, box_w, box_h, 16.0, -3.0);
            let arrow_c = pal.primary;
            let acx = bx + box_w / 2.0;
            p.line(acx - 7.0, box_y - 10.0, acx, box_y - 17.0, 2.5, arrow_c);
            p.line(acx, box_y - 17.0, acx + 7.0, box_y - 10.0, 2.5, arrow_c);
            p.line(acx - 7.0, box_y + box_h + 10.0, acx, box_y + box_h + 17.0, 2.5, arrow_c);
            p.line(acx, box_y + box_h + 17.0, acx + 7.0, box_y + box_h + 10.0, 2.5, arrow_c);
        }
    }

    // Pass 2: title, subtitle, and digits.
    p.text_center(app.t(T::CastPinTitle), cx, y + 48.0, 28.0, Weight::Display, pal.on_surface);
    let subtitle = T::CastPinBody.fmt(app.lang(), &[&pin.device_name]);
    let subtitle = p.fit(&subtitle, w - 64.0, 21.0, Weight::Regular);
    p.text_center(&subtitle, cx, y + 86.0, 21.0, Weight::Regular, pal.on_surface_variant);
    let mut digit_buf = [0u8; 1];
    for i in 0..4 {
        let bx = start_x + i as f32 * (box_w + gap);
        let focused = !pin.submitting && i == pin.cursor;
        digit_buf[0] = b'0' + (pin.digits[i] % 10);
        let digit = std::str::from_utf8(&digit_buf).unwrap_or("0");
        let fg = if focused { pal.primary } else { pal.on_surface };
        p.text_center(digit, bx + box_w / 2.0, box_y + box_h / 2.0, 42.0, Weight::Display, fg);
    }

    let footer_y = box_y + box_h + 52.0;
    if pin.submitting {
        let label = app.t(T::CastPinSubmitting);
        let tw = p.measure(label, 22.0, Weight::Regular);
        icons::spinner(p, cx - tw / 2.0 - 18.0, footer_y, 10.0, 2.5, pal.primary);
        p.text_mid(label, cx - tw / 2.0, footer_y, 22.0, Weight::Regular, pal.on_surface_variant);
    } else if let Some(err) = &pin.error {
        let msg = p.fit(err, w - 64.0, 21.0, Weight::Bold);
        p.text_center(&msg, cx, footer_y, 21.0, Weight::Bold, pal.error);
    }

    // Bottom hints
    p.rect(0.0, p.h - chrome::BOTTOM_H, p.w, chrome::BOTTOM_H, 0.0, pal.background_bottom);
    p.rect(0.0, p.h - chrome::BOTTOM_H, p.w, chrome::BOTTOM_H, 0.0, alpha(pal.scrim, t));
    chrome::hints(
        p,
        app,
        &[
            ("↑↓", app.t(T::CastPinDigitHint)),
            ("←→", app.t(T::CastPinMoveHint)),
            ("B", app.t(T::Cancel)),
            ("A", app.t(T::Ok)),
        ],
    );
}

/// 6-digit DisplayOnly Passkey prompt for MITM BLE keyboard pairing (`DisplayPasskey`).
pub fn bt_passkey(p: &mut Painter, app: &App) {
    let Some(pk) = &app.bt_passkey else { return };
    let pal = p.colors();
    let t = ease_out(((app.time - pk.opened) as f32) / 0.18);
    p.rect(0.0, 0.0, p.w, p.h, 0.0, alpha(pal.scrim, t));

    let digits: Vec<char> = pk.passkey.chars().take(8).collect();
    let n = digits.len().max(6);
    let box_w = 56.0;
    let box_h = 78.0;
    let gap = 12.0;
    let total_w = box_w * n as f32 + gap * (n - 1) as f32;
    let w = (total_w + 88.0).max(520.0).min(p.w - 60.0);
    let h = 310.0;
    let x = p.w / 2.0 - w / 2.0;
    let y = (p.h - chrome::BOTTOM_H) / 2.0 - h / 2.0 + (1.0 - t) * 24.0;
    let cx = x + w / 2.0;
    let start_x = cx - total_w / 2.0;
    let box_y = y + 124.0;

    p.shadow_under_opaque(x, y, w, h, 22.0, 24.0, t, t >= 0.99);
    p.rect(x, y, w, h, 22.0, alpha(pal.surface, t.max(0.01)));

    for i in 0..n {
        let bx = start_x + i as f32 * (box_w + gap);
        let typed = (i as u16) < pk.entered;
        let bg = if typed { alpha(pal.primary, 0.22) } else { pal.surface_variant };
        p.rect(bx, box_y, box_w, box_h, 14.0, bg);
        if typed {
            focus_ring(p, bx, box_y, box_w, box_h, 14.0, -2.0);
        }
    }

    p.text_center(app.t(T::BtPasskeyTitle), cx, y + 46.0, 26.0, Weight::Display, pal.on_surface);
    let body = T::BtPasskeyBody.fmt(app.lang(), &[&pk.device_name]);
    let body = p.fit(&body, w - 56.0, 20.0, Weight::Regular);
    p.text_center(&body, cx, y + 84.0, 20.0, Weight::Regular, pal.on_surface_variant);

    let mut utf8 = [0u8; 4];
    for (i, ch) in digits.iter().enumerate() {
        let bx = start_x + i as f32 * (box_w + gap);
        let typed = (i as u16) < pk.entered;
        let s = ch.encode_utf8(&mut utf8);
        p.text_center(
            s,
            bx + box_w / 2.0,
            box_y + box_h / 2.0,
            38.0,
            Weight::Display,
            if typed { pal.primary } else { pal.on_surface },
        );
    }

    let fy = box_y + box_h + 44.0;
    let progress = if pk.entered > 0 {
        format!("{} {}/{}", app.t(T::BtPasskeyWaiting), pk.entered, digits.len())
    } else {
        app.t(T::BtPasskeyWaiting).to_string()
    };
    let pw = p.measure(&progress, 20.0, Weight::Regular);
    icons::spinner(p, cx - pw / 2.0 - 16.0, fy, 9.0, 2.2, pal.primary);
    p.text_mid(&progress, cx - pw / 2.0, fy, 20.0, Weight::Regular, pal.on_surface_variant);

    p.rect(0.0, p.h - chrome::BOTTOM_H, p.w, chrome::BOTTOM_H, 0.0, pal.background_bottom);
    p.rect(0.0, p.h - chrome::BOTTOM_H, p.w, chrome::BOTTOM_H, 0.0, alpha(pal.scrim, t));
    chrome::hints(p, app, &[("B", app.t(T::Cancel))]);
}

/// 30s guided remote discovery modal (`+ 配对蓝牙电视遥控器`).
pub fn bt_guided(p: &mut Painter, app: &App) {
    let Some(g) = &app.bt_guided else { return };
    let pal = p.colors();
    let t = ease_out(((app.time - g.opened) as f32) / 0.18);
    p.rect(0.0, 0.0, p.w, p.h, 0.0, alpha(pal.scrim, t));

    let w = 600.0f32.min(p.w - 60.0);
    let h = 424.0f32.min(p.h - chrome::BOTTOM_H - 28.0);
    let x = p.w / 2.0 - w / 2.0;
    let y = (p.h - chrome::BOTTOM_H) / 2.0 - h / 2.0 + (1.0 - t) * 24.0;
    let cx = x + w / 2.0;

    p.shadow_under_opaque(x, y, w, h, 22.0, 24.0, t, t >= 0.99);
    p.rect(x, y, w, h, 22.0, alpha(pal.surface, t.max(0.01)));

    let hint_lines = p.wrap(app.t(T::BtGuidedHint), w - 64.0, 20.0, Weight::Regular);
    let extra_hint = hint_lines.len().saturating_sub(1).min(1);
    let list_top = y + 102.0 + extra_hint as f32 * 24.0;
    let row_h = 52.0;
    const MAX_ROWS: usize = 4;
    let total = g.devices.len();
    let start = if total <= MAX_ROWS {
        0
    } else {
        g.focus.saturating_sub(MAX_ROWS - 1).min(total - MAX_ROWS)
    };
    let end = (start + MAX_ROWS).min(total);

    if g.devices.is_empty() && g.scanning {
        p.rect(x + 28.0, list_top, w - 56.0, 96.0, 14.0, pal.surface_variant);
    } else if g.devices.is_empty() {
        let focused = true;
        p.rect(x + 28.0, list_top, w - 56.0, row_h, 14.0, pal.surface_variant);
        if focused {
            focus_ring(p, x + 28.0, list_top, w - 56.0, row_h, 14.0, -2.0);
        }
    } else {
        for (row_idx, i) in (start..end).enumerate() {
            let ry = list_top + row_idx as f32 * (row_h + 8.0);
            let focused = i == g.focus;
            let bg = if focused { pal.surface_variant } else { alpha(pal.outline, 0.2) };
            p.rect(x + 28.0, ry, w - 56.0, row_h, 14.0, bg);
            if focused {
                focus_ring(p, x + 28.0, ry, w - 56.0, row_h, 14.0, -2.0);
            }
            super::settings::bt_device_icon(
                p,
                g.devices[i].kind,
                x + 56.0,
                ry + row_h / 2.0,
                22.0,
                pal.on_surface,
                bg,
            );
        }
    }

    p.text_center(app.t(T::BtGuidedTitle), cx, y + 42.0, 26.0, Weight::Display, pal.on_surface);
    for (idx, line) in hint_lines.iter().take(2).enumerate() {
        p.text_center(line, cx, y + 78.0 + idx as f32 * 24.0, 20.0, Weight::Regular, pal.on_surface_variant);
    }

    if g.devices.is_empty() && g.scanning {
        let label = app.t(T::BtGuidedScanning);
        let tw = p.measure(label, 21.0, Weight::Regular);
        let total_w = 20.0 + 10.0 + tw;
        let sx = cx - total_w * 0.5;
        icons::spinner(p, sx + 10.0, list_top + 48.0, 10.0, 2.4, pal.primary);
        p.text_mid(label, sx + 30.0, list_top + 48.0, 21.0, Weight::Regular, pal.on_surface_variant);
    } else if g.devices.is_empty() {
        p.text_center(
            app.t(T::BtGuidedScanAgain),
            cx,
            list_top + row_h / 2.0,
            22.0,
            Weight::Bold,
            pal.primary,
        );
        p.text_center(
            app.t(T::BtGuidedNone),
            cx,
            list_top + row_h + 36.0,
            19.0,
            Weight::Regular,
            pal.on_surface_variant,
        );
    } else {
        for (row_idx, i) in (start..end).enumerate() {
            let dev = &g.devices[i];
            let ry = list_top + row_idx as f32 * (row_h + 8.0);
            let cy = ry + row_h / 2.0;
            let badge = if g.busy.as_deref() == Some(dev.address.as_str()) {
                app.t(T::WifiConnecting).to_string()
            } else if dev.has_voice_mic {
                format!("{} · {}", app.t(T::BtKindRemote), app.t(T::BtMicOnline))
            } else {
                app.t(match dev.kind {
                    crate::system::DeviceKind::Remote => T::BtKindRemote,
                    crate::system::DeviceKind::Keyboard => T::BtKindKeyboard,
                    crate::system::DeviceKind::Gamepad => T::BtKindGamepad,
                    crate::system::DeviceKind::Mouse => T::BtKindMouse,
                    _ => T::BtKindUnknown,
                })
                .to_string()
            };
            let bw = p.measure(&badge, 19.0, Weight::Regular);
            p.text_right(&badge, x + w - 44.0, cy, 19.0, Weight::Regular, pal.primary);
            let name = p.fit(&dev.name, (w - 130.0 - bw).max(80.0), 22.0, Weight::Bold);
            p.text_mid(&name, x + 82.0, cy, 22.0, Weight::Bold, pal.on_surface);
        }
        if g.scanning {
            let cy = y + h - 22.0;
            icons::spinner(p, cx - 96.0, cy, 7.0, 2.0, pal.primary);
            p.text_mid(app.t(T::BtScanning), cx - 80.0, cy, 18.0, Weight::Regular, pal.on_surface_variant);
        }
    }

    p.rect(0.0, p.h - chrome::BOTTOM_H, p.w, chrome::BOTTOM_H, 0.0, pal.background_bottom);
    p.rect(0.0, p.h - chrome::BOTTOM_H, p.w, chrome::BOTTOM_H, 0.0, alpha(pal.scrim, t));
    chrome::hints(p, app, &[("B", app.t(T::Cancel)), ("A", app.t(T::BtPair))]);
}

/// Live key-learning capture modal (`bt-remote.sock` raw key + HID scan code).
pub fn bt_learn(p: &mut Painter, app: &App) {
    let Some(learn) = &app.bt_learn else { return };
    let pal = p.colors();
    let t = ease_out(((app.time - learn.opened) as f32) / 0.18);
    p.rect(0.0, 0.0, p.w, p.h, 0.0, alpha(pal.scrim, t));

    let w = 560.0f32.min(p.w - 60.0);
    let body_lines = p.wrap(app.t(T::BtLearnBody), w - 56.0, 19.0, Weight::Regular);
    let extra_h = (body_lines.len().saturating_sub(1).min(1) as f32) * 24.0;
    let h = 324.0 + extra_h;
    let x = p.w / 2.0 - w / 2.0;
    let y = (p.h - chrome::BOTTOM_H) / 2.0 - h / 2.0 + (1.0 - t) * 24.0;
    let cx = x + w / 2.0;

    p.shadow_under_opaque(x, y, w, h, 22.0, 24.0, t, t >= 0.99);
    p.rect(x, y, w, h, 22.0, alpha(pal.surface, t.max(0.01)));

    let cap_y = y + 116.0 + extra_h;
    let cap_h = 92.0;
    p.rect(x + 28.0, cap_y, w - 56.0, cap_h, 14.0, pal.surface_variant);

    let btn_y = y + 234.0 + extra_h;
    let btn_h = 52.0;
    let gap = 12.0;
    let btn_w = (w - 56.0 - gap * 2.0) / 3.0;
    for i in 0..3 {
        let bx = x + 28.0 + i as f32 * (btn_w + gap);
        let focused = i == learn.button;
        p.rect(bx, btn_y, btn_w, btn_h, 13.0, if focused { pal.surface_variant } else { alpha(pal.outline, 0.2) });
        if focused {
            focus_ring(p, bx, btn_y, btn_w, btn_h, 13.0, -2.0);
        }
    }

    let title = T::BtLearnTitle.fmt(app.lang(), &[&learn.slot_label]);
    let title = p.fit(&title, w - 48.0, 25.0, Weight::Display);
    p.text_center(&title, cx, y + 42.0, 25.0, Weight::Display, pal.on_surface);
    for (idx, line) in body_lines.iter().take(2).enumerate() {
        p.text_center(line, cx, y + 78.0 + idx as f32 * 24.0, 19.0, Weight::Regular, pal.on_surface_variant);
    }

    if let Some(cap) = &learn.captured {
        let detail = if let Some(ref scan) = cap.scan {
            format!("{} ({}) · scan 0x{scan}", cap.name, cap.code)
        } else {
            format!("{} ({})", cap.name, cap.code)
        };
        let detail = p.fit(&detail, w - 80.0, 23.0, Weight::Display);
        p.text_center(&detail, cx, cap_y + 34.0, 23.0, Weight::Display, pal.on_surface);
        let src = p.fit(&learn.device_name, w - 80.0, 18.0, Weight::Regular);
        p.text_center(&src, cx, cap_y + 66.0, 18.0, Weight::Regular, pal.success);
    } else {
        p.text_center(app.t(T::BtLearnWaiting), cx, cap_y + cap_h / 2.0, 21.0, Weight::Regular, pal.on_surface_variant);
    }

    let labels = [app.t(T::BtLearnSave), app.t(T::BtLearnClear), app.t(T::Cancel)];
    for (i, label) in labels.iter().enumerate() {
        let bx = x + 28.0 + i as f32 * (btn_w + gap);
        let fg = if i == 0 && learn.captured.is_none() {
            pal.faint
        } else if i == learn.button {
            pal.primary
        } else {
            pal.on_surface
        };
        p.text_center(label, bx + btn_w / 2.0, btn_y + btn_h / 2.0, 21.0, Weight::Bold, fg);
    }

    p.rect(0.0, p.h - chrome::BOTTOM_H, p.w, chrome::BOTTOM_H, 0.0, pal.background_bottom);
    p.rect(0.0, p.h - chrome::BOTTOM_H, p.w, chrome::BOTTOM_H, 0.0, alpha(pal.scrim, t));
    chrome::hints(p, app, &[("B", app.t(T::Cancel)), ("A", app.t(T::Ok))]);
}

#[cfg(test)]
mod tests {
    use super::keyboard_panel_metrics;

    #[test]
    fn keyboard_fits_all_supported_screen_heights_without_clipping() {
        for &(screen_h, rows_n, title_lines) in &[
            (480.0, 5, 1),
            (480.0, 5, 2),
            (480.0, 4, 2),
            (640.0, 5, 2),
            (720.0, 5, 2),
        ] {
            let compact = screen_h <= 520.0;
            let stride = if compact { 24.0 } else { 28.0 };
            let grid_gap = if compact { 12.0 } else { 18.0 };
            let (key_h, gap, field_h, _top_pad, head_to_field, panel_h, top, hint_y) =
                keyboard_panel_metrics(screen_h, rows_n, title_lines, stride);
            assert!(top >= 12.0, "top={top} clipped at screen_h={screen_h}");
            assert!(top + panel_h <= screen_h + 0.01, "panel overflowed bottom at screen_h={screen_h}");
            let grid_bottom = top + head_to_field + field_h + grid_gap + rows_n as f32 * (key_h + gap) - gap;
            assert!(
                grid_bottom + 10.0 <= hint_y,
                "keys ({grid_bottom}) collided with hints ({hint_y}) at screen_h={screen_h}"
            );
        }
    }
}
