//! Nintendo Switch-style split-pane Settings for 640×480 (ZOOM = 1.5):
//! 23 categories grouped into 5 iPhone-style sections on the left (`192 px`)
//! with no vertical accent bar when the sidebar has focus (only a `tight_ring`),
//! and Switch's `3.5 px` vertical bar + 10% tint once focus enters the right
//! pane (`447 px`). Also renders full-screen detail lists (`AppDetails`,
//! `ServiceDetails`, `ProfileDetails`, `BtRemoteConfig`) and `remote_qr`.

use super::chrome::{self, BOTTOM_H, MARGIN, TOP_H};
use super::glyphs::{
    card, draw_scrollbar, glyph, hairline, pop_at, rounded_gradient, status_chip, status_chip_w, tight_ring, tone,
    Glyph, BLACK, BODY, CAPTION, GREEN, KEY, ORANGE, RED, SMALL, TITLE, WHITE,
};
use super::home::{focus_card, scroll_indicator};
use super::{approach, Ui};
use crate::app::{redesign::SETTINGS_GROUPS, App, Category, Drawer, Item, ItemId, ItemValue, NoticeTone};
use crate::i18n::{human_size, T};
use crate::settings::Language;
use crate::system::{DeviceKind, PowerAction};
use rayui::ffi::Color;
use rayui::geom::Rect;
use rayui::icons;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::{alpha, mix, rgb};

const LEFT_W: f32 = 204.0;
const LEFT_ROW_H: f32 = 38.0;
const LEFT_GROUP_H: f32 = 26.0;
const RIGHT_PAD_X: f32 = 20.0;
const DETAIL_HEADER_H: f32 = 62.0;
const GROUP_TITLE_H: f32 = 28.0;
const GROUP_GAP: f32 = 14.0;
const ROW_PAD_X: f32 = 14.0;

#[derive(Default)]
pub struct SettingsUi {
    last_cat: usize,
    last_in_content: bool,
    last_item: usize,
    last_detail: bool,
    moved: f64,
}

impl SettingsUi {
    pub fn moving(&self, now: f64) -> bool {
        now - self.moved < 0.24
    }

    fn track(&mut self, now: f64, cat: usize, in_content: bool, item: usize, detail: bool, right_scroll: &mut f32) -> f32 {
        if self.last_cat != cat || self.last_detail != detail {
            *right_scroll = 0.0;
        }
        if (self.last_cat, self.last_in_content, self.last_item, self.last_detail) != (cat, in_content, item, detail) {
            self.last_cat = cat;
            self.last_in_content = in_content;
            self.last_item = item;
            self.last_detail = detail;
            self.moved = now;
        }
        pop_at(now, self.moved)
    }
}

fn category_visual(cat: Category) -> (Glyph, u32, usize) {
    match cat {
        Category::Account => (Glyph::Person, 0x0f86ea, 0),
        Category::Profiles => (Glyph::Lock, 0x22a397, 0),
        Category::Wifi => (Glyph::Wifi, 0x2f8fe0, 1),
        Category::Bluetooth => (Glyph::Bluetooth, 0x5b5fe0, 1),
        Category::Network => (Glyph::Globe, 0x16a2a0, 1),
        Category::Ssh => (Glyph::Terminal, 0x2e9e6e, 1),
        Category::Nets => (Glyph::Network, 0x8a5ce0, 1),
        Category::Display => (Glyph::Sun, 0xe0961e, 2),
        Category::Sound => (Glyph::Speaker, 0xe0584b, 2),
        Category::Battery => (Glyph::Battery, 0x2fae78, 2),
        Category::Performance => (Glyph::Chip, 0x1a9cb0, 2),
        Category::Controls => (Glyph::Gamepad, 0x8a62e8, 2),
        Category::Usb => (Glyph::Usb, 0x4f7bd9, 2),
        Category::Printers => (Glyph::Printer, 0x66748a, 2),
        Category::Storage => (Glyph::Storage, 0x3d8f7a, 3),
        Category::Downloads => (Glyph::Download, 0x346fd6, 3),
        Category::Runtimes => (Glyph::Chip, 0x346fd6, 3),
        Category::Store => (Glyph::Bag, 0xe5822b, 3),
        Category::Services => (Glyph::Chip, 0x2fae78, 4),
        Category::Language => (Glyph::Globe, 0x2b85c9, 4),
        Category::Time => (Glyph::Clock, 0x4f7bd9, 4),
        Category::System => (Glyph::Info, 0x5b6474, 4),
    }
}

fn is_primary_button(id: &ItemId) -> bool {
    matches!(
        id,
        ItemId::RuntimeUpdateAll
            | ItemId::RuntimeInstall { .. }
            | ItemId::RuntimeUpgrade(_)
            | ItemId::PerfSave
            | ItemId::RestartPerf
            | ItemId::RestartUpdate
            | ItemId::TimeManualSave
    )
}

fn is_danger_button(id: &ItemId) -> bool {
    matches!(
        id,
        ItemId::WifiDisconnect
            | ItemId::PackageUninstall(_)
            | ItemId::ClearShared(_)
            | ItemId::CastDisconnect
            | ItemId::AirPlayAudioDisconnect
            | ItemId::RuntimeCleanUnused
            | ItemId::RuntimeRemove { .. }
            | ItemId::GamepadReset
            | ItemId::SystemPower(PowerAction::PowerOff)
    )
}

fn is_standalone(item: &Item) -> bool {
    matches!(item.value, ItemValue::Notice { .. }) || (item.value == ItemValue::Button && is_primary_button(&item.id))
}

pub(super) struct SplitRowLayout {
    pub(super) y: f32,
    pub(super) h: f32,
    pub(super) lines: Vec<String>,
}

pub(super) fn compute_split_layouts(
    p: &mut Painter,
    app: &App,
    items: &[Item],
    card_w: f32,
    is_detail: bool,
    standalone_hints_row: bool,
) -> (Vec<SplitRowLayout>, f32) {
    let mut layouts = Vec::with_capacity(items.len());
    let mut ly = if is_detail {
        DETAIL_HEADER_H + 8.0
    } else if standalone_hints_row {
        8.0 + 26.0
    } else if items.first().is_some_and(|it| it.value != ItemValue::Section) {
        13.0
    } else {
        8.0
    };
    let mut i = 0;
    while i < items.len() {
        if items[i].value == ItemValue::Section {
            if i > 0 {
                ly += GROUP_GAP * 0.6;
            }
            let (rh, lines) = row_height_and_lines(p, app, &items[i], card_w);
            layouts.push(SplitRowLayout { y: ly, h: rh, lines });
            ly += rh;
            i += 1;
            continue;
        }
        if is_standalone(&items[i]) {
            let (rh, lines) = row_height_and_lines(p, app, &items[i], card_w);
            layouts.push(SplitRowLayout { y: ly, h: rh, lines });
            ly += rh + 8.0;
            i += 1;
            continue;
        }
        while i < items.len() && items[i].value != ItemValue::Section && !is_standalone(&items[i]) {
            let (rh, lines) = row_height_and_lines(p, app, &items[i], card_w);
            layouts.push(SplitRowLayout { y: ly, h: rh, lines });
            ly += rh;
            i += 1;
        }
        ly += 10.0;
    }
    (layouts, ly + 16.0)
}

const NOTICE_STEP: f32 = 20.0;
const NOTICE_PAD_X: f32 = 14.0;
const NOTICE_DANGER_EXTRA_LEFT: f32 = 6.0;

fn notice_layout(p: &mut Painter, label: &str, body: &str, tone: NoticeTone, card_w: f32) -> (f32, Vec<String>) {
    let extra_left = if tone == NoticeTone::Danger { NOTICE_DANGER_EXTRA_LEFT } else { 0.0 };
    let (text, limit, padding) = if body.is_empty() { (label, 4, 28.0) } else { (body, 5, 20.0) };
    let mut lines = p.wrap(text, (card_w - 2.0 * NOTICE_PAD_X - extra_left).max(0.0), SMALL, Weight::Regular);
    lines.truncate(limit);
    let count = (lines.len() + usize::from(!body.is_empty())).max(1);
    (padding + count as f32 * NOTICE_STEP, lines)
}

fn info_chevron_width(item: &Item) -> f32 {
    if matches!(item.id, ItemId::WifiIp(_) | ItemId::WifiIpField(_)) { 24.0 } else { 0.0 }
}

fn row_height_and_lines(p: &mut Painter, app: &App, item: &Item, card_w: f32) -> (f32, Vec<String>) {
    match &item.value {
        ItemValue::Section => (GROUP_TITLE_H, Vec::new()),
        ItemValue::Notice { body, tone } => notice_layout(p, &item.label, body, *tone, card_w),
        ItemValue::Toggle(_) if item.id == ItemId::SwapAb => {
            let lines = p.wrap(app.t(T::SwapAbBody), (card_w - ROW_PAD_X * 2.0 - 60.0).max(80.0), SMALL, Weight::Regular);
            let n = lines.len().clamp(1, 2);
            (42.0 + n as f32 * 20.0, lines)
        }
        ItemValue::Toggle(_) if item.id == ItemId::DpadAsLeftStick => {
            let lines = p.wrap(app.t(T::DpadAsLeftStickBody), (card_w - ROW_PAD_X * 2.0 - 60.0).max(80.0), SMALL, Weight::Regular);
            let n = lines.len().clamp(1, 2);
            (42.0 + n as f32 * 20.0, lines)
        }
        ItemValue::Toggle(_) if item.id == ItemId::Zram => {
            let lines = p.wrap(app.t(T::ZramBody), (card_w - ROW_PAD_X * 2.0 - 60.0).max(80.0), SMALL, Weight::Regular);
            let n = lines.len().clamp(1, 4);
            (42.0 + n as f32 * 20.0, lines)
        }
        ItemValue::Toggle(_) if item.id == ItemId::WifiPowerSave => {
            let lines = p.wrap(app.t(T::WifiPowerSaveBody), (card_w - ROW_PAD_X * 2.0 - 60.0).max(80.0), SMALL, Weight::Regular);
            let n = lines.len().clamp(1, 4);
            (42.0 + n as f32 * 20.0, lines)
        }
        ItemValue::Choice(_) if item.id == ItemId::GpuDriver => {
            let lines = p.wrap(app.t(T::GpuDriverBody), (card_w - ROW_PAD_X * 2.0).max(80.0), SMALL, Weight::Regular);
            let n = lines.len().clamp(1, 4);
            (42.0 + n as f32 * 20.0, lines)
        }
        ItemValue::Slider(_) => (68.0, Vec::new()),
        ItemValue::Bar { .. } => (64.0, Vec::new()),
        ItemValue::FreqRange { .. } | ItemValue::AudioGainBar { .. } => (84.0, Vec::new()),
        ItemValue::Info(v) | ItemValue::WideInfo(v) => {
            let inner = (card_w - ROW_PAD_X * 2.0 - info_chevron_width(item)).max(0.0);
            let lw = p.measure(&item.label, CAPTION, Weight::Regular);
            let vw = p.measure(v, CAPTION, Weight::Regular);
            if lw + vw + 16.0 > inner && !v.is_empty() {
                let lines = p.wrap(v, inner, SMALL, Weight::Regular);
                let n = lines.len().clamp(1, 4);
                (38.0 + n as f32 * 19.0, lines)
            } else {
                (46.0, Vec::new())
            }
        }
        _ => (46.0, Vec::new()),
    }
}

fn split_scroll_target(
    items: &[Item],
    layouts: &[SplitRowLayout],
    sel: usize,
    current_scroll: f32,
    body_h: f32,
    right_total: f32,
) -> f32 {
    let mut rt = current_scroll;
    if sel < items.len() && items.len() == layouts.len() {
        let mut top_idx = sel;
        while top_idx > 0 && !items[top_idx - 1].focusable() {
            top_idx -= 1;
        }
        let fy = if top_idx == 0 { 0.0 } else { layouts[top_idx].y };
        let mut bot_idx = sel;
        while bot_idx + 1 < items.len() && !items[bot_idx + 1].focusable() {
            bot_idx += 1;
        }
        // Keep a following primary action button (such as "Save Settings" or
        // "Restart and Apply" below the Performance notice) visible once focus
        // reaches the controls immediately above it, even when additional
        // sections (such as Speaker Tuning) follow below.
        let mut trailing_idx = bot_idx;
        if trailing_idx + 1 < items.len() && items[trailing_idx + 1].id == ItemId::FreqReset {
            trailing_idx += 1;
            while trailing_idx + 1 < items.len() && !items[trailing_idx + 1].focusable() {
                trailing_idx += 1;
            }
        }
        let reveal_primary = (trailing_idx + 1 < items.len()
            && matches!(items[trailing_idx + 1].id, ItemId::PerfSave | ItemId::RestartPerf))
            || (trailing_idx + 1 == items.len() - 1
                && is_primary_button(&items[trailing_idx + 1].id));
        if reveal_primary {
            bot_idx = trailing_idx + 1;
        }
        let sel_end = layouts[sel].y + layouts[sel].h;
        let fb = if reveal_primary || bot_idx + 1 == items.len() {
            (layouts[bot_idx].y + layouts[bot_idx].h)
                .min(layouts[sel].y + body_h - 32.0)
                .max(sel_end)
        } else {
            sel_end
        };
        if fy - rt < 18.0 {
            rt = fy - 18.0;
        }
        if fb - rt > body_h - 20.0 {
            rt = fb - (body_h - 20.0);
        }
    }
    rt.clamp(0.0, (right_total - body_h).max(0.0))
}

fn left_layout(cats: &[Category], sel: usize) -> (f32, f32) {
    let mut y = 8.0;
    let mut prev_g = None;
    let mut target = 0.0;
    for (i, &c) in cats.iter().enumerate() {
        let g = category_visual(c).2;
        if prev_g != Some(g) {
            if prev_g.is_some() {
                y += 8.0;
            }
            y += LEFT_GROUP_H;
            prev_g = Some(g);
        }
        if i == sel {
            target = y;
        }
        y += LEFT_ROW_H;
    }
    (target, y + 8.0)
}

pub(super) fn runtime_detail_subtitle(app: &App) -> String {
    let Some(id) = app.redesign.runtime_detail_id.as_deref() else {
        return String::new();
    };
    if let Some(rt) = app.runtimes.iter().find(|r| r.package.id() == id) {
        return format!("v{} · {}", rt.package.manifest.version, human_size(rt.size));
    }
    if let Some(e) = app.store.runtime_catalog.ready().and_then(|list| list.iter().find(|e| e.id == id)) {
        return e.repo.clone();
    }
    id.to_owned()
}

fn draw_inline_hints(p: &mut Painter, right: f32, cy: f32, l: Language, hints: (Option<T>, Option<T>)) -> f32 {
    let pal = p.colors();
    let mut hx = right;
    for (k, tok) in [("Y", hints.1), ("X", hints.0)] {
        if let Some(tok) = tok {
            let lbl = match tok {
                T::LanBackToGateways => if l == Language::En { "Gateways" } else { "网关" },
                other => other.get(l),
            };
            let tw = p.measure(lbl, SMALL, Weight::Regular);
            let pw = 18.0 + 4.0 + tw + 9.0;
            hx -= pw;
            let py = cy - 10.5;
            p.rect(hx, py, pw, 21.0, 10.5, alpha(pal.on_surface, 0.065));
            p.circle(hx + 10.5, cy, 7.0, alpha(pal.on_surface, 0.78));
            p.text_center(k, hx + 10.5, cy, KEY * 0.70, Weight::Bold, pal.surface);
            p.text_mid(lbl, hx + 21.0, cy, SMALL, Weight::Regular, pal.on_surface_variant);
            hx -= 6.0;
        }
    }
    hx
}

pub fn draw(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    if app.sign_in_qr_open() {
        sign_in_qr(ui, p, app);
        return;
    }
    if app.remote.qr {
        remote_qr(ui, p, app);
        return;
    }
    let pal = p.colors();
    let l = app.lang();
    let (w, h) = (p.w, p.h);
    let body_h = (h - TOP_H).max(1.0);
    let cats = app.categories();
    let cat_idx = app.focus.category.min(cats.len().saturating_sub(1));
    let cat = cats.get(cat_idx).copied().unwrap_or(Category::Account);
    let in_pane = app.focus.in_content;
    let panel_none = app.redesign.drawer == Drawer::None && !app.redesign.top_nav_focused;
    let is_detail = app.redesign.runtime_detail_id.is_some();

    ui.ensure_settings_items(app, cat);
    let sel = app.focus.item.min(ui.settings_items_cache.items.len().saturating_sub(1));
    let pop = ui.settings_ui.track(app.time, cat_idx, in_pane, sel, is_detail, &mut ui.settings_scroll);

    // Smooth-scroll left rail.
    let (left_y, left_total) = left_layout(cats, cat_idx);
    let lt = (left_y - body_h * 0.38).clamp(0.0, (left_total - body_h).max(0.0));
    ui.categories_scroll = approach(ui.categories_scroll.min((left_total - body_h).max(0.0)), lt, 14.0, dt);

    let rt_ups = app.store.runtime_updates_count();
    let dl_active = app.store.busy();
    let dl_badge = dl_active || app.store.app_updates_count() + rt_ups > 0;

    // Left sidebar backdrop & hairline divider.
    let rail_bg = if pal.dark { alpha(WHITE, 0.03) } else { alpha(BLACK, 0.028) };
    p.rect(0.0, TOP_H, LEFT_W, body_h, 0.0, rail_bg);
    p.rect(LEFT_W, TOP_H, 1.0, body_h, 0.0, hairline(p));

    // Left sidebar: 5 groups, 23 categories (or 1 in kids mode).
    p.push_clip(Rect::new(0.0, TOP_H, LEFT_W, body_h));
    let mut y = TOP_H + 8.0 - ui.categories_scroll;
    let mut prev_g = None;
    for (i, &c) in cats.iter().enumerate() {
        let (g_icon, hue, group) = category_visual(c);
        if prev_g != Some(group) {
            if prev_g.is_some() {
                p.rect(14.0, y + 4.0, LEFT_W - 28.0, 1.0, 0.0, alpha(pal.on_surface, 0.08));
                y += 8.0;
            }
            p.text_mid(SETTINGS_GROUPS[group].get(l), 16.0, y + LEFT_GROUP_H * 0.52, SMALL, Weight::Bold, pal.faint);
            y += LEFT_GROUP_H;
            prev_g = Some(group);
        }
        let active = i == cat_idx;
        let focused = active && !in_pane && panel_none;
        let (rx, ry, rw, rh) = (10.0, y + 2.0, LEFT_W - 20.0, LEFT_ROW_H - 4.0);
        let cy = y + LEFT_ROW_H * 0.5;
        if y + LEFT_ROW_H >= TOP_H && y <= h {
            if focused {
                p.rect(rx, ry, rw, rh, 9.0, pal.surface);
            } else if active {
                p.rect(rx, ry, rw, rh, 9.0, alpha(pal.primary, 0.10));
                // Switch-style vertical accent bar ONLY when focus is in the right pane.
                p.rect(rx + 2.0, ry + 7.0, 3.5, rh - 14.0, 1.75, pal.primary);
            }
            let ic = if active { pal.primary } else { tone(p, rgb(hue)) };
            glyph(p, g_icon, rx + 20.0, cy, 15.0, ic, pal.surface);
            let tc = if active { pal.primary } else { pal.on_surface };
            let wt = if active { Weight::Bold } else { Weight::Regular };
            let has_dot = (c == Category::Runtimes && rt_ups > 0) || (c == Category::Downloads && dl_badge);
            let max_w = if has_dot { rw - 52.0 } else { rw - 42.0 };
            let fit = p.fit(c.title().get(l), max_w.max(40.0), CAPTION, wt);
            p.text_mid(&fit, rx + 35.0, cy, CAPTION, wt, tc);
            if c == Category::Runtimes && rt_ups > 0 {
                p.circle(rx + rw - 10.0, cy, 4.0, rgb(ORANGE));
            } else if c == Category::Downloads && dl_badge {
                p.circle(rx + rw - 10.0, cy, 4.0, if dl_active { pal.primary } else { rgb(ORANGE) });
            }
            if focused {
                tight_ring(p, rx, ry, rw, rh, 9.0, pop);
            }
        }
        y += LEFT_ROW_H;
    }
    p.pop_clip();
    draw_scrollbar(p, LEFT_W - 5.0, TOP_H + 6.0, body_h - 12.0, ui.categories_scroll, left_total);

    // Right pane geometry & row layout.
    let pane_x = LEFT_W + 1.0;
    let pane_w = (w - pane_x).max(120.0);
    let card_x = pane_x + RIGHT_PAD_X;
    let card_w = (pane_w - RIGHT_PAD_X * 2.0).max(100.0);

    let (hx_opt, hy_opt) = app.settings_hints(&ui.settings_items_cache.items);
    let has_hints = in_pane && !is_detail && (hx_opt.is_some() || hy_opt.is_some());
    let first_is_section = ui.settings_items_cache.items.first().is_some_and(|it| it.value == ItemValue::Section);
    let standalone_hints_row = has_hints && !first_is_section;

    ui.settings_items_cache.ensure_layouts(p, app, card_w, is_detail, standalone_hints_row);
    let items = &ui.settings_items_cache.items;
    let layouts = &ui.settings_items_cache.layouts;
    let right_total = ui.settings_items_cache.right_total;

    let rt = if in_pane {
        split_scroll_target(items, layouts, sel, ui.settings_scroll, body_h, right_total)
    } else {
        ui.settings_scroll.clamp(0.0, (right_total - body_h).max(0.0))
    };
    ui.settings_scroll = approach(ui.settings_scroll.min((right_total - body_h).max(0.0)), rt, 15.0, dt);

    p.push_clip(Rect::new(pane_x, TOP_H, pane_w, body_h));

    // Compact back-header ONLY when drilled into inline RuntimeDetails;
    // normal categories start directly at `TOP_H + 8.0` aligned with the left rail.
    if is_detail {
        let (g_icon, hue_u32, _) = category_visual(cat);
        let hue = rgb(hue_u32);
        let head_y = TOP_H - ui.settings_scroll;
        let h_cy = head_y + DETAIL_HEADER_H * 0.5;
        icons::chevron(p, card_x + 4.0, h_cy, 12.0, false, pal.on_surface_variant);
        let is_s = 32.0;
        let ix = card_x + 16.0;
        rounded_gradient(p, ix, h_cy - is_s * 0.5, is_s, is_s, 9.0, mix(hue, WHITE, 0.14), mix(hue, BLACK, 0.16));
        glyph(p, g_icon, ix + is_s * 0.5, h_cy, 17.0, WHITE, hue);
        let head_title = app
            .redesign
            .runtime_detail_id
            .as_deref()
            .and_then(|id| {
                let lc = app.lang_code();
                app.runtimes
                    .iter()
                    .find(|r| r.package.id() == id)
                    .map(|r| r.package.manifest.name_for(lc).to_string())
                    .or_else(|| {
                        app.store
                            .runtime_catalog
                            .ready()
                            .and_then(|list| list.iter().find(|e| e.id == id))
                            .map(|e| e.name_for(lc).to_string())
                    })
            })
            .unwrap_or_else(|| cat.title().get(l).to_string());
        let tx = ix + is_s + 10.0;
        let max_tw = (card_x + card_w - tx).max(80.0);
        let tf = p.fit(&head_title, max_tw, TITLE * 0.80, Weight::Bold);
        p.text_mid(&tf, tx, head_y + 20.0, TITLE * 0.80, Weight::Bold, pal.on_surface);
        let subtitle = runtime_detail_subtitle(app);
        let sf = p.fit(&subtitle, max_tw, SMALL, Weight::Regular);
        p.text_mid(&sf, tx, head_y + 45.0, SMALL, Weight::Regular, pal.on_surface_variant);
        p.rect(card_x, head_y + DETAIL_HEADER_H - 1.0, card_w, 1.0, 0.0, hairline(p));
    } else if standalone_hints_row {
        let hint_cy = TOP_H + 8.0 + 11.0 - ui.settings_scroll;
        if hint_cy + 14.0 >= TOP_H && hint_cy - 14.0 <= h {
            draw_inline_hints(p, card_x + card_w, hint_cy, l, (hx_opt, hy_opt));
        }
    }

    // Render grouped cards & standalone rows.
    let mut idx = 0;
    while idx < items.len() {
        let item = &items[idx];
        let lay = &layouts[idx];
        let ry = TOP_H + lay.y - ui.settings_scroll;
        if item.value == ItemValue::Section {
            if ry + lay.h >= TOP_H && ry <= h {
                let sec_cy = ry + GROUP_TITLE_H * 0.56;
                let max_x = if idx == 0 && has_hints {
                    draw_inline_hints(p, card_x + card_w, sec_cy, l, (hx_opt, hy_opt))
                } else {
                    card_x + card_w
                };
                let sf = p.fit(&item.label, (max_x - (card_x + 4.0) - 6.0).max(60.0), SMALL, Weight::Bold);
                p.text_mid(&sf, card_x + 4.0, sec_cy, SMALL, Weight::Bold, pal.on_surface_variant);
            }
            idx += 1;
            continue;
        }
        if is_standalone(item) {
            if ry + lay.h + 10.0 >= TOP_H && ry - 10.0 <= h {
                let focused = in_pane && panel_none && sel == idx && item.focusable();
                draw_standalone(p, item, &lay.lines, card_x, ry, card_w, lay.h, focused, pop);
                // Store's first section describes downloads. The following section
                // holds the inbox summary. Only acknowledge a fully visible notice.
                if cat == Category::Store && ry >= TOP_H && ry + lay.h <= h
                    && matches!(item.value, ItemValue::Notice { .. })
                    && items[..idx].iter().rev().find(|i| i.value == ItemValue::Section)
                        .is_some_and(|i| i.label == app.t(T::InboxSection))
                    && item.label != app.t(T::InboxNeedsUpdate)
                {
                    ui.notice_visible = true;
                }
            }
            idx += 1;
            continue;
        }
        let start = idx;
        let top_y = ry;
        let mut gh = 0.0;
        while idx < items.len() && items[idx].value != ItemValue::Section && !is_standalone(&items[idx]) {
            gh += layouts[idx].h;
            idx += 1;
        }
        if top_y + gh >= TOP_H - 10.0 && top_y <= h + 10.0 {
            card(p, card_x, top_y, card_w, gh, 12.0);
            let mut focused_rect = None;
            for k in start..idx {
                let it = &items[k];
                let il = &layouts[k];
                let iy = TOP_H + il.y - ui.settings_scroll;
                let ih = il.h;
                if iy + ih < TOP_H - 6.0 || iy > h + 6.0 {
                    continue;
                }
                let focused = in_pane && panel_none && sel == k && it.focusable();
                if focused {
                    p.rect(card_x + 3.0, iy + 3.0, card_w - 6.0, ih - 6.0, 9.0, alpha(pal.primary, 0.08));
                    focused_rect = Some((card_x + 2.0, iy + 2.0, card_w - 4.0, ih - 4.0));
                }
                if k > start {
                    p.rect(card_x + ROW_PAD_X, iy, card_w - ROW_PAD_X * 2.0, 1.0, 0.0, alpha(pal.on_surface, 0.07));
                }
                draw_split_row(p, app, it, &il.lines, card_x + ROW_PAD_X, iy, card_w - ROW_PAD_X * 2.0, ih, focused);
            }
            if let Some((fx, fy, fw, fh)) = focused_rect {
                tight_ring(p, fx, fy, fw, fh, 10.0, pop);
            }
        }
    }
    p.pop_clip();
    draw_scrollbar(p, w - 6.0, TOP_H + 6.0, body_h - 12.0, ui.settings_scroll, right_total);
}

/// Center the visible lines in the actual card, including the shorter detail-page variant.
fn notice_first_y(y: f32, h: f32, line_count: usize, has_body: bool) -> f32 {
    let count = line_count + usize::from(has_body);
    y + (h - count.saturating_sub(1) as f32 * NOTICE_STEP) * 0.5
}

#[allow(clippy::too_many_arguments)]
fn draw_standalone(
    p: &mut Painter,
    item: &Item,
    lines: &[String],
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    focused: bool,
    pop: f32,
) {
    let pal = p.colors();
    match &item.value {
        ItemValue::Button => {
            rounded_gradient(p, x, y, w, h, 11.0, mix(pal.primary, WHITE, 0.08), mix(pal.primary, BLACK, 0.08));
            let fit = p.fit(&item.label, w - 24.0, CAPTION, Weight::Bold);
            p.text_center(&fit, x + w * 0.5, y + h * 0.5, CAPTION, Weight::Bold, pal.on_primary);
            if focused {
                tight_ring(p, x, y, w, h, 11.0, pop);
            }
        }
        ItemValue::Notice { body, tone: notice_tone } => {
            let legacy_warn = *notice_tone == NoticeTone::Info
                && !body.is_empty()
                && matches!(item.id, ItemId::None)
                && (item.label.contains('!')
                    || body.contains("无法")
                    || body.contains("Failed")
                    || body.contains("挂载")
                    || body.contains("依赖")
                    || body.contains("mounted")
                    || body.contains("required"));
            let is_danger = *notice_tone == NoticeTone::Danger;
            let is_warn = *notice_tone == NoticeTone::Warn || legacy_warn;
            let tint = if is_danger {
                rgb(RED)
            } else if is_warn {
                rgb(ORANGE)
            } else {
                pal.primary
            };
            p.rect(x, y, w, h, 11.0, alpha(tint, if is_danger { 0.15 } else if is_warn { 0.14 } else { 0.09 }));
            if is_danger {
                p.outline(x, y, w, h, 11.0, 1.2, alpha(tint, 0.52));
                p.rect(x + 4.0, y + 9.0, 3.5, (h - 18.0).max(8.0), 1.75, tint);
            }
            let text_x = x + NOTICE_PAD_X + if is_danger { NOTICE_DANGER_EXTRA_LEFT } else { 0.0 };
            let text_w = (w - 2.0 * NOTICE_PAD_X - if is_danger { NOTICE_DANGER_EXTRA_LEFT } else { 0.0 }).max(0.0);
            let mut mid = notice_first_y(y, h, lines.len(), !body.is_empty());
            if !body.is_empty() {
                if is_danger {
                    p.circle(text_x + 7.5, mid, 7.5, tint);
                    p.text_center("!", text_x + 7.5, mid, 13.5, Weight::Bold, WHITE);
                    let lf = p.fit(&item.label, (text_w - 21.0).max(0.0), SMALL, Weight::Bold);
                    p.text_mid(&lf, text_x + 21.0, mid, SMALL, Weight::Bold, tone(p, tint));
                } else {
                    let lf = p.fit(&item.label, text_w, SMALL, Weight::Bold);
                    p.text_mid(&lf, text_x, mid, SMALL, Weight::Bold, tone(p, tint));
                }
                mid += NOTICE_STEP;
            }
            let body_color = if is_danger { pal.on_surface } else { pal.on_surface_variant };
            for line in lines {
                p.text_mid(line, text_x, mid, SMALL, Weight::Regular, body_color);
                mid += NOTICE_STEP;
            }
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_split_row(
    p: &mut Painter,
    app: &App,
    item: &Item,
    lines: &[String],
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    focused: bool,
) {
    let pal = p.colors();
    let cy = y + h * 0.5;
    let right = x + w;
    match &item.value {
        ItemValue::Info(val) | ItemValue::WideInfo(val) => {
            let chevron_w = info_chevron_width(item);
            if chevron_w > 0.0 {
                icons::chevron(p, right - 8.0, cy, 16.0, true, pal.on_surface_variant);
            }
            let right = right - chevron_w;
            let w = right - x;
            if !lines.is_empty() {
                let lf = super::fit_line(p, &item.label, w, CAPTION, Weight::Regular);
                p.text_mid(&lf, x, y + 20.0, CAPTION, Weight::Regular, pal.on_surface);
                for (i, line) in lines.iter().take(4).enumerate() {
                    p.text_mid(line, x, y + 40.0 + i as f32 * 19.0, SMALL, Weight::Regular, pal.on_surface_variant);
                }
            } else {
                let lw_raw = p.measure(&item.label, CAPTION, Weight::Regular);
                let vw_raw = p.measure(val, CAPTION, Weight::Regular);
                let vw = if lw_raw + vw_raw + 12.0 <= w { vw_raw } else { vw_raw.min(w * 0.62) };
                let lf = super::fit_line(p, &item.label, (w - vw - 12.0).max(0.0), CAPTION, Weight::Regular);
                p.text_mid(&lf, x, cy, CAPTION, Weight::Regular, pal.on_surface);
                let vf = super::fit_line(p, val, vw.max(10.0), CAPTION, Weight::Regular);
                p.text_right(&vf, right, cy, CAPTION, Weight::Regular, pal.on_surface_variant);
            }
        }
        ItemValue::Toggle(on) => {
            if !lines.is_empty() {
                let lf = p.fit(&item.label, (w - 58.0).max(40.0), CAPTION, Weight::Bold);
                p.text_mid(&lf, x, y + 20.0, CAPTION, Weight::Bold, pal.on_surface);
                for (i, line) in lines.iter().take(4).enumerate() {
                    p.text_mid(line, x, y + 40.0 + i as f32 * 20.0, SMALL, Weight::Regular, pal.on_surface_variant);
                }
            } else {
                let lf = p.fit(&item.label, (w - 58.0).max(40.0), CAPTION, Weight::Regular);
                p.text_mid(&lf, x, cy, CAPTION, Weight::Regular, pal.on_surface);
            }
            let (tw, th) = (44.0, 24.0);
            let tx = right - tw;
            let ty = cy - th * 0.5;
            p.rect(tx, ty, tw, th, th * 0.5, if *on { pal.primary } else { alpha(pal.on_surface, 0.20) });
            let kx = if *on { tx + tw - 12.0 } else { tx + 12.0 };
            p.circle(kx, cy, 9.0, WHITE);
        }
        ItemValue::Slider(v) => {
            let v = v.clamp(0.0, 1.0);
            let pct_lbl = format!("{:.0}%", v * 100.0);
            let pw = p.measure(&pct_lbl, CAPTION, Weight::Bold);
            let lf = p.fit(&item.label, (w - pw - 10.0).max(40.0), CAPTION, Weight::Regular);
            p.text_mid(&lf, x, y + 22.0, CAPTION, Weight::Regular, pal.on_surface);
            p.text_right(&pct_lbl, right, y + 22.0, CAPTION, Weight::Bold, pal.primary);
            let ty = y + 48.0;
            p.rect(x, ty - 3.0, w, 6.0, 3.0, alpha(pal.on_surface, 0.14));
            let fw = (w * v).max(0.0);
            if fw > 0.5 {
                p.rect(x, ty - 3.0, fw.max(6.0), 6.0, 3.0, pal.primary);
            }
            let kx = (x + fw).clamp(x + 8.5, right - 8.5);
            p.circle(kx, ty, 9.5, if focused { p.focus_color() } else { pal.primary });
            p.circle(kx, ty, 7.5, WHITE);
        }
        ItemValue::Choice(v) if item.id == ItemId::Theme => {
            let options = [T::ThemeDark, T::ThemeLight].map(|k| app.t(k));
            let widths = options.map(|lbl| p.measure(lbl, SMALL, Weight::Bold) + 20.0);
            let total_w = widths[0] + widths[1] + 10.0;
            let left = right - total_w;
            let lf = p.fit(&item.label, (left - x - 10.0).max(40.0), CAPTION, Weight::Regular);
            p.text_mid(&lf, x, cy, CAPTION, Weight::Regular, pal.on_surface);
            p.rect(left, cy - 15.0, total_w, 30.0, 9.0, alpha(pal.on_surface, 0.08));
            let mut ox = left + 3.0;
            for (lbl, bw) in options.into_iter().zip(widths) {
                let active = lbl == v;
                if active {
                    p.rect(ox, cy - 12.0, bw, 24.0, 7.0, pal.surface);
                }
                p.text_center(lbl, ox + bw * 0.5, cy, SMALL, Weight::Bold, if active { pal.primary } else { pal.on_surface_variant });
                ox += bw + 4.0;
            }
        }
        ItemValue::Choice(v) if !lines.is_empty() => {
            let text = format!("‹ {v} ›");
            let vw = p.measure(&text, CAPTION, Weight::Bold).min(w * 0.56);
            let lf = p.fit(&item.label, (w - vw - 16.0).max(40.0), CAPTION, Weight::Bold);
            p.text_mid(&lf, x, y + 20.0, CAPTION, Weight::Bold, pal.on_surface);
            let vf = p.fit(&text, vw, CAPTION, Weight::Bold);
            p.text_right(&vf, right, y + 20.0, CAPTION, Weight::Bold, pal.primary);
            for (i, line) in lines.iter().take(4).enumerate() {
                p.text_mid(line, x, y + 40.0 + i as f32 * 20.0, SMALL, Weight::Regular, pal.on_surface_variant);
            }
        }
        ItemValue::Choice(v) => {
            let is_slot = matches!(item.id, ItemId::BtRemoteSlot(_));
            let text = if is_slot { v.clone() } else { format!("‹ {v} ›") };
            let right_pad = if is_slot { 16.0 } else { 0.0 };
            let vw = p.measure(&text, CAPTION, Weight::Bold).min((w - right_pad) * 0.56);
            let lf = p.fit(&item.label, (w - vw - right_pad - 16.0).max(40.0), CAPTION, Weight::Regular);
            p.text_mid(&lf, x, cy, CAPTION, Weight::Regular, pal.on_surface);
            let vf = p.fit(&text, vw, CAPTION, Weight::Bold);
            if is_slot {
                p.text_right(&vf, right - right_pad, cy, CAPTION, Weight::Bold, pal.primary);
                icons::chevron(p, right - 6.0, cy, 13.0, true, pal.faint);
            } else {
                p.text_right(&vf, right, cy, CAPTION, Weight::Bold, pal.primary);
            }
        }
        ItemValue::Radio(on) => {
            let wt = if *on { Weight::Bold } else { Weight::Regular };
            let lf = p.fit(&item.label, (w - 30.0).max(40.0), CAPTION, wt);
            p.text_mid(&lf, x, cy, CAPTION, wt, pal.on_surface);
            if *on {
                p.circle(right - 10.0, cy, 9.0, pal.primary);
                icons::check(p, right - 10.0, cy + 0.5, 11.0, WHITE);
            } else {
                p.circle(right - 10.0, cy, 9.0, alpha(pal.on_surface, 0.24));
                p.circle(right - 10.0, cy, 7.5, pal.surface);
            }
        }
        ItemValue::Button => {
            let danger = is_danger_button(&item.id);
            let show_chev = !matches!(item.id, ItemId::RuntimeBack | ItemId::StoreCancel(_) | ItemId::SystemPower(_));
            let split = matches!(
                item.id,
                ItemId::RuntimeOpen(_)
                    | ItemId::OpenStoreUpdates
                    | ItemId::OpenRuntimes
                    | ItemId::StoreCancel(_)
                    | ItemId::GamepadDevice(_)
            )
            .then(|| item.label.split_once(" · "))
            .flatten();
            let mut rx = right;
            if show_chev {
                icons::chevron(p, rx - 6.0, cy, 13.0, true, pal.faint);
                rx -= 18.0;
            }
            if let Some((left_txt, right_txt)) = split {
                let is_upd = right_txt.contains('→')
                    || right_txt.contains("可更新")
                    || right_txt.contains("update");
                let is_job = matches!(item.id, ItemId::StoreCancel(_));
                let vc = if is_upd {
                    tone(p, rgb(ORANGE))
                } else if is_job {
                    pal.primary
                } else {
                    pal.on_surface_variant
                };
                let vw = p.measure(right_txt, SMALL, Weight::Bold).min(w * 0.48);
                let vf = p.fit(right_txt, vw, SMALL, Weight::Bold);
                p.text_right(&vf, rx, cy, SMALL, Weight::Bold, vc);
                rx -= vw + 8.0;
                if is_upd || is_job {
                    p.circle(rx - 4.0, cy, 4.0, if is_upd { rgb(ORANGE) } else { pal.primary });
                    rx -= 14.0;
                }
                let lf = p.fit(left_txt, (rx - x - 6.0).max(40.0), CAPTION, Weight::Regular);
                p.text_mid(&lf, x, cy, CAPTION, Weight::Regular, pal.on_surface);
            } else {
                let lc = if danger {
                    tone(p, rgb(RED))
                } else if matches!(item.id, ItemId::RuntimeBack) {
                    pal.primary
                } else {
                    pal.on_surface
                };
                let wt = if danger || matches!(item.id, ItemId::RuntimeBack) { Weight::Bold } else { Weight::Regular };
                let lf = p.fit(&item.label, (rx - x - 6.0).max(40.0), CAPTION, wt);
                p.text_mid(&lf, x, cy, CAPTION, wt, lc);
            }
        }
        ItemValue::Network { signal, secured, status } => {
            let bars = 1 + (signal / 26).min(3);
            let mut rx = right;
            icons::wifi(p, rx - 10.0, cy, 18.0, bars, pal.on_surface, alpha(pal.on_surface, 0.22));
            rx -= 26.0;
            if *secured {
                glyph(p, Glyph::Lock, rx - 7.0, cy, 12.0, pal.on_surface_variant, pal.surface);
                rx -= 20.0;
            }
            let connected = status.as_deref() == Some(app.t(T::WifiConnected));
            if let Some(s) = status {
                if connected {
                    let cw = status_chip_w(p, s);
                    status_chip(p, s, rx - cw, cy, rgb(GREEN));
                    rx -= cw + 8.0;
                } else {
                    let sw = p.measure(s, SMALL, Weight::Bold);
                    p.text_right(s, rx, cy, SMALL, Weight::Bold, pal.on_surface_variant);
                    if s == app.t(T::WifiConnecting) {
                        icons::spinner(p, rx - sw - 12.0, cy, 6.5, 2.0, pal.primary);
                        rx -= 20.0;
                    }
                    rx -= sw + 10.0;
                }
            }
            let wt = if connected { Weight::Bold } else { Weight::Regular };
            let lf = p.fit(&item.label, (rx - x - 6.0).max(40.0), CAPTION, wt);
            p.text_mid(&lf, x, cy, CAPTION, wt, pal.on_surface);
        }
        ItemValue::Bluetooth { kind, status, highlight, busy } => {
            bt_device_icon(p, *kind, x + 10.0, cy, 17.0, if *highlight { pal.primary } else { pal.on_surface_variant }, pal.surface);
            let mut rx = right;
            if !status.is_empty() {
                let sc = if *highlight { tone(p, rgb(GREEN)) } else { pal.on_surface_variant };
                let sw = p.measure(status, SMALL, Weight::Bold);
                p.text_right(status, rx, cy, SMALL, Weight::Bold, sc);
                if *busy {
                    icons::spinner(p, rx - sw - 12.0, cy, 6.5, 2.0, pal.primary);
                    rx -= 20.0;
                }
                rx -= sw + 8.0;
            }
            let lf = p.fit(&item.label, (rx - x - 32.0).max(40.0), CAPTION, Weight::Regular);
            p.text_mid(&lf, x + 28.0, cy, CAPTION, Weight::Regular, pal.on_surface);
        }
        ItemValue::CastDevice { status, highlight, busy, audio_only } => {
            let fg = if *highlight { pal.primary } else { pal.on_surface_variant };
            if *audio_only {
                glyph(p, Glyph::Speaker, x + 10.0, cy, 18.0, fg, pal.surface);
            } else {
                chrome::cast_glyph(p, x + 10.0, cy, 18.0, fg, pal.surface);
            }
            let mut rx = right;
            if !status.is_empty() {
                let sc = if *highlight { tone(p, rgb(GREEN)) } else { pal.on_surface_variant };
                let sw = p.measure(status, SMALL, Weight::Bold);
                p.text_right(status, rx, cy, SMALL, Weight::Bold, sc);
                if *busy {
                    icons::spinner(p, rx - sw - 12.0, cy, 6.5, 2.0, pal.primary);
                    rx -= 20.0;
                }
                rx -= sw + 8.0;
            }
            let lf = p.fit(&item.label, (rx - x - 32.0).max(40.0), CAPTION, Weight::Regular);
            p.text_mid(&lf, x + 28.0, cy, CAPTION, Weight::Regular, pal.on_surface);
        }
        ItemValue::Bar { value, fraction, warn } => {
            let lf = p.fit(&item.label, w * 0.52, CAPTION, Weight::Bold);
            p.text_mid(&lf, x, y + 22.5, CAPTION, Weight::Bold, pal.on_surface);
            let vf = p.fit(value, w * 0.46, SMALL, Weight::Regular);
            p.text_right(&vf, right, y + 22.5, SMALL, Weight::Regular, pal.on_surface_variant);
            let by = y + 45.5;
            p.rect(x, by - 5.0, w, 10.0, 5.0, alpha(pal.on_surface, 0.12));
            let c = if *warn { pal.error } else { pal.primary };
            p.rect(x, by - 5.0, (w * fraction.clamp(0.0, 1.0)).max(10.0), 10.0, 5.0, c);
        }
        ItemValue::FreqRange { summary, opps_mhz, min_idx, max_idx, stock_max_idx, warn } => {
            let accent = if *warn { pal.error } else { pal.primary };
            let sf = p.fit(summary, (w * 0.54).max(80.0), SMALL, Weight::Bold);
            let sw = p.measure(&sf, SMALL, Weight::Bold);
            let lf = p.fit(&item.label, (w - sw - 10.0).max(60.0), CAPTION, Weight::Bold);
            p.text_mid(&lf, x, y + 20.0, CAPTION, Weight::Bold, pal.on_surface);
            p.text_right(&sf, right, y + 20.0, SMALL, Weight::Bold, accent);
            let n = opps_mhz.len();
            if n >= 2 {
                let by = y + 44.0;
                let tx0 = x + 6.0;
                let tw = (w - 12.0).max(40.0);
                let step_x = |idx: usize| tx0 + tw * (idx.min(n - 1) as f32 / (n - 1) as f32);
                p.rect(tx0, by - 3.5, tw, 7.0, 3.5, alpha(pal.on_surface, 0.12));
                if *stock_max_idx + 1 < n {
                    let oc_x = step_x(*stock_max_idx);
                    p.rect(oc_x, by - 3.5, (tx0 + tw - oc_x).max(0.0), 7.0, 3.5, alpha(pal.error, 0.25));
                }
                let x0 = step_x(*min_idx);
                let x1 = step_x(*max_idx);
                p.rect(x0, by - 3.5, (x1 - x0).max(7.0), 7.0, 3.5, accent);
                for (i, _) in opps_mhz.iter().enumerate() {
                    let tx = step_x(i);
                    let is_end = i == *min_idx || i == *max_idx;
                    let inside = i >= *min_idx && i <= *max_idx;
                    let is_oc = i > *stock_max_idx;
                    let (r, dc) = if is_end {
                        (6.0, accent)
                    } else if inside {
                        (4.0, accent)
                    } else if is_oc {
                        (3.0, alpha(pal.error, 0.55))
                    } else {
                        (3.0, alpha(pal.on_surface, 0.25))
                    };
                    p.circle(tx, by, r, dc);
                }
                // Draw non-overlapping OPP labels, prioritizing active endpoints first.
                let tick_sz = SMALL * 0.80;
                let mut placed: Vec<(f32, f32)> = Vec::with_capacity(4);
                let mut candidates = Vec::with_capacity(4);
                candidates.push(*min_idx);
                if *max_idx != *min_idx {
                    candidates.push(*max_idx);
                }
                if !candidates.contains(&0) {
                    candidates.push(0);
                }
                if !candidates.contains(&(n - 1)) {
                    candidates.push(n - 1);
                }
                for i in candidates {
                    let s = opps_mhz[i].to_string();
                    let is_end = i == *min_idx || i == *max_idx;
                    let is_oc = i > *stock_max_idx;
                    let wt = if is_end { Weight::Bold } else { Weight::Regular };
                    let lc = if is_end {
                        if is_oc { pal.error } else { accent }
                    } else if is_oc {
                        alpha(pal.error, 0.65)
                    } else {
                        pal.faint
                    };
                    let lw = p.measure(&s, tick_sz, wt);
                    let (lx0, lx1) = if i == 0 {
                        (x, x + lw)
                    } else if i + 1 == n {
                        (right - lw, right)
                    } else {
                        let tx = step_x(i);
                        (tx - lw * 0.5, tx + lw * 0.5)
                    };
                    if placed.iter().any(|&(a, b)| lx0 < b + 6.0 && lx1 > a - 6.0) {
                        continue;
                    }
                    placed.push((lx0, lx1));
                    if i == 0 {
                        p.text_mid(&s, x, y + 66.0, tick_sz, wt, lc);
                    } else if i + 1 == n {
                        p.text_right(&s, right, y + 66.0, tick_sz, wt, lc);
                    } else {
                        p.text_center(&s, step_x(i), y + 66.0, tick_sz, wt, lc);
                    }
                }
            }
        }
        ItemValue::AudioGainBar { summary, labels, fraction, warn_from, warn, bypassed } => {
            let accent = if *bypassed {
                pal.success
            } else if *warn {
                pal.error
            } else {
                pal.primary
            };
            let sw = p.measure(summary, SMALL, Weight::Bold);
            let lf = p.fit(&item.label, (w - sw - 10.0).max(60.0), CAPTION, Weight::Bold);
            p.text_mid(&lf, x, y + 20.0, CAPTION, Weight::Bold, pal.on_surface);
            p.text_right(summary, right, y + 20.0, SMALL, Weight::Bold, accent);
            let n = labels.len();
            if n >= 2 {
                let by = y + 44.0;
                let tx0 = x + 6.0;
                let tw = (w - 12.0).max(40.0);
                p.rect(tx0, by - 3.5, tw, 7.0, 3.5, alpha(pal.on_surface, 0.12));
                if let Some(wf) = *warn_from {
                    let wx = tx0 + tw * wf.clamp(0.0, 1.0);
                    p.rect(wx, by - 3.5, (tx0 + tw - wx).max(0.0), 7.0, 3.5, alpha(pal.error, 0.25));
                }
                let frac = fraction.clamp(0.0, 1.0);
                let knob_x = tx0 + tw * frac;
                if knob_x > tx0 {
                    p.rect(tx0, by - 3.5, (knob_x - tx0).max(7.0), 7.0, 3.5, accent);
                }
                let dense = (tw / (n - 1) as f32) < 30.0;
                let cur_idx = (0..n).min_by(|&a, &b| {
                    let da = (a as f32 / (n - 1) as f32 - frac).abs();
                    let db = (b as f32 / (n - 1) as f32 - frac).abs();
                    da.total_cmp(&db)
                });
                for (i, label) in labels.iter().enumerate() {
                    let tf = i as f32 / (n - 1) as f32;
                    let tx = tx0 + tw * tf;
                    let is_warn = warn_from.is_some_and(|wf| tf > wf + 1e-4);
                    let inside = tf <= frac + 1e-4;
                    let is_cur = (tf - frac).abs() < 0.02;
                    let (r, dc) = if is_cur {
                        (6.0, accent)
                    } else if inside {
                        (4.0, accent)
                    } else if is_warn {
                        (3.0, alpha(pal.error, 0.55))
                    } else {
                        (3.0, alpha(pal.on_surface, 0.25))
                    };
                    p.circle(tx, by, r, dc);
                    if dense && i != 0 && i + 1 != n && cur_idx != Some(i) {
                        continue;
                    }
                    let wt = if is_cur { Weight::Bold } else { Weight::Regular };
                    let lc = if is_cur {
                        if *bypassed { pal.success } else if is_warn { pal.error } else { accent }
                    } else if is_warn {
                        alpha(pal.error, 0.65)
                    } else {
                        pal.faint
                    };
                    if i == 0 {
                        p.text_mid(label, x, y + 66.0, SMALL * 0.80, wt, lc);
                    } else if i + 1 == n {
                        p.text_right(label, right, y + 66.0, SMALL * 0.80, wt, lc);
                    } else {
                        p.text_center(label, tx, y + 66.0, SMALL * 0.80, wt, lc);
                    }
                }
                // Always draw the active knob when sitting between labeled ticks (e.g. Line Out 27/31).
                p.circle(knob_x, by, 6.0, accent);
            }
        }
        ItemValue::Busy => {
            icons::spinner(p, x + 10.0, cy, 7.5, 2.2, pal.primary);
            let lf = p.fit(&item.label, (w - 28.0).max(40.0), CAPTION, Weight::Regular);
            p.text_mid(&lf, x + 28.0, cy, CAPTION, Weight::Regular, pal.on_surface_variant);
        }
        ItemValue::Section | ItemValue::Notice { .. } => {}
    }
    let _ = BODY;
}

// ---------------------------------------------------------------- Full-screen detail lists

pub fn details(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    let items = app.detail_items();
    let mut hints = vec![("B", app.t(T::Back))];
    if app.page() == crate::app::Page::AppDetails && app.selected_app().is_some_and(|pkg| app.can_start_app(pkg.id())) {
        hints.push(("Start", app.t(T::HintLaunch)));
    }
    let focused = items.get(app.focus.item).filter(|item| item.focusable());
    detail_rows(&mut ui.settings_scroll, p, app, &items, focused.map(|_| app.focus.item), dt);
    if focused.is_some_and(|item| item.id != ItemId::None) {
        hints.push(("A", app.t(T::Select)));
    }
    chrome::hints(p, app, &hints);
}

fn detail_rows(scroll: &mut f32, p: &mut Painter, app: &App, items: &[Item], selected: Option<usize>, dt: f32) {
    let left = MARGIN;
    let width = (p.w - MARGIN * 2.0).max(160.0);
    let top = TOP_H + 10.0;
    let bottom = p.h - BOTTOM_H - 6.0;
    let view = (bottom - top).max(60.0);

    let mut layouts = Vec::with_capacity(items.len());
    let mut y = 0.0;
    for item in items {
        let (h, lines) = row_height_and_lines(p, app, item, width);
        let h = h.max(if item.value == ItemValue::Section { 34.0 } else { 48.0 });
        layouts.push(SplitRowLayout { y, h, lines });
        y += h + if is_standalone(item) { 6.0 } else { 2.0 };
    }
    let total = y;
    let mut target = 0.0;
    if let Some(sel) = selected.filter(|&i| i < items.len()) {
        target = *scroll;
        let mut top_idx = sel;
        while top_idx > 0 && !items[top_idx - 1].focusable() {
            top_idx -= 1;
        }
        let fy = if top_idx == 0 { 0.0 } else { layouts[top_idx].y };
        let mut bot_idx = sel;
        while bot_idx + 1 < items.len() && !items[bot_idx + 1].focusable() {
            bot_idx += 1;
        }
        let sel_end = layouts[sel].y + layouts[sel].h;
        let fb = if bot_idx + 1 == items.len() {
            (layouts[bot_idx].y + layouts[bot_idx].h).min(layouts[sel].y + view - 12.0).max(sel_end)
        } else {
            sel_end
        };
        if fy - target < 0.0 {
            target = fy;
        }
        if fb - target > view {
            target = fb - view;
        }
        target = target.clamp(0.0, (total - view).max(0.0));
    }
    *scroll = approach(*scroll, target, 18.0, dt);

    let pal = p.colors();
    p.push_clip(Rect::new(0.0, top - 6.0, p.w, view + 12.0));
    for (i, (item, lay)) in items.iter().zip(&layouts).enumerate() {
        let ry = top + lay.y - *scroll;
        if ry > bottom + 12.0 || ry + lay.h < top - 12.0 {
            continue;
        }
        let focused = selected == Some(i) && item.focusable();
        if item.value == ItemValue::Section {
            let heading = super::fit_line(p, &item.label, width - 8.0, SMALL, Weight::Bold);
            p.text_mid(&heading, left + 4.0, ry + lay.h * 0.62, SMALL, Weight::Bold, pal.on_surface_variant);
        } else if is_standalone(item) {
            draw_standalone(p, item, &lay.lines, left, ry + 2.0, width, lay.h - 4.0, focused, 0.0);
        } else {
            if focused {
                focus_card(p, left, ry + 2.0, width, lay.h - 4.0, 12.0);
            } else {
                p.rect(left, ry + 2.0, width, lay.h - 4.0, 12.0, alpha(pal.surface, 0.82));
                p.outline(left, ry + 2.0, width, lay.h - 4.0, 12.0, 1.0, hairline(p));
            }
            draw_split_row(p, app, item, &lay.lines, left + ROW_PAD_X, ry, width - ROW_PAD_X * 2.0, lay.h, focused);
        }
    }
    p.pop_clip();
    scroll_indicator(p, top, view, *scroll, total);
}

// ---------------------------------------------------------------- Shared fallback device glyphs

/// Vector fallback USB trident when Phosphor is not loaded.
pub(super) fn usb_glyph(p: &Painter, cx: f32, cy: f32, s: f32, c: Color) {
    let t = (s * 0.085).max(1.8);
    let top = cy - s * 0.42;
    let bot = cy + s * 0.36;
    p.line(cx, top, cx, bot, t, c);
    p.circle(cx, bot, s * 0.11, c);
    p.line(cx, top, cx - s * 0.12, top + s * 0.14, t, c);
    p.line(cx, top, cx + s * 0.12, top + s * 0.14, t, c);
    p.line(cx, cy + s * 0.12, cx - s * 0.28, cy - s * 0.06, t, c);
    p.line(cx - s * 0.28, cy - s * 0.06, cx - s * 0.28, cy - s * 0.18, t, c);
    p.circle(cx - s * 0.28, cy - s * 0.20, s * 0.075, c);
    p.line(cx, cy + s * 0.02, cx + s * 0.28, cy - s * 0.14, t, c);
    p.line(cx + s * 0.28, cy - s * 0.14, cx + s * 0.28, cy - s * 0.24, t, c);
    p.rect(cx + s * 0.21, cy - s * 0.31, s * 0.14, s * 0.14, 1.5, c);
}

/// Vector fallback Bluetooth rune when Phosphor is not loaded.
pub(super) fn bluetooth_glyph(p: &Painter, cx: f32, cy: f32, s: f32, c: Color) {
    let w = s * 0.24;
    let h = s * 0.42;
    let t = (s * 0.085).max(1.8);
    p.line(cx, cy - h, cx, cy + h, t, c);
    p.line(cx, cy - h, cx + w, cy - h * 0.48, t, c);
    p.line(cx + w, cy - h * 0.48, cx - w, cy + h * 0.42, t, c);
    p.line(cx, cy + h, cx + w, cy + h * 0.48, t, c);
    p.line(cx + w, cy + h * 0.48, cx - w, cy - h * 0.42, t, c);
}

fn remote_glyph(p: &Painter, cx: f32, cy: f32, s: f32, c: Color, hole: Color) {
    let w = s * 0.44;
    let h = s * 0.96;
    p.rect(cx - w / 2.0, cy - h / 2.0, w, h, w * 0.45, c);
    p.circle(cx, cy - h * 0.16, w * 0.24, hole);
    p.circle(cx, cy + h * 0.16, w * 0.11, hole);
    p.circle(cx, cy + h * 0.32, w * 0.11, hole);
}

fn mouse_glyph(p: &Painter, cx: f32, cy: f32, s: f32, c: Color, hole: Color) {
    let w = s * 0.56;
    let h = s * 0.84;
    p.rect(cx - w / 2.0, cy - h / 2.0, w, h, w * 0.48, c);
    p.rect(cx - 1.5, cy - h * 0.30, 3.0, h * 0.22, 1.5, hole);
}

pub(super) fn bt_device_icon(p: &mut Painter, kind: DeviceKind, cx: f32, cy: f32, s: f32, c: Color, hole: Color) {
    match kind {
        DeviceKind::Remote => remote_glyph(p, cx, cy, s, c, hole),
        DeviceKind::Mouse => mouse_glyph(p, cx, cy, s, c, hole),
        DeviceKind::Speaker | DeviceKind::Gamepad | DeviceKind::Keyboard | DeviceKind::Unknown => {
            if p.fonts.has_phosphor() {
                let g = match kind {
                    DeviceKind::Speaker => '\u{ea08}',
                    DeviceKind::Gamepad => '\u{e26e}',
                    DeviceKind::Keyboard => '\u{e2d8}',
                    _ => '\u{e0da}',
                };
                p.phosphor(g, cx, cy, s * 1.1, Weight::Bold, c);
                return;
            }
            match kind {
                DeviceKind::Speaker => icons::speaker(p, cx, cy, s, c),
                DeviceKind::Gamepad => icons::gamepad(p, cx, cy, s * 1.05, c, hole),
                _ => bluetooth_glyph(p, cx, cy, s, c),
            }
        }
    }
}

/// Device sign-in's verification URL as a QR code over the whole screen.
fn sign_in_qr(ui: &mut Ui, p: &mut Painter, app: &App) {
    p.rect(0.0, 0.0, p.w, p.h, 0.0, rgb(0x05060a));
    let Some(code) = app.store.signing_in.as_ref().and_then(|s| s.code.as_ref()) else { return };
    let url = code.qr_url();
    let avail_h = (p.h - BOTTOM_H).max(200.0);
    let side = (avail_h - 144.0).min(p.w - 180.0).max(140.0);
    let total_h = side + 96.0;
    let (x, y) = ((p.w - side) / 2.0, ((avail_h - total_h) * 0.5).max(14.0));
    if let Some(qr) = crate::qr::cached(&mut ui.sign_in_qr, &url) {
        qr.draw(p, x, y, side);
    }
    let user_code = p.fit(&code.user_code, p.w - MARGIN * 2.0, 26.0, Weight::Display);
    p.text_center(&user_code, p.w / 2.0, y + side + 28.0, 26.0, Weight::Display, rgb(0xffffff));
    let addr = p.fit(code.address(), p.w - MARGIN * 2.0, 19.0, Weight::Bold);
    p.text_center(&addr, p.w / 2.0, y + side + 56.0, 19.0, Weight::Bold, alpha(WHITE, 0.85));
    let scan = p.fit(app.t(T::StoreSignInScan), p.w - MARGIN * 2.0, 17.0, Weight::Regular);
    p.text_center(&scan, p.w / 2.0, y + side + 80.0, 17.0, Weight::Regular, alpha(WHITE, 0.68));
    chrome::hints(p, app, &[("B", app.t(T::Close))]);
}

/// Remote Connection's first address as a QR code over the whole screen.
fn remote_qr(ui: &mut Ui, p: &mut Painter, app: &App) {
    p.rect(0.0, 0.0, p.w, p.h, 0.0, rgb(0x05060a));
    let addresses = app.remote_addresses();
    let Some(address) = addresses.first() else { return };
    let avail_h = (p.h - BOTTOM_H).max(200.0);
    let side = (avail_h - 118.0).min(p.w - 180.0).max(140.0);
    let total_h = side + 68.0;
    let (x, y) = ((p.w - side) / 2.0, ((avail_h - total_h) * 0.5).max(16.0));
    if let Some(code) = crate::qr::cached(&mut ui.remote_qr, address) {
        code.draw(p, x, y, side);
    }
    let shown = p.fit(address, p.w - MARGIN * 2.0, 24.0, Weight::Display);
    p.text_center(&shown, p.w / 2.0, y + side + 28.0, 24.0, Weight::Display, rgb(0xffffff));
    let scan = p.fit(app.t(T::RemoteScan), p.w - MARGIN * 2.0, 18.0, Weight::Regular);
    p.text_center(&scan, p.w / 2.0, y + side + 54.0, 18.0, Weight::Regular, alpha(WHITE, 0.72));
    chrome::hints(p, app, &[("B", app.t(T::Close))]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use rayui::platform::fonts::Fonts;
    use rayui::theme::Theme;

    #[test]
    fn update_notice_uses_the_midpoint_of_each_actual_card() {
        let mut p = Painter::new(Fonts::new(std::iter::empty()), Theme::default());
        for language in [Language::ZhCn, Language::En] {
            let label = T::OtaCurrent.get(language);
            let (h, lines) = notice_layout(&mut p, label, "", NoticeTone::Info, 408.0);
            assert_eq!(lines, [label]);
            assert_eq!(h, 48.0);
            assert_eq!(notice_first_y(0.0, h, lines.len(), false), 24.0);
            assert_eq!(notice_first_y(0.0, h - 4.0, lines.len(), false), 22.0);
        }
        let (h, lines) = notice_layout(&mut p, "Title", &"long body ".repeat(50), NoticeTone::Info, 160.0);
        assert_eq!(lines.len(), 5);
        assert_eq!(h, 140.0);
        assert_eq!(notice_first_y(0.0, h, lines.len(), true), 20.0);
    }

    #[test]
    fn notice_lines_stay_vertically_centered_in_box() {
        let y = 100.0;
        for lines in 1..=4 {
            for h in [28.0 + lines as f32 * 20.0, 24.0 + lines as f32 * 20.0] {
                let first = notice_first_y(y, h, lines, false);
                let last = first + (lines - 1) as f32 * 20.0;
                let top_pad = first - y;
                let bot_pad = (y + h) - last;
                assert!((top_pad - bot_pad).abs() < 1e-4, "empty notice lines={lines} h={h}: top={top_pad} bot={bot_pad}");
            }
        }
        for lines in 1..=5 {
            for h in [40.0 + lines as f32 * 20.0, 36.0 + lines as f32 * 20.0] {
                let first = notice_first_y(y, h, lines, true);
                let last = first + lines as f32 * 20.0;
                let top_pad = first - y;
                let bot_pad = (y + h) - last;
                assert!((top_pad - bot_pad).abs() < 1e-4, "titled notice lines={lines} h={h}: top={top_pad} bot={bot_pad}");
            }
        }
    }

    #[test]
    fn restart_buttons_are_primary_and_scroll_reveals_bottom_perf_restart() {
        assert!(is_primary_button(&ItemId::PerfSave));
        assert!(is_primary_button(&ItemId::RestartPerf));
        assert!(is_primary_button(&ItemId::RestartUpdate));

        let item = |id: ItemId, label: &str, value: ItemValue| Item {
            id,
            label: label.into(),
            value,
        };
        let mut p = Painter::new(Fonts::new(std::iter::empty()), Theme::default());
        let prefix = std::env::temp_dir().join(format!("gizlet-settings-scroll-{}", std::process::id()));
        let app = App::with_prefix(prefix.clone(), None);
        let items = vec![
            item(ItemId::None, T::FreqSectionWithRam.get(Language::ZhCn), ItemValue::Section),
            item(ItemId::None, "CPU", ItemValue::Info("1008 MHz".into())),
            item(ItemId::None, "GPU", ItemValue::Info("480 MHz".into())),
            item(ItemId::None, "RAM", ItemValue::Info("328 MHz".into())),
            item(
                ItemId::None,
                "CPU Frequency Range",
                ItemValue::FreqRange {
                    summary: "Overclock 1008–1416 MHz".into(),
                    opps_mhz: vec![600, 816, 1008, 1200, 1296, 1416],
                    min_idx: 2,
                    max_idx: 5,
                    stock_max_idx: 4,
                    warn: true,
                },
            ),
            item(ItemId::FreqCpuMin, "CPU Min Frequency", ItemValue::Choice("1008 MHz".into())),
            item(ItemId::FreqCpuMax, "CPU Max Frequency", ItemValue::Choice("1416 MHz".into())),
            item(
                ItemId::None,
                "GPU Frequency Range",
                ItemValue::FreqRange {
                    summary: "Overclock 480–600 MHz".into(),
                    opps_mhz: vec![200, 300, 400, 480, 560, 600],
                    min_idx: 3,
                    max_idx: 5,
                    stock_max_idx: 3,
                    warn: true,
                },
            ),
            item(ItemId::FreqGpuMin, "GPU Min Frequency", ItemValue::Choice("480 MHz".into())),
            item(ItemId::FreqGpuMax, "GPU Max Frequency", ItemValue::Choice("600 MHz".into())),
            item(
                ItemId::None,
                "RAM Frequency Range",
                ItemValue::FreqRange {
                    summary: "Overclock 328–768 MHz".into(),
                    opps_mhz: vec![328, 450, 528, 666, 768],
                    min_idx: 0,
                    max_idx: 4,
                    stock_max_idx: 3,
                    warn: true,
                },
            ),
            item(ItemId::FreqRamMin, "RAM Min Frequency", ItemValue::Choice("328 MHz".into())),
            item(ItemId::FreqRamMax, "RAM Max Frequency", ItemValue::Choice("768 MHz".into())),
            item(ItemId::FreqReset, "Restore Default Clocks", ItemValue::Button),
            item(ItemId::None, T::ZramSection.get(Language::ZhCn), ItemValue::Section),
            item(ItemId::Zram, T::ZramToggle.get(Language::ZhCn), ItemValue::Toggle(true)),
            item(
                ItemId::None,
                T::FreqRestartOverclockTitle.get(Language::ZhCn),
                ItemValue::Notice {
                    body: T::PerfRestartBody.get(Language::ZhCn).into(),
                    tone: NoticeTone::Danger,
                },
            ),
            item(ItemId::RestartPerf, T::FreqRestartButton.get(Language::ZhCn), ItemValue::Button),
        ];
        let body_h = 480.0 - TOP_H;
        let card_w = 640.0 - LEFT_W - 1.0 - RIGHT_PAD_X * 2.0;
        let (layouts, total) = compute_split_layouts(&mut p, &app, &items, card_w, false, false);
        let zram_idx = items.iter().position(|i| i.id == ItemId::Zram).unwrap();
        let reset_idx = items.iter().position(|i| i.id == ItemId::FreqReset).unwrap();
        let restart_idx = items.len() - 1;
        let restart_bottom = layouts[restart_idx].y + layouts[restart_idx].h;

        // Focusing ZRAM reveals the trailing notice and Restart and Apply button.
        let scroll = split_scroll_target(&items, &layouts, zram_idx, 0.0, body_h, total);
        assert!(layouts[zram_idx].y - scroll >= 12.0, "focused ZRAM row stayed on screen");
        assert!(
            restart_bottom - scroll <= body_h - 19.0,
            "bottom Restart and Apply button visible when focused on ZRAM (bottom={}, scroll={}, body_h={})",
            restart_bottom,
            scroll,
            body_h
        );

        // Also test when Speaker Tuning follows Restart and Apply (the standard layout on all boards).
        let mut with_speaker = items.clone();
        with_speaker.push(item(ItemId::None, T::AudioTuningSection.get(Language::ZhCn), ItemValue::Section));
        with_speaker.push(item(
            ItemId::None,
            T::AudioBoostBar.get(Language::ZhCn),
            ItemValue::AudioGainBar {
                summary: "+10 dB · 高增益".into(),
                labels: vec!["0".into(), "+2".into(), "+4".into(), "+6".into(), "+8".into(), "+10".into(), "+12".into()],
                fraction: 5.0 / 6.0,
                warn_from: Some(4.0 / 6.0),
                warn: true,
                bypassed: false,
            },
        ));
        with_speaker.push(item(ItemId::AudioBoostMax, T::AudioBoostMax.get(Language::ZhCn), ItemValue::Choice("+10 dB".into())));
        with_speaker.push(item(
            ItemId::None,
            T::AudioTuningWarnTitle.get(Language::ZhCn),
            ItemValue::Notice {
                body: T::AudioTuningWarnBody.get(Language::ZhCn).into(),
                tone: NoticeTone::Danger,
            },
        ));
        let (ws_layouts, ws_total) = compute_split_layouts(&mut p, &app, &with_speaker, card_w, false, false);
        let ws_zram_idx = with_speaker.iter().position(|i| i.id == ItemId::Zram).unwrap();
        let ws_restart_idx = with_speaker.iter().position(|i| i.id == ItemId::RestartPerf).unwrap();
        let ws_restart_bottom = ws_layouts[ws_restart_idx].y + ws_layouts[ws_restart_idx].h;
        let ws_scroll = split_scroll_target(&with_speaker, &ws_layouts, ws_zram_idx, 0.0, body_h, ws_total);
        assert!(ws_layouts[ws_zram_idx].y - ws_scroll >= 12.0);
        assert!(
            ws_restart_bottom - ws_scroll <= body_h - 19.0,
            "Restart and Apply stays visible when Speaker Tuning follows below (bottom={}, scroll={}, body_h={})",
            ws_restart_bottom,
            ws_scroll,
            body_h
        );

        // Also test when Reset is absent (restored to defaults while booted overclocked).
        let mut no_reset = items;
        no_reset.remove(reset_idx);
        let (layouts, total) = compute_split_layouts(&mut p, &app, &no_reset, card_w, false, false);
        let zram_idx = no_reset.iter().position(|i| i.id == ItemId::Zram).unwrap();
        let restart_bottom = layouts[no_reset.len() - 1].y + layouts[no_reset.len() - 1].h;
        let scroll = split_scroll_target(&no_reset, &layouts, zram_idx, 0.0, body_h, total);
        assert!(layouts[zram_idx].y - scroll >= 12.0);
        assert!(restart_bottom - scroll <= body_h - 19.0);

        // Also test when bottom CTA is Save Settings with unsaved changes notice (and Speaker Tuning below).
        let mut save_items = no_reset;
        let last = save_items.len() - 1;
        save_items[last - 1] = item(
            ItemId::None,
            T::PerfUnsavedOverclockTitle.get(Language::ZhCn),
            ItemValue::Notice {
                body: T::PerfUnsavedOverclockBody.get(Language::ZhCn).into(),
                tone: NoticeTone::Danger,
            },
        );
        save_items[last] = item(ItemId::PerfSave, T::PerfSave.get(Language::ZhCn), ItemValue::Button);
        save_items.push(item(ItemId::None, T::AudioTuningSection.get(Language::ZhCn), ItemValue::Section));
        save_items.push(item(ItemId::AudioBoostMax, T::AudioBoostMax.get(Language::ZhCn), ItemValue::Choice("+8 dB".into())));
        let (layouts, total) = compute_split_layouts(&mut p, &app, &save_items, card_w, false, false);
        let zram_idx = save_items.iter().position(|i| i.id == ItemId::Zram).unwrap();
        let save_idx = save_items.iter().position(|i| i.id == ItemId::PerfSave).unwrap();
        let save_bottom = layouts[save_idx].y + layouts[save_idx].h;
        let scroll = split_scroll_target(&save_items, &layouts, zram_idx, 0.0, body_h, total);
        assert!(layouts[zram_idx].y - scroll >= 12.0);
        assert!(save_bottom - scroll <= body_h - 19.0);

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn zram_hint_fits_without_truncation_on_640x480() {
        let mut p = Painter::new(Fonts::new(std::iter::empty()), Theme::default());
        let prefix = std::env::temp_dir().join(format!("gizlet-settings-zram-{}", std::process::id()));
        let mut app = App::with_prefix(prefix.clone(), None);
        let card_w = 640.0 - LEFT_W - 1.0 - RIGHT_PAD_X * 2.0;
        let inner_w = (card_w - ROW_PAD_X * 2.0 - 60.0).max(80.0);
        for language in [Language::ZhCn, Language::En] {
            app.settings.language = language;
            let body = app.t(T::ZramBody);
            let unwrapped = p.wrap(body, inner_w, SMALL, Weight::Regular);
            let zram_item = Item {
                id: ItemId::Zram,
                label: app.t(T::ZramToggle).into(),
                value: ItemValue::Toggle(false),
            };
            let (_h, lines) = row_height_and_lines(&mut p, &app, &zram_item, card_w);
            assert_eq!(
                lines.len(),
                unwrapped.len(),
                "ZRAM body for {language:?} truncated at {} lines (wanted {})",
                lines.len(),
                unwrapped.len()
            );
            assert!(
                lines.len() <= 4,
                "ZRAM body for {language:?} exceeded 4 lines: {}",
                lines.len()
            );
            let wifi_ps_body = app.t(T::WifiPowerSaveBody);
            let wifi_ps_unwrapped = p.wrap(wifi_ps_body, inner_w, SMALL, Weight::Regular);
            let wifi_ps_item = Item {
                id: ItemId::WifiPowerSave,
                label: app.t(T::WifiPowerSaveToggle).into(),
                value: ItemValue::Toggle(true),
            };
            let (_wh, wifi_ps_lines) = row_height_and_lines(&mut p, &app, &wifi_ps_item, card_w);
            assert_eq!(
                wifi_ps_lines.len(),
                wifi_ps_unwrapped.len(),
                "Wi-Fi power save body for {language:?} truncated at {} lines (wanted {})",
                wifi_ps_lines.len(),
                wifi_ps_unwrapped.len()
            );
            assert!(
                wifi_ps_lines.len() <= 4,
                "Wi-Fi power save body for {language:?} exceeded 4 lines: {}",
                wifi_ps_lines.len()
            );
            let gpu_body = app.t(T::GpuDriverBody);
            let gpu_unwrapped = p.wrap(gpu_body, (card_w - ROW_PAD_X * 2.0).max(80.0), SMALL, Weight::Regular);
            let gpu_item = Item {
                id: ItemId::GpuDriver,
                label: app.t(T::GpuDriverChoice).into(),
                value: ItemValue::Choice(app.t(T::GpuDriverG31).into()),
            };
            let (_gh, glines) = row_height_and_lines(&mut p, &app, &gpu_item, card_w);
            assert_eq!(
                glines.len(),
                gpu_unwrapped.len(),
                "GPU driver body for {language:?} truncated at {} lines (wanted {})",
                glines.len(),
                gpu_unwrapped.len()
            );
            assert!(
                glines.len() <= 4,
                "GPU driver body for {language:?} exceeded 4 lines: {}",
                glines.len()
            );
            for (title_tok, notice_body, tone) in [
                (T::FreqRestartTitle, T::FreqRestartBody, NoticeTone::Warn),
                (T::FreqRestartOverclockTitle, T::FreqRestartBody, NoticeTone::Danger),
                (T::FreqRestartTitle, T::ZramRestartBody, NoticeTone::Info),
                (T::FreqRestartTitle, T::GpuDriverRestartBody, NoticeTone::Info),
                (T::FreqRestartTitle, T::PerfRestartBody, NoticeTone::Warn),
                (T::FreqRestartOverclockTitle, T::PerfRestartBody, NoticeTone::Danger),
                (T::FreqActiveOverclockTitle, T::FreqActiveOverclockBody, NoticeTone::Danger),
                (T::PerfUnsavedTitle, T::PerfUnsavedRestartBody, NoticeTone::Info),
                (T::PerfUnsavedTitle, T::PerfUnsavedBody, NoticeTone::Info),
                (T::PerfUnsavedOverclockTitle, T::PerfUnsavedOverclockBody, NoticeTone::Danger),
                (T::AudioTuningWarnTitle, T::AudioTuningWarnBody, NoticeTone::Danger),
                (T::ZramToggle, T::ZramNeedsReflash, NoticeTone::Info),
            ] {
                let extra = if tone == NoticeTone::Danger { NOTICE_DANGER_EXTRA_LEFT } else { 0.0 };
                let wrap_w = (card_w - 2.0 * NOTICE_PAD_X - extra).max(0.0);
                let nb = notice_body.get(language);
                let nu = p.wrap(nb, wrap_w, SMALL, Weight::Regular);
                let (_nh, nlines) = notice_layout(&mut p, title_tok.get(language), nb, tone, card_w);
                assert_eq!(
                    nlines.len(),
                    nu.len(),
                    "Performance notice {notice_body:?} ({tone:?}) for {language:?} truncated at {} (wanted {})",
                    nlines.len(),
                    nu.len()
                );
                if tone == NoticeTone::Danger {
                    let title_str = title_tok.get(language);
                    assert!(
                        p.measure(title_str, SMALL, Weight::Bold) <= (wrap_w - 21.0) + 0.5,
                        "Danger notice title {title_tok:?} ({language:?}) clips next to badge: {title_str}"
                    );
                }
            }
            for about_tok in [
                T::FreqAbout,
                T::AudioTuningAbout,
                T::WifiPowerSaveForcedCast,
                T::WifiPowerSaveForcedLan,
                T::WifiPowerSaveForcedBoth,
            ] {
                let about = about_tok.get(language);
                let about_u = p.wrap(about, (card_w - 2.0 * NOTICE_PAD_X).max(0.0), SMALL, Weight::Regular);
                let (_ah, alines) = notice_layout(&mut p, about, "", NoticeTone::Info, card_w);
                assert_eq!(
                    alines.len(),
                    about_u.len(),
                    "{about_tok:?} for {language:?} truncated at {} (wanted {})",
                    alines.len(),
                    about_u.len()
                );
            }
        }
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn homepod_airplay_hint_fits_without_truncation_on_640x480() {
        let mut p = Painter::new(Fonts::new(std::iter::empty()), Theme::default());
        let card_w = 640.0 - LEFT_W - 1.0 - RIGHT_PAD_X * 2.0;
        let inner_w = (card_w - 2.0 * NOTICE_PAD_X).max(0.0);
        for language in [Language::ZhCn, Language::En] {
            let title = T::AirPlayAudioHomePodHint.get(language);
            let body = T::AirPlayAudioHomePodHintBody.get(language);
            let unwrapped = p.wrap(body, inner_w, SMALL, Weight::Regular);
            let (_h, lines) = notice_layout(&mut p, title, body, NoticeTone::Info, card_w);
            assert_eq!(
                lines.len(),
                unwrapped.len(),
                "HomePod hint body for {language:?} truncated at {} lines (wanted {})",
                lines.len(),
                unwrapped.len()
            );
            assert!(lines.len() <= 5);
        }
    }
}
