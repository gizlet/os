//! Toasts, menus and the on-screen keyboard, drawn over the page.
//!
//! `keyboard()` and `dialog()` use two-pass submission (shapes/icons in Pass 1
//! while `ShapeAtlas` stays bound, then grouped text faces in Pass 2) to collapse
//! ~90 alternating draw calls down to ≤ 3 draw calls with zero per-key heap allocations.

use super::chrome::{self, BOTTOM_H};
use super::ease_out;
use super::glyphs::{tone, RED, SMALL, WHITE};
use super::home::focus_ring;
use super::ime;
use crate::app::{App, BtVoiceUi, DialogAction, Page, TOAST_SECONDS, USB_HOST_HOLD_SECONDS};
use crate::i18n::T;
use crate::keyboard::{key_center, Key, Keyboard, COLUMNS};
use crate::system::PowerAction;
use rayui::icons;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::{alpha, rgb};

const COMPAT_HUD_H: f32 = 84.0;
const COMPAT_HUD_MARGIN: f32 = 10.0;

fn compat_hud_at_top(app: &App) -> bool {
    app.page() == Page::DisplayTest
}

/// Persistent high-contrast banner rendered during interactive `gizlet test manual`
/// checks so item progress, required action, and pass/fail/skip/cancel bindings stay
/// visible even after transient toasts fade. On `Page::DisplayTest`, pressing `X`/`Y`
/// hides both the pattern HUD and this banner so every pixel can be inspected cleanly.
pub fn compat_manual_hud(p: &mut Painter, app: &App) {
    if !app.compat_hud_visible() {
        return;
    }
    let Some(hud) = app.compat_hud.as_ref() else {
        return;
    };
    let pal = p.colors();
    let card_w = 880.0_f32.min(p.w - 28.0).max(220.0);
    let card_h = COMPAT_HUD_H;
    let x = (p.w - card_w) * 0.5;
    let y = if compat_hud_at_top(app) {
        12.0
    } else {
        p.h - card_h - COMPAT_HUD_MARGIN
    };

    let accent = if hud.signal_seen {
        rgb(0x38d97c)
    } else {
        pal.primary
    };
    p.shadow(x, y, card_w, card_h, 14.0, 12.0, 0.72);
    p.rect(x, y, card_w, card_h, 14.0, alpha(rgb(0x0b0f16), 0.93));
    p.outline(x, y, card_w, card_h, 14.0, 1.8, alpha(accent, 0.85));
    // Left accent bar marks active manual check state (blue waiting / green signal seen).
    p.rect(x + 6.0, y + 12.0, 4.0, card_h - 24.0, 2.0, accent);

    let pad_l = 20.0;
    let pad_r = 16.0;
    let badge_h = 26.0;
    let badge_text = p.fit(&hud.header, (card_w * 0.42).max(90.0), 15.0, Weight::Bold);
    let badge_tw = p.measure(&badge_text, 15.0, Weight::Bold);
    let badge_w = badge_tw + 18.0;
    let top_cy = y + 27.0;
    let badge_x = x + pad_l;
    let badge_y = top_cy - badge_h * 0.5;
    p.rect(badge_x, badge_y, badge_w, badge_h, 8.0, alpha(accent, 0.24));
    p.outline(badge_x, badge_y, badge_w, badge_h, 8.0, 1.0, alpha(accent, 0.75));
    p.text_mid(&badge_text, badge_x + 9.0, top_cy, 15.0, Weight::Bold, rgb(0xf4f7fb));

    let inst_x = badge_x + badge_w + 12.0;
    let inst_room = (x + card_w - pad_r - inst_x).max(80.0);
    let inst_fit = p.fit(&hud.instruction, inst_room, 19.0, Weight::Display);
    p.text_mid(&inst_fit, inst_x, top_cy, 19.0, Weight::Display, rgb(0xf4f7fb));

    let hint_room = (card_w - pad_l - pad_r).max(120.0);
    let hint_fit = p.fit(&hud.controls, hint_room, 15.0, Weight::Regular);
    p.text_mid(&hint_fit, x + pad_l, y + 60.0, 15.0, Weight::Regular, alpha(rgb(0xcbd5e1), 0.94));
}

const TOAST_MAX_LINES: usize = 3;
const TOAST_FONT_SIZE: f32 = 23.0;

/// Fits the trailing end of `text` prefixed with `…` into `max_w`, preserving the
/// end of long paths or error messages when the middle must be omitted.
fn fit_tail(p: &mut Painter, text: &str, max_w: f32, size: f32, weight: Weight) -> String {
    if p.measure("…", size, weight) > max_w {
        return String::new();
    }
    let starts: Vec<usize> = text
        .char_indices()
        .map(|(i, _)| i)
        .chain(std::iter::once(text.len()))
        .collect();
    let (mut lo, mut hi) = (0usize, starts.len() - 1);
    let mut scratch = String::with_capacity(text.len() + 3);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        scratch.clear();
        scratch.push('…');
        scratch.push_str(text[starts[mid]..].trim_start());
        if p.measure(&scratch, size, weight) <= max_w {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    scratch.clear();
    scratch.push('…');
    scratch.push_str(text[starts[lo]..].trim_start());
    scratch
}

/// Wraps a toast message to at most 3 lines. When a long message exceeds 3 lines,
/// keeps the opening line and the last two lines with a middle ellipsis (`…`) so
/// the trailing error reason is never truncated away.
fn toast_lines(p: &mut Painter, text: &str, max_w: f32) -> Vec<String> {
    let mut lines = p.wrap(text, max_w, TOAST_FONT_SIZE, Weight::Regular);
    if lines.len() > TOAST_MAX_LINES {
        let last = lines.pop().unwrap();
        let prev = lines.pop().unwrap();
        lines.truncate(1);
        lines.push(fit_tail(p, &prev, max_w, TOAST_FONT_SIZE, Weight::Regular));
        lines.push(last);
    }
    lines
}

pub fn toasts(p: &mut Painter, app: &App) {
    let pal = p.colors();
    let mut y = p.h - chrome::BAND_H - 16.0;
    if app.compat_hud_visible() && !compat_hud_at_top(app) {
        y = y.min(p.h - COMPAT_HUD_H - COMPAT_HUD_MARGIN - 12.0);
    }
    for toast in app.toasts.iter().rev() {
        let fade_in = ease_out(toast.age / 0.2);
        let fade_out = ((TOAST_SECONDS - toast.age) / 0.3).clamp(0.0, 1.0);
        let a = fade_in.min(fade_out);
        // A long message takes more lines rather than being cut short.
        let lines = toast_lines(p, &toast.text, p.w * 0.8);
        let tw = lines.iter().map(|line| p.measure(line, TOAST_FONT_SIZE, Weight::Regular)).fold(0.0, f32::max);
        let (w, h) = (tw + 48.0, 20.0 + lines.len().max(1) as f32 * 30.0);
        let x = p.w / 2.0 - w / 2.0;
        let ty = y - h + (1.0 - fade_in) * 14.0;
        let bg = if pal.dark { rgb(0x3a404c) } else { rgb(0x262a32) };
        let radius = 25.0;
        p.shadow(x, ty, w, h, radius, 10.0, a * 0.8);
        p.rect(x, ty, w, h, radius, alpha(bg, a * 0.97));
        for (index, line) in lines.iter().enumerate() {
            p.text_center(line, p.w / 2.0, ty + 25.0 + index as f32 * 30.0, TOAST_FONT_SIZE, Weight::Regular, alpha(rgb(0xf3f5f8), a));
        }
        y -= h + 12.0;
    }
}

const DIALOG_ROW: f32 = 64.0;
const DIALOG_LINE: f32 = 32.0;
const DIALOG_DETAIL_GAP: f32 = 8.0;
const DIALOG_DETAIL_PAD_Y: f32 = 7.0;
const DIALOG_DETAIL_PAD_X: f32 = 12.0;
const DIALOG_DETAIL_STEP: f32 = 20.0;
const DIALOG_WARN_GAP: f32 = 10.0;
const DIALOG_WARN_PAD_Y: f32 = 9.0;
const DIALOG_WARN_PAD_LEFT: f32 = 16.0;
const DIALOG_WARN_PAD_RIGHT: f32 = 14.0;
const DIALOG_WARN_TITLE_STEP: f32 = 23.0;
const DIALOG_WARN_BODY_STEP: f32 = 21.0;

struct DialogLayout {
    pad_y: f32,
    visible: usize,
    detail_box_h: f32,
    warn_box_h: f32,
    height: f32,
}

/// Leave the focused choice and its neighbor on screen. For a very long
/// path or error keep both the opening context and the final instructions.
fn dialog_layout_with_details_and_warning(
    title_lines: &mut Vec<String>,
    detail_lines: &mut Vec<(String, bool)>,
    warn_has_title: bool,
    warn_lines: &mut Vec<String>,
    buttons: usize,
    height: f32,
) -> DialogLayout {
    let has_details = !detail_lines.is_empty();
    let has_warn = warn_has_title || !warn_lines.is_empty();
    let pad_y = if has_details && has_warn {
        16.0
    } else if has_details || has_warn || title_lines.len() > 2 {
        20.0
    } else {
        36.0
    };
    let fixed = pad_y * 2.0 + 16.0;
    let margin_y = if has_details && has_warn { BOTTOM_H + 28.0 } else { BOTTOM_H * 2.0 };
    let room = height - margin_y - fixed;
    let min_rows = buttons.clamp(1, 2);
    let min_btn_h = min_rows as f32 * DIALOG_ROW;

    if !has_details && !has_warn {
        let max_lines = (((room - min_btn_h) / DIALOG_LINE) as usize).max(1);
        if title_lines.len() > max_lines {
            let first = max_lines / 2;
            let last = max_lines - first - 1;
            title_lines.splice(first..title_lines.len() - last, ["…".to_string()]);
        }
        let head_h = title_lines.len() as f32 * DIALOG_LINE;
        let visible = (((room - head_h) / DIALOG_ROW) as usize).clamp(1, buttons.max(1));
        return DialogLayout {
            pad_y,
            visible,
            detail_box_h: 0.0,
            warn_box_h: 0.0,
            height: fixed + head_h + visible as f32 * DIALOG_ROW,
        };
    }

    if title_lines.len() > 2 {
        title_lines.truncate(1);
        title_lines.push("…".to_string());
    }
    let title_h = title_lines.len() as f32 * DIALOG_LINE;
    let warn_title_h = if warn_has_title { DIALOG_WARN_TITLE_STEP } else { 0.0 };
    let warn_overhead = if has_warn {
        DIALOG_WARN_GAP + DIALOG_WARN_PAD_Y * 2.0 + warn_title_h
    } else {
        0.0
    };
    let mut detail_box_h = 0.0;
    if has_details {
        let warn_wanted_h = if has_warn {
            warn_overhead + warn_lines.len() as f32 * DIALOG_WARN_BODY_STEP
        } else {
            0.0
        };
        let avail_detail =
            (room - min_btn_h - title_h - warn_wanted_h - DIALOG_DETAIL_GAP - DIALOG_DETAIL_PAD_Y * 2.0)
                .max(0.0);
        let max_details = (avail_detail / DIALOG_DETAIL_STEP).floor() as usize;
        if max_details == 0 {
            detail_lines.clear();
        } else if detail_lines.len() > max_details {
            let keep = max_details.saturating_sub(1);
            detail_lines.truncate(keep);
            detail_lines.push(("…".to_string(), false));
        }
        if !detail_lines.is_empty() {
            detail_box_h = DIALOG_DETAIL_PAD_Y * 2.0 + detail_lines.len() as f32 * DIALOG_DETAIL_STEP;
        }
    }
    let detail_total_h = if detail_box_h > 0.0 { DIALOG_DETAIL_GAP + detail_box_h } else { 0.0 };
    let warn_box_h = if has_warn {
        let avail_body = (room - min_btn_h - title_h - detail_total_h - warn_overhead).max(0.0);
        let max_warn_lines = (avail_body / DIALOG_WARN_BODY_STEP).floor() as usize;
        if warn_lines.len() > max_warn_lines {
            if max_warn_lines == 0 {
                warn_lines.clear();
            } else if max_warn_lines == 1 {
                warn_lines.truncate(1);
                if let Some(last) = warn_lines.last_mut() {
                    last.push('…');
                }
            } else {
                let keep = max_warn_lines - 1;
                warn_lines.truncate(keep);
                warn_lines.push("…".to_string());
            }
        }
        DIALOG_WARN_PAD_Y * 2.0 + warn_title_h + warn_lines.len() as f32 * DIALOG_WARN_BODY_STEP
    } else {
        0.0
    };
    let warn_total_h = if warn_box_h > 0.0 { DIALOG_WARN_GAP + warn_box_h } else { 0.0 };
    let head_h = title_h + detail_total_h + warn_total_h;
    let visible = (((room - head_h) / DIALOG_ROW) as usize).clamp(1, buttons.max(1));
    DialogLayout {
        pad_y,
        visible,
        detail_box_h,
        warn_box_h,
        height: fixed + head_h + visible as f32 * DIALOG_ROW,
    }
}

#[cfg(test)]
fn dialog_layout_with_warning(
    title_lines: &mut Vec<String>,
    warn_has_title: bool,
    warn_lines: &mut Vec<String>,
    buttons: usize,
    height: f32,
) -> DialogLayout {
    let mut empty_details = Vec::new();
    dialog_layout_with_details_and_warning(
        title_lines,
        &mut empty_details,
        warn_has_title,
        warn_lines,
        buttons,
        height,
    )
}

#[cfg(test)]
fn dialog_layout(lines: &mut Vec<String>, buttons: usize, height: f32) -> (f32, usize, f32) {
    let mut empty = Vec::new();
    let lay = dialog_layout_with_warning(lines, false, &mut empty, buttons, height);
    (lay.pad_y, lay.visible, lay.height)
}

/// A menu of choices, such as the power options. Two-pass batched so all
/// backgrounds, focus ring, and icons stay in one `ShapeAtlas` batch before text.
pub fn dialog(p: &mut Painter, app: &App) {
    let Some(d) = &app.dialog else { return };
    let pal = p.colors();
    let t = ease_out(((app.time - d.opened) as f32) / 0.18);
    p.rect(0.0, 0.0, p.w, p.h, 0.0, alpha(pal.scrim, t));

    let w = 600.0f32.min(p.w - 80.0);
    let pad = 36.0;
    let inner_w = (w - pad * 2.0).max(120.0);
    let mut title_lines = p.wrap(&d.title, inner_w, 28.0, Weight::Display);
    let detail_text_w = (inner_w - DIALOG_DETAIL_PAD_X * 2.0).max(80.0);
    let mut detail_lines: Vec<(String, bool)> = d
        .details
        .iter()
        .map(|item| {
            let line = format!("• {}", item.text);
            (p.fit(&line, detail_text_w, SMALL, if item.danger { Weight::Bold } else { Weight::Regular }), item.danger)
        })
        .collect();
    let warn_text_w = (inner_w - DIALOG_WARN_PAD_LEFT - DIALOG_WARN_PAD_RIGHT).max(80.0);
    let (warn_has_title, mut warn_lines) = match &d.warning {
        Some(warn) => (
            !warn.title.is_empty(),
            if warn.body.is_empty() {
                Vec::new()
            } else {
                p.wrap(&warn.body, warn_text_w, SMALL, Weight::Regular)
            },
        ),
        None => (false, Vec::new()),
    };
    let lay = dialog_layout_with_details_and_warning(
        &mut title_lines,
        &mut detail_lines,
        warn_has_title,
        &mut warn_lines,
        d.buttons.len(),
        p.h,
    );
    let (pad_y, visible, h) = (lay.pad_y, lay.visible, lay.height);
    let first = d.focus.saturating_sub(visible / 2).min(d.buttons.len().saturating_sub(visible));
    let buttons_h = visible as f32 * DIALOG_ROW + 16.0;
    let x = p.w / 2.0 - w / 2.0;
    let top = (p.h - BOTTOM_H - h) * 0.5;
    let y = top + (1.0 - t) * top.clamp(0.0, 24.0);
    let detail_box_y = y + pad_y + title_lines.len() as f32 * DIALOG_LINE + DIALOG_DETAIL_GAP;
    let warn_box_y = y
        + pad_y
        + title_lines.len() as f32 * DIALOG_LINE
        + if lay.detail_box_h > 0.0 { DIALOG_DETAIL_GAP + lay.detail_box_h } else { 0.0 }
        + DIALOG_WARN_GAP;
    let warn_title_cy = warn_box_y + DIALOG_WARN_PAD_Y + DIALOG_WARN_TITLE_STEP * 0.5;

    // Pass 1: panel shadow, surface, optional details/warning boxes, divider, focused row, and all row icons (all ShapeAtlas).
    p.shadow_under_opaque(x, y, w, h, 22.0, 24.0, t, t >= 0.99);
    p.rect(x, y, w, h, 22.0, alpha(pal.surface, t.max(0.01)));
    if lay.detail_box_h > 0.0 {
        p.rect(x + pad, detail_box_y, inner_w, lay.detail_box_h, 11.0, alpha(pal.on_surface, 0.055 * t));
    }
    if lay.warn_box_h > 0.0 {
        let bx = x + pad;
        let bw = inner_w;
        let bh = lay.warn_box_h;
        let red = rgb(RED);
        p.rect(bx, warn_box_y, bw, bh, 12.0, alpha(red, 0.14 * t));
        p.outline(bx, warn_box_y, bw, bh, 12.0, 1.5, alpha(red, 0.55 * t));
        p.rect(bx + 4.0, warn_box_y + 9.0, 4.0, (bh - 18.0).max(8.0), 2.0, alpha(red, t));
        if warn_has_title {
            p.circle(bx + DIALOG_WARN_PAD_LEFT + 8.0, warn_title_cy, 8.0, alpha(red, t));
        }
    }
    let by = y + h - buttons_h;
    p.rect(x, by, w, 1.5, 0.0, alpha(pal.outline, 0.9));

    for (i, (_, action)) in d.buttons.iter().enumerate().skip(first).take(visible) {
        let ry = by + 8.0 + (i - first) as f32 * DIALOG_ROW;
        let focused = i == d.focus;
        if focused {
            p.rect(x + 12.0, ry + 4.0, w - 24.0, 56.0, 12.0, pal.surface_variant);
            if matches!(action, DialogAction::SetUsbHost { .. }) {
                let progress = app.dialog_hold_progress();
                if progress > 0.0 {
                    let fill_w = ((w - 24.0) * progress).clamp(16.0, w - 24.0);
                    p.rect(x + 12.0, ry + 4.0, fill_w, 56.0, 12.0, alpha(pal.primary, 0.30));
                }
            }
            super::glyphs::tight_ring(p, x + 12.0, ry + 4.0, w - 24.0, 56.0, 12.0, 0.0);
        }
        let danger = is_danger_action(action);
        let ic = if danger { pal.error } else { pal.on_surface_variant };
        let (icon_x, cy) = (x + pad + 6.0, ry + 32.0);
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
            | DialogAction::UsbEject(_)
            | DialogAction::AssetScanNow
            | DialogAction::AssetOpenDetails(_)
            | DialogAction::AssetDownload { .. }
            | DialogAction::AssetBrowse { .. }
            | DialogAction::AssetEnterPath { .. }
            | DialogAction::AssetImportPrompt { .. }
            | DialogAction::ExportScreenshots { .. }
            | DialogAction::RomManualPickRuntime { .. }
            | DialogAction::RomManualPickCard { .. }
            | DialogAction::RomManualBrowse { .. }
            | DialogAction::RomCoverBrowse { .. } => icons::chevron(p, icon_x, cy, 26.0, true, ic),
            DialogAction::ProfileSwitch(_) | DialogAction::ConfirmStorageMigrateV2 => {
                icons::restart(p, icon_x, cy, 26.0, ic)
            }
            DialogAction::PrinterTestPage(_) => {
                icons::printer(p, icon_x, cy, 26.0, ic, if focused { pal.surface_variant } else { pal.surface })
            }
            DialogAction::PrinterDefault(_)
            | DialogAction::AssetBindPath { .. }
            | DialogAction::RomManualSelectFile { .. }
            | DialogAction::RomCoverSelect { .. }
            | DialogAction::RomImportSaveSingleConfirm { .. }
            | DialogAction::RomImportSavesBatch { .. }
            | DialogAction::PerfSaveAndLeave => {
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
            | DialogAction::DeleteScreenshot(_)
            | DialogAction::ClearShared(_)
            | DialogAction::RuntimeCleanUnused
            | DialogAction::StoreRemove { .. }
            | DialogAction::StoreRemoveWithShared { .. }
            | DialogAction::AssetUninstall { .. }
            | DialogAction::AssetUnbind { .. }
            | DialogAction::RemoveOfflineRomCard { .. }
            | DialogAction::ClearOfflineRomCards
            | DialogAction::RomManualRemoveConfirm { .. }
            | DialogAction::PerfDiscardAndLeave
            | DialogAction::ConfirmDecline(_)
            | DialogAction::Close => icons::cross_circle(p, icon_x, cy, 26.0, ic),
        }
    }

    // Pass 2: title text, optional details list, optional red warning callout, and button labels (grouped by font weight).
    for (idx, line) in title_lines.iter().enumerate() {
        p.text_mid(line, x + pad, y + pad_y + DIALOG_LINE * (idx as f32 + 0.5), 28.0, Weight::Display, pal.on_surface);
    }
    if lay.detail_box_h > 0.0 {
        let dx = x + pad + DIALOG_DETAIL_PAD_X;
        let dy0 = detail_box_y + DIALOG_DETAIL_PAD_Y;
        for (idx, (line, danger)) in detail_lines.iter().enumerate() {
            let wt = if *danger { Weight::Bold } else { Weight::Regular };
            let col = if *danger { tone(p, rgb(RED)) } else { pal.on_surface };
            p.text_mid(line, dx, dy0 + DIALOG_DETAIL_STEP * (idx as f32 + 0.5), SMALL, wt, col);
        }
    }
    if lay.warn_box_h > 0.0 {
        let bx = x + pad;
        let text_x = bx + DIALOG_WARN_PAD_LEFT;
        if let Some(warn) = d.warning.as_ref().filter(|w| !w.title.is_empty()) {
            p.text_center("!", text_x + 8.0, warn_title_cy, 14.0, Weight::Bold, WHITE);
            let title_fit = p.fit(&warn.title, (warn_text_w - 22.0).max(40.0), SMALL, Weight::Bold);
            p.text_mid(&title_fit, text_x + 22.0, warn_title_cy, SMALL, Weight::Bold, tone(p, rgb(RED)));
        }
        let body_y0 = warn_box_y
            + DIALOG_WARN_PAD_Y
            + if warn_has_title { DIALOG_WARN_TITLE_STEP } else { 0.0 };
        for (idx, line) in warn_lines.iter().enumerate() {
            p.text_mid(
                line,
                text_x,
                body_y0 + DIALOG_WARN_BODY_STEP * (idx as f32 + 0.5),
                SMALL,
                Weight::Regular,
                pal.on_surface,
            );
        }
    }
    for (i, (label, action)) in d.buttons.iter().enumerate().skip(first).take(visible) {
        let ry = by + 8.0 + (i - first) as f32 * DIALOG_ROW;
        let focused = i == d.focus;
        let c = if is_danger_action(action) { pal.error } else { pal.on_surface };
        let weight = if focused { Weight::Bold } else { Weight::Regular };
        let hold_active = focused
            && matches!(action, DialogAction::SetUsbHost { .. })
            && app.dialog_hold.elapsed > 0.0;
        let right_reserve = if hold_active { 112.0 } else { 0.0 };
        let label = super::fit_line(p, label, w - pad * 2.0 - 34.0 - right_reserve, 24.0, weight);
        p.text_mid(&label, x + pad + 34.0, ry + 32.0, 24.0, weight, c);
        if hold_active {
            let secs = app.dialog_hold.elapsed.min(USB_HOST_HOLD_SECONDS);
            let badge = format!("{secs:.1}/{USB_HOST_HOLD_SECONDS:.0}s");
            p.text_right(&badge, x + w - pad, ry + 32.0, 21.0, Weight::Bold, pal.primary);
        }
    }

    // The page's hints would show through the scrim under these.
    p.rect(0.0, p.h - chrome::BOTTOM_H, p.w, chrome::BOTTOM_H, 0.0, pal.background_bottom);
    p.rect(0.0, p.h - chrome::BOTTOM_H, p.w, chrome::BOTTOM_H, 0.0, alpha(pal.scrim, t));
    if d.buttons.len() > 10 || matches!(d.buttons.first(), Some((_, DialogAction::SiteRegion(None)))) {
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
            | DialogAction::DeleteScreenshot(_)
            | DialogAction::ClearShared(_)
            | DialogAction::RuntimeCleanUnused
            | DialogAction::StoreRemove { .. }
            | DialogAction::StoreRemoveWithShared { .. }
            | DialogAction::AssetUninstall { .. }
            | DialogAction::AssetUnbind { unpacked: true, .. }
            | DialogAction::RemoveOfflineRomCard { .. }
            | DialogAction::ClearOfflineRomCards
            | DialogAction::RomManualRemoveConfirm { .. }
            | DialogAction::RomImportSaveSingleConfirm { mode: gizlet_packages::rom_saves::SaveImportMode::AllWithBackup, .. }
            | DialogAction::RomImportSavesBatch { mode: gizlet_packages::rom_saves::SaveImportMode::AllWithBackup }
            | DialogAction::PrinterRemoveAsk(_)
            | DialogAction::PrinterRemove(_)
            | DialogAction::PrintCancel(_)
            | DialogAction::RemoteDisconnect(_)
            | DialogAction::PerfDiscardAndLeave
    )
}

const IPV4_FEEDBACK_H: f32 = 28.0;
const REPLY_QUOTE_H_COMPACT: f32 = 24.0;
const REPLY_QUOTE_H_REGULAR: f32 = 26.0;

struct KeyboardLayout {
    compact: bool,
    side_pad: f32,
    title_size: f32,
    title_step: f32,
    title: Vec<String>,
    header_h: f32,
    reply_quote_h: f32,
    field_h: f32,
    key_h: f32,
    gap: f32,
    foot_h: f32,
    panel_h: f32,
    top: f32,
    fx: f32,
    fw: f32,
    fy: f32,
    grid_top: f32,
}

fn keyboard_voice(app: &App) -> bool {
    matches!(&app.bt_voice, BtVoiceUi::Recording { .. } | BtVoiceUi::Transcribing) || app.bt_has_atvv_mic()
}

const IME_ROW: f32 = 36.0;

fn keyboard_layout(p: &mut Painter, kb: &Keyboard, voice: bool) -> KeyboardLayout {
    let rows = kb.rows();
    let compact = p.h < 600.0;
    let side_pad = if p.w < 720.0 { 24.0 } else { 60.0 };
    let fw = (p.w - side_pad * 2.0).max(200.0);
    // Leave room on the right for the language switcher.
    let title_w = if kb.allows_ime() { (fw - 226.0).max(120.0) } else { fw };

    // A title too long for one line takes two, in smaller type.
    // Comment/reply keyboards stay single-line so the multi-line text area has room.
    let mut title_size = if kb.is_comment() && compact { 21.0 } else { 24.0 };
    let mut title = if kb.is_comment() {
        vec![p.fit(&kb.title, title_w, title_size, Weight::Display)]
    } else {
        vec![kb.title.clone()]
    };
    if !kb.is_comment() && p.measure(&kb.title, title_size, Weight::Display) > title_w {
        title_size = if compact { 20.0 } else { 21.0 };
        title = p.wrap(&kb.title, title_w, title_size, Weight::Display);
        if title.len() > 2 {
            let rest = title[1..].join(" ");
            title.truncate(1);
            title.push(p.fit(&rest, title_w, title_size, Weight::Display));
        }
    }
    let title_step = if compact { 24.0 } else { 28.0 };
    let base_header_h = if title.len() > 1 {
        if compact { 58.0 } else { 98.0 }
    } else if compact {
        if kb.is_comment() { 36.0 } else { 38.0 }
    } else if kb.is_comment() {
        56.0
    } else {
        70.0
    };
    let reply_quote_h = if kb.reply_context().is_some() {
        if compact { REPLY_QUOTE_H_COMPACT } else { REPLY_QUOTE_H_REGULAR }
    } else {
        0.0
    };
    // Keep the number pad still when the validation message appears below the field name.
    let header_h = base_header_h + reply_quote_h + if kb.is_ipv4() { IPV4_FEEDBACK_H } else { 0.0 };
    let field_h = if kb.is_comment() {
        if compact { 68.0 } else { 122.0 }
    } else if compact {
        44.0
    } else {
        58.0
    };
    // Keep the grid stationary when typing the first or last letter in Pinyin/Romaji.
    let show_ime = kb.allows_ime() && ime::hint(&kb.ime).is_some();
    let field_gap = if show_ime {
        IME_ROW + if compact { 8.0 } else { 14.0 }
    } else if compact {
        12.0
    } else {
        22.0
    };
    let gap = if compact { 6.0 } else { 8.0 };
    let foot_h = if compact && !voice { 44.0 } else { 70.0 };
    let max_panel_h = (p.h - 28.0).max(320.0);
    let avail_grid = (max_panel_h - header_h - field_h - field_gap - foot_h).max(160.0);
    let row_count = rows.len().max(1) as f32;
    let max_key_h = if kb.is_ipv4() { 40.0 } else { 58.0 };
    let key_h = ((avail_grid - (row_count - 1.0) * gap) / row_count).clamp(32.0, max_key_h).floor();
    let grid_h = row_count * key_h + (row_count - 1.0) * gap;
    let panel_h = header_h + field_h + field_gap + grid_h + foot_h;
    let top = (p.h - panel_h).max(28.0);
    let fy = top + header_h;
    let grid_top = fy + field_h + field_gap;

    KeyboardLayout {
        compact,
        side_pad,
        title_size,
        title_step,
        title,
        header_h,
        reply_quote_h,
        field_h,
        key_h,
        gap,
        foot_h,
        panel_h,
        top,
        fx: side_pad,
        fw,
        fy,
        grid_top,
    }
}

/// Computes the top Y coordinate of the opaque lower keyboard panel so the
/// caller can clip the underlying page to `[0, top]` and avoid occluded overdraw.
pub fn keyboard_opaque_top(p: &mut Painter, app: &App) -> Option<f32> {
    let kb = app.keyboard.as_ref()?;
    let kl = keyboard_layout(p, kb, keyboard_voice(app));
    // Leave 26 lu for the top rounded corners of the keyboard panel.
    Some((kl.top + 26.0).clamp(0.0, p.h))
}

/// Two-pass batched on-screen keyboard: all key tiles and vector icons batch in
/// `ShapeAtlas` first, followed by single-char keys (zero `String` allocations via
/// `char::encode_utf8`) and then word keys, cutting ~90 draw calls down to ≤ 3.
pub fn keyboard(p: &mut Painter, app: &App) {
    let Some(kb) = &app.keyboard else { return };
    let pal = p.colors();
    let rows = kb.rows();
    let voice = keyboard_voice(app);
    let kl = keyboard_layout(p, kb, voice);
    let (key_h, gap) = (kl.key_h, kl.gap);
    let unit = ((kl.fw + gap) / COLUMNS - gap).min(76.0);
    let (top, panel_h, fx, fw, fy, grid_top) = (kl.top, kl.panel_h, kl.fx, kl.fw, kl.fy, kl.grid_top);
    let hint = ime::hint(&kb.ime).filter(|_| kb.allows_ime());
    let composing = kb.allows_ime() && kb.ime.composing();

    // Pass 1: scrim (upper exposed strip only + corner band), opaque panel,
    // input field box, ALL 45 key backgrounds, and vector key icons (all ShapeAtlas).
    p.rect(0.0, 0.0, p.w, (top + 26.0).min(p.h), 0.0, pal.scrim);
    p.rect(0.0, top, p.w, panel_h + 30.0, 26.0, pal.surface);
    p.rect(fx, fy, fw, kl.field_h, 14.0, pal.surface_variant);

    let key_fg = |focused: bool, key: Key| {
        if focused {
            pal.on_focus
        } else if matches!(key, Key::Done) {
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
            if focused && pal.focus_keyline != pal.background_bottom {
                p.outline(center - kw / 2.0, ky, kw, key_h, 12.0, 1.5, pal.focus_keyline);
            }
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
            let focused = r == kb.row && c == kb.col;
            let fg = key_fg(focused, key);
            match key {
                Key::Backspace => icons::backspace(p, center, cy, 30.0, fg),
                Key::Shift => icons::shift(p, center, cy, 26.0, kb.shift, if kb.shift && !focused { pal.primary } else { fg }),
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
                    p.text_center(app.t(if composing { T::KbCommit } else { T::KbSpace }), center, cy, 22.0, Weight::Regular, fg);
                }
                Key::Symbols => {
                    p.text_center(if kb.symbols { "ABC" } else { "#+=" }, center, cy, 22.0, Weight::Bold, fg);
                }
                Key::Done => {
                    if kb.submitting {
                        icons::spinner(p, center, cy, 10.0, 2.5, fg);
                    } else {
                        let tok = if composing {
                            T::KbCommit
                        } else if kb.is_comment() {
                            T::StoreSend
                        } else {
                            T::KbDone
                        };
                        p.text_center(app.t(tok), center, cy, 23.0, Weight::Bold, fg);
                    }
                }
                _ => {}
            }
        }
    }

    // Title, optional reply quote strip, input field text, blinking cursor, and hide toggle.
    let title_h = if kb.is_ipv4() && kb.invalid_ipv4 {
        let message = p.fit(app.t(T::WifiIpBadInput), fw, 21.0, Weight::Bold);
        p.text_mid(&message, fx, fy - IPV4_FEEDBACK_H * 0.5, 21.0, Weight::Bold, pal.error);
        kl.header_h - IPV4_FEEDBACK_H
    } else {
        kl.header_h - kl.reply_quote_h
    };
    let title_first_cy = top + title_h * 0.5 - (kl.title.len().saturating_sub(1) as f32) * (kl.title_step * 0.5);
    for (index, line) in kl.title.iter().enumerate() {
        p.text_mid(line, fx, title_first_cy + index as f32 * kl.title_step, kl.title_size, Weight::Display, pal.on_surface);
    }
    if let Some((author, quote)) = kb.reply_context() {
        let qy = top + title_h + kl.reply_quote_h * 0.5 - 2.0;
        p.rect(fx + 2.0, qy - 8.0, 2.5, 16.0, 1.0, pal.primary);
        let one_line = quote.split_whitespace().collect::<Vec<_>>().join(" ");
        let snippet = if one_line.is_empty() {
            author.to_string()
        } else {
            format!("{author}：{one_line}")
        };
        let fitted = p.fit(&snippet, (fw - 16.0).max(40.0), 16.0, Weight::Regular);
        p.text_mid(&fitted, fx + 11.0, qy, 16.0, Weight::Regular, pal.on_surface_variant);
    }
    if kb.allows_ime() {
        let title_y = top + title_h * 0.5;
        let start = fx + fw - 216.0;
        icons::pill_glyph(p, "Select", start + 31.0, title_y, 25.0, pal.on_surface_variant, pal.surface);
        for (i, label) in ["ABC", "拼音", "かな"].into_iter().enumerate() {
            let left = start + 69.0 + 50.0 * i as f32;
            let active = label == kb.ime.label();
            if active {
                p.rect(left, title_y - 13.0, 47.0, 26.0, 7.0, pal.primary);
            }
            let fg = if active { pal.on_primary } else { pal.on_surface_variant };
            p.text_center(label, left + 23.5, title_y, super::glyphs::SMALL, Weight::Bold, fg);
        }
    }
    if let Some(token) = hint {
        let cy = (fy + kl.field_h + grid_top) * 0.5;
        if composing {
            ime::candidates(p, app, &kb.ime, fx, cy, fw, kl.compact);
        } else {
            p.text_mid(
                app.t(token),
                fx + 4.0,
                cy,
                if kl.compact { 18.0 } else { 20.0 },
                Weight::Regular,
                pal.on_surface_variant,
            );
        }
    }
    if kb.is_comment() {
        let pad_x = 14.0;
        let pad_top = if kl.compact { 5.0 } else { 8.0 };
        let meta_h = if kl.compact { 18.0 } else { 22.0 };
        let max_lines = if kl.compact { 2 } else { 4 };
        let line_h = ((kl.field_h - pad_top - meta_h - 4.0) / max_lines as f32).floor().max(18.0);
        let font_sz = if kl.compact { 18.0 } else { 20.0 };
        let text_rect = rayui::geom::Rect::new(fx + pad_x, fy + pad_top, (fw - pad_x * 2.0).max(40.0), line_h * max_lines as f32);
        let show_caret = !kb.submitting && (app.time * 2.0) as i64 % 2 == 0;
        if kb.text.is_empty() && !composing {
            let ph = match kb.reply_context() {
                Some((author, _)) => T::StoreReplyPlaceholder.fmt(app.lang(), &[author]),
                None => app.t(T::StoreCommentPlaceholder).to_string(),
            };
            let fitted = p.fit(&ph, text_rect.w, font_sz, Weight::Regular);
            p.text_mid(&fitted, text_rect.x, text_rect.y + line_h * 0.5, font_sz, Weight::Regular, alpha(pal.on_surface_variant, 0.72));
            if show_caret {
                let cur_h = (line_h - 4.0).clamp(16.0, 22.0);
                p.rect(text_rect.x, text_rect.y + line_h * 0.5 - cur_h * 0.5, 2.5, cur_h, 1.0, pal.primary);
            }
        } else {
            ime::draft_multiline(p, &kb.text, &kb.ime, text_rect, line_h, max_lines, font_sz, composing, show_caret);
        }
        // Bottom metadata bar inside the text area: inline error on the left, live `N / 500` counter on the right.
        let meta_cy = fy + kl.field_h - meta_h * 0.5 - 2.0;
        let chars = kb.text.chars().count();
        let count_str = format!("{chars} / {}", kb.max_len);
        let count_sz = 15.0;
        let count_w = p.measure(&count_str, count_sz, Weight::Regular);
        let count_c = if chars > kb.max_len { pal.error } else { pal.on_surface_variant };
        p.text_right(&count_str, fx + fw - pad_x, meta_cy, count_sz, Weight::Regular, count_c);
        if let Some(err) = &kb.feedback {
            let err_room = (fw - pad_x * 2.0 - count_w - 14.0).max(40.0);
            let fitted = p.fit(err, err_room, count_sz, Weight::Bold);
            p.text_mid(&fitted, fx + pad_x, meta_cy, count_sz, Weight::Bold, pal.error);
        } else if composing {
            let cancel_lbl = app.t(T::Cancel);
            let cancel_w = p.measure(cancel_lbl, count_sz, Weight::Regular);
            let cx = fx + pad_x;
            icons::button_glyph(p, "X", cx + 9.0, meta_cy, 8.5, pal.on_surface_variant, pal.surface_variant);
            p.text_mid(cancel_lbl, cx + 22.0, meta_cy, count_sz, Weight::Regular, pal.on_surface_variant);
            let _ = cancel_w;
        }
    } else {
        let field_cy = fy + kl.field_h * 0.5;
        let toggle_reserve = if composing || kb.hideable() || kb.is_ipv4() {
            let toggle = app.t(if composing {
                T::Cancel
            } else if kb.is_ipv4() {
                T::WifiIpClear
            } else if kb.masked {
                T::KbShow
            } else {
                T::KbHide
            });
            let toggle_w = p.measure(toggle, 21.0, Weight::Regular);
            p.text_right(toggle, fx + fw - 18.0, field_cy, 21.0, Weight::Regular, pal.on_surface_variant);
            icons::button_glyph(p, "X", fx + fw - 36.0 - toggle_w, field_cy, 11.0, pal.on_surface_variant, pal.surface_variant);
            toggle_w + 56.0
        } else {
            18.0
        };
        let field_font = if kl.compact { 23.0 } else { 26.0 };
        let text_x = fx + 18.0;
        let field_w = (fw - 18.0 - toggle_reserve).max(0.0);
        if composing {
            ime::draft(p, &kb.text, &kb.ime, text_x, field_cy, field_w, field_font);
        } else {
            let shown = if kb.masked { "•".repeat(kb.text.chars().count()) } else { kb.text.clone() };
            let tw = p.measure(&shown, field_font, Weight::Regular);
            // Input is append-only. Only scroll and clip when the caret would leave the field.
            let scroll = (tw + 6.0 - field_w).max(0.0);
            if scroll > 0.0 {
                p.push_clip(rayui::geom::Rect::new(text_x, fy, field_w, kl.field_h));
            }
            p.text_mid(&shown, text_x - scroll, field_cy, field_font, Weight::Regular, pal.on_surface);
            if (app.time * 2.0) as i64 % 2 == 0 {
                let cur_h = (kl.field_h - 18.0).clamp(20.0, 30.0);
                p.rect(text_x + tw - scroll + 2.0, field_cy - cur_h * 0.5, 2.5, cur_h, 1.0, pal.primary);
            }
            if scroll > 0.0 {
                p.pop_clip();
            }
        }
    }

    // Keep the microphone status on its own line above the controller hints.
    let hy = p.h - if voice { 22.0 } else { kl.foot_h * 0.5 };
    let hint_sz = if kl.compact { 18.0 } else { 22.0 };
    let hint_r = if kl.compact { 10.0 } else { 12.0 };
    let hint_step = if kl.compact { 42.0 } else { 60.0 };
    let mut x = p.w - kl.side_pad;
    let select = T::KbSelectOrHold.fmt(app.lang(), &[&crate::keyboard::DONE_HOLD_SECONDS.to_string()]);
    let y_key = app.t(if composing { T::KbCommit } else if kb.is_ipv4() { T::WifiIpDot } else { T::KbSpace });
    let a_key = if composing { app.t(T::Select) } else { &select };
    if composing {
        icons::pill_glyph(p, "L/R", fx + 24.0, hy, 26.0, pal.on_surface_variant, pal.surface);
        p.text_mid(app.t(T::KbCandidates), fx + 54.0, hy, 22.0, Weight::Regular, pal.on_surface_variant);
    }
    for (g, label) in [("Y", y_key), ("B", app.t(T::Delete)), ("A", a_key)].iter().rev() {
        let g = chrome::glyph(app, g);
        x -= p.measure(label, hint_sz, Weight::Regular);
        p.text_mid(label, x, hy, hint_sz, Weight::Regular, pal.on_surface_variant);
        icons::button_glyph(p, g, x - hint_r - 6.0, hy, hint_r, pal.on_surface_variant, pal.surface);
        x -= hint_step;
    }
    if voice {
        let hy = p.h - 54.0;
        let vx = kl.side_pad;
        let voice_sz = if kl.compact { 17.0 } else { 19.0 };
        match &app.bt_voice {
            BtVoiceUi::Recording { level } => {
                let room = (fx + fw - (vx + 36.0) - 12.0).max(0.0);
                if room >= 32.0 {
                    for b in 0..5 {
                        let phase = ((app.time as f32 * 9.0 + b as f32 * 1.1).sin().abs() * 0.6 + 0.4) * (0.35 + level * 0.65);
                        let bh = (6.0 + phase * 16.0).min(20.0);
                        p.rect(vx + b as f32 * 6.0, hy - bh / 2.0, 3.5, bh, 1.8, pal.primary);
                    }
                    let lbl = p.fit(app.t(T::KbVoiceRecording), room, voice_sz, Weight::Bold);
                    p.text_mid(&lbl, vx + 36.0, hy, voice_sz, Weight::Bold, pal.primary);
                }
            }
            BtVoiceUi::Transcribing => {
                let room = (fx + fw - (vx + 24.0) - 12.0).max(0.0);
                if room >= 32.0 {
                    icons::spinner(p, vx + 8.0, hy, 7.5, 2.2, pal.primary);
                    let lbl = p.fit(app.t(T::KbVoiceTranscribing), room, voice_sz, Weight::Bold);
                    p.text_mid(&lbl, vx + 24.0, hy, voice_sz, Weight::Bold, pal.primary);
                }
            }
            BtVoiceUi::Idle => {
                let room = (fx + fw - (vx + 18.0) - 12.0).max(0.0);
                if room >= 32.0 {
                    p.circle(vx + 6.0, hy, 4.5, pal.success);
                    let lbl = p.fit(app.t(T::KbVoiceHold), room, voice_sz, Weight::Regular);
                    p.text_mid(&lbl, vx + 18.0, hy, voice_sz, Weight::Regular, pal.on_surface_variant);
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn centered_spinner_label(
    p: &mut Painter,
    cx: f32,
    cy: f32,
    r: f32,
    stroke: f32,
    gap: f32,
    label: &str,
    size: f32,
    color: rayui::ffi::Color,
) {
    let tw = p.measure(label, size, Weight::Regular);
    let total = r * 2.0 + gap + tw;
    let x0 = cx - total * 0.5;
    icons::spinner(p, x0 + r, cy, r, stroke, p.colors().primary);
    p.text_mid(label, x0 + r * 2.0 + gap, cy, size, Weight::Regular, color);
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
        centered_spinner_label(p, cx, footer_y, 10.0, 2.5, 8.0, app.t(T::CastPinSubmitting), 22.0, pal.on_surface_variant);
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
    centered_spinner_label(p, cx, fy, 9.0, 2.2, 8.0, &progress, 20.0, pal.on_surface_variant);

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
    let list_top = y + 102.0 + (hint_lines.len().saturating_sub(1).min(1) as f32) * 24.0;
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
        centered_spinner_label(p, cx, list_top + 48.0, 10.0, 2.4, 8.0, app.t(T::BtGuidedScanning), 21.0, pal.on_surface_variant);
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
            centered_spinner_label(p, cx, cy, 7.0, 2.0, 8.0, app.t(T::BtScanning), 18.0, pal.on_surface_variant);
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
        p.text_center(&detail, cx, cap_y + 30.0, 23.0, Weight::Display, pal.on_surface);
        let src = p.fit(&learn.device_name, w - 80.0, 18.0, Weight::Regular);
        p.text_center(&src, cx, cap_y + 64.0, 18.0, Weight::Regular, pal.success);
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
    use super::*;
    use crate::keyboard::Keyboard;
    use rayui::platform::fonts::Fonts;
    use rayui::theme::Theme;

    #[test]
    fn long_dialogs_keep_actions_clear_of_the_footer() {
        let mut lines = vec!["text".into(); 4];
        assert_eq!(dialog_layout(&mut lines, 3, 480.0).1, 3);
        for count in [1, 2, 3, 60] {
            let mut lines: Vec<_> = (0..40).map(|n| n.to_string()).collect();
            let (_, visible, h) = dialog_layout(&mut lines, count, 480.0);
            assert!(visible >= count.min(2));
            assert!(h <= 480.0 - 2.0 * BOTTOM_H);
            assert_eq!(lines[0], "0");
            assert_eq!(lines.last().unwrap(), "39");
            assert!(lines.iter().any(|s| s == "…"));
        }
    }

    #[test]
    fn reboot_warning_dialog_fits_without_truncation_on_640x480() {
        use gizlet_base::settings::Language;
        let mut p = Painter::new(Fonts::new(std::iter::empty()), Theme::default());
        let w = 600.0f32.min(640.0 - 80.0);
        let inner_w = w - 36.0 * 2.0;
        let warn_text_w = inner_w - DIALOG_WARN_PAD_LEFT - DIALOG_WARN_PAD_RIGHT;
        for lang in [Language::ZhCn, Language::En] {
            for title_tok in [
                T::FreqRestartConfirm,
                T::FreqRestartOverclockConfirm,
                T::PerfRestartConfirm,
                T::UnifiedRebootConfirm,
                T::ConfirmReboot,
                T::ConfirmPowerOff,
            ] {
                for warn_title_tok in [T::FreqRebootWarnOverclockTitle, T::FreqRebootWarnTitle] {
                    let mut title_lines = p.wrap(title_tok.get(lang), inner_w, 28.0, Weight::Display);
                    let raw_title_count = title_lines.len();
                    let warn_title = warn_title_tok.get(lang);
                    assert!(
                        p.measure(warn_title, SMALL, Weight::Bold) <= (warn_text_w - 22.0) + 0.5,
                        "Dialog warning title {warn_title_tok:?} ({lang:?}) overflows single line"
                    );
                    let warn_body = T::FreqRebootWarnBody.get(lang);
                    let mut warn_lines = p.wrap(warn_body, warn_text_w, SMALL, Weight::Regular);
                    let raw_warn_count = warn_lines.len();
                    let lay = dialog_layout_with_warning(&mut title_lines, true, &mut warn_lines, 2, 480.0);
                    assert_eq!(title_lines.len(), raw_title_count, "Dialog title truncated for {title_tok:?} ({lang:?})");
                    assert_eq!(
                        warn_lines.len(),
                        raw_warn_count,
                        "Reboot warning body truncated for {title_tok:?}/{warn_title_tok:?} ({lang:?}): {warn_lines:?}"
                    );
                    assert_eq!(lay.visible, 2, "Both reboot dialog buttons must be visible on 640x480");
                    assert!(
                        lay.height <= 480.0 - 2.0 * BOTTOM_H + 0.01,
                        "Dialog height {} exceeds 480px screen budget for {title_tok:?} ({lang:?})",
                        lay.height
                    );
                }
            }
            // Combined unified reboot dialog with multiple detail items + red overclock recovery warning.
            let mut title_lines = p.wrap(T::UnifiedRebootConfirm.get(lang), inner_w, 28.0, Weight::Display);
            let mut details = vec![
                (format!("• {}", T::RebootDetailOta.fmt(lang, &["v0.37.0"])), false),
                (format!("• {}", T::RebootDetailFreqOverclock.get(lang)), true),
                (format!("• {}", T::RebootDetailGpuDriver.fmt(lang, &[T::GpuDriverG31.get(lang)])), false),
            ];
            let mut warn_lines = p.wrap(T::FreqRebootWarnBody.get(lang), warn_text_w, SMALL, Weight::Regular);
            let raw_warn_count = warn_lines.len();
            let lay = dialog_layout_with_details_and_warning(
                &mut title_lines,
                &mut details,
                true,
                &mut warn_lines,
                2,
                480.0,
            );
            assert_eq!(warn_lines.len(), raw_warn_count, "Overclock warning must never truncate ({lang:?})");
            assert!(!details.is_empty(), "Unified reboot dialog must keep detail lines visible ({lang:?})");
            assert_eq!(lay.visible, 2);
            assert!(lay.height <= 480.0 - BOTTOM_H - 20.0, "Combined dialog height {} overflows 480px ({lang:?})", lay.height);
        }
    }

    #[test]
    fn keyboard_fits_both_title_heights_on_handhelds() {
        let mut p = Painter::new(Fonts::new(std::iter::empty()), Theme::default());
        p.w = 640.0;
        for height in [480.0, 520.0, 521.0, 540.0, 600.0, 640.0, 720.0] {
            p.h = height;
            for title in ["IP".to_owned(), "Long network name ".repeat(16)] {
                let text = Keyboard::passphrase(title.clone(), String::new());
                let ip = Keyboard::ipv4(title, crate::system::IpField::Address, "");
                for kb in [&text, &ip] {
                    for voice in [false, true] {
                        let layout = keyboard_layout(&mut p, kb, voice);
                        let max_h = if kb.is_ipv4() { 40.0 } else { 58.0 };
                        assert!(layout.top >= 27.99 && (38.0..=max_h).contains(&layout.key_h));
                        let grid_end = layout.grid_top + 5.0 * layout.key_h + 4.0 * layout.gap;
                        assert!((grid_end + layout.foot_h - height).abs() < 0.01);
                        if voice {
                            assert_eq!(layout.foot_h, 70.0);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn ipv4_validation_leaves_the_field_and_number_pad_in_place() {
        let mut p = Painter::new(Fonts::new(std::iter::empty()), Theme::default());
        p.w = 640.0;
        p.h = 480.0;
        let mut kb = Keyboard::ipv4("Network address ".repeat(10), crate::system::IpField::Address, "192.0.2.");
        let before = keyboard_layout(&mut p, &kb, false);
        kb.invalid_ipv4 = true;
        let after = keyboard_layout(&mut p, &kb, false);
        assert_eq!(after.title.len(), 2);
        assert!(after.header_h >= after.title_size + after.title_step + IPV4_FEEDBACK_H);
        assert_eq!((before.fy, before.grid_top), (after.fy, after.grid_top));
        assert!(after.top >= 0.0 && after.key_h <= 40.0);
        assert_eq!(after.top + after.panel_h, p.h);
    }

    #[test]
    fn keyboard_fits_short_screens_with_one_or_two_title_lines() {
        let mut p = Painter::new(Fonts::new(std::iter::empty()), Theme::default());
        for (w, h) in [(640.0, 480.0), (853.33, 480.0), (800.0, 600.0)] {
            p.w = w;
            p.h = h;
            for (title, lines) in [("Wi-Fi".to_owned(), 1), ("Long network name ".repeat(16), 2)] {
                let kb = Keyboard::passphrase(title, String::new());
                let layout = keyboard_layout(&mut p, &kb, false);
                let rows = kb.rows().len() as f32;
                let grid_bottom = layout.grid_top + rows * layout.key_h + (rows - 1.0) * layout.gap;
                assert_eq!(layout.title.len(), lines);
                assert!(layout.top >= 0.0);
                assert!(layout.header_h >= layout.title_size + (lines - 1) as f32 * layout.title_step);
                assert!(layout.fy + layout.field_h < layout.grid_top);
                assert!((grid_bottom + layout.foot_h - h).abs() < 0.01);
                assert!((layout.fx * 2.0 + layout.fw - w).abs() < 0.01);
                for line in &layout.title {
                    assert!(p.measure(line, layout.title_size, Weight::Display) <= layout.fw + 0.01);
                }
            }
        }
    }

    #[test]
    fn ime_row_clears_the_field_grid_and_hints_on_handhelds() {
        let mut p = Painter::new(Fonts::new(std::iter::empty()), Theme::default());
        for (w, h) in [(640.0, 480.0), (853.33, 480.0), (800.0, 600.0), (960.0, 720.0)] {
            p.w = w;
            p.h = h;
            for title in ["Name".to_owned(), "Long profile title ".repeat(6)] {
                let mut kb = Keyboard::profile_name(title, None, "");
                kb.ime.control(crate::ime::ImeAction::CycleLanguage);
                let layout = keyboard_layout(&mut p, &kb, false);
                let grid_end = layout.grid_top + 5.0 * layout.key_h + 4.0 * layout.gap;
                assert!(layout.top >= 27.99 && (32.0..=58.0).contains(&layout.key_h));
                assert!(layout.grid_top - (layout.fy + layout.field_h) >= IME_ROW + 6.0);
                assert!((grid_end + layout.foot_h - h).abs() < 0.01);
            }
        }
    }

    #[test]
    fn comment_and_reply_keyboard_fits_all_handheld_canvases() {
        let mut p = Painter::new(Fonts::new(std::iter::empty()), Theme::default());
        for (w, h) in [(640.0, 480.0), (720.0, 480.0), (853.33, 480.0), (640.0, 640.0), (960.0, 720.0)] {
            p.w = w;
            p.h = h;
            let mut comment_kb = Keyboard::comment("评论《超级长名字的掌机游戏合集》".into(), "github.com/o/a".into());
            let mut reply_kb = Keyboard::reply(
                "回复 很长的玩家名字".into(),
                "github.com/o/a".into(),
                42,
                "Alice".into(),
                "This is a quoted parent comment that should ellipsize onto one line".into(),
            );
            for ime_on in [false, true] {
                if ime_on {
                    comment_kb.ime.control(crate::ime::ImeAction::CycleLanguage);
                    reply_kb.ime.control(crate::ime::ImeAction::CycleLanguage);
                }
                for voice in [false, true] {
                    for (is_reply, kb) in [(false, &comment_kb), (true, &reply_kb)] {
                        let lay = keyboard_layout(&mut p, kb, voice);
                        let grid_end = lay.grid_top + 5.0 * lay.key_h + 4.0 * lay.gap;
                        assert!(lay.top >= 27.99, "{w}x{h} reply={is_reply} ime={ime_on} voice={voice}: top={}", lay.top);
                        assert!((32.0..=58.0).contains(&lay.key_h), "{w}x{h}: key_h={}", lay.key_h);
                        assert!(lay.field_h >= 68.0, "{w}x{h}: field_h={}", lay.field_h);
                        assert_eq!(lay.reply_quote_h > 0.0, is_reply);
                        assert!((grid_end + lay.foot_h - h).abs() < 0.01);
                    }
                }
            }
        }
    }

    #[test]
    fn long_toast_uses_middle_ellipsis_so_trailing_error_reason_stays_visible() {
        let mut p = Painter::new(Fonts::new(std::iter::empty()), Theme::default());
        p.w = 640.0;
        p.h = 480.0;
        let max_w = p.w * 0.8;
        let sha = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

        // Short toasts stay unchanged with no middle ellipsis.
        let short = toast_lines(&mut p, "操作失败：Read-only file system (os error 30)", max_w);
        assert!(short.len() <= TOAST_MAX_LINES);
        assert!(!short.join(" ").contains('…'));

        // Real-length 125+ char staging path errors wrap past 3 lines; middle ellipsis keeps
        // opening context and the full trailing root cause intact.
        for (prefix, msg) in [
            (
                "操作失败：",
                format!(
                    "操作失败：/run/gizlet/tf1-rw/mnt/apps/.gizlet-staging/store-downloads/{sha}.gzl: Read-only file system (os error 30)"
                ),
            ),
            (
                "Failed:",
                format!(
                    "Failed: /run/gizlet/tf1-rw/mnt/apps/.gizlet-staging/store-downloads/{sha}.gzl: Read-only file system (os error 30)"
                ),
            ),
        ] {
            let raw_wrapped = p.wrap(&msg, max_w, TOAST_FONT_SIZE, Weight::Regular);
            assert!(
                raw_wrapped.len() > TOAST_MAX_LINES,
                "fixture must exceed {TOAST_MAX_LINES} wrapped lines, got {}",
                raw_wrapped.len()
            );
            let lines = toast_lines(&mut p, &msg, max_w);
            assert_eq!(lines.len(), TOAST_MAX_LINES);
            for line in &lines {
                assert!(
                    p.measure(line, TOAST_FONT_SIZE, Weight::Regular) <= max_w + 0.01,
                    "line wider than max_w: {line:?}"
                );
            }
            assert!(lines[0].contains(prefix), "opening context lost: {:?}", lines);
            assert!(lines[1].starts_with('…'), "middle ellipsis missing: {:?}", lines);
            let tail = format!("{} {}", lines[1], lines[2]);
            assert!(
                tail.contains("Read-only file system (os error 30)"),
                "trailing real error reason truncated: {:?}",
                lines
            );
        }
    }
}
