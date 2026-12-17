//! Settings: the categories in groups, each with its current value; the
//! open category's rows across the screen under its title.

use super::chrome::{self, BOTTOM_H, MARGIN, TOP_H};
use super::home::{focus_card, scroll_indicator};
use super::{approach, Ui};
use crate::app::{App, Category, Item, ItemId, ItemValue, Page};
use crate::i18n::T;
use crate::settings::Theme;
use crate::system::{DeviceKind, LinkKind};
use rayui::ffi::Color;
use rayui::icons;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::{alpha, mix, rgb};

const ROW_H: f32 = 66.0;
const PAD: f32 = 22.0;
const BODY_SIZE: f32 = 21.0;
const BODY_LINE: f32 = 30.0;

fn body_lines(p: &mut Painter, body: &str, w: f32) -> Vec<String> {
    p.wrap(body, w - PAD * 2.0 - 46.0, BODY_SIZE, Weight::Regular).into_iter().take(5).collect()
}

/// A notice's message, wrapped to the card.
fn notice_lines(p: &mut Painter, label: &str, w: f32) -> Vec<String> {
    p.wrap(label, w - PAD * 2.0, 24.0, Weight::Regular)
}

/// The Swap A/B explanation, wrapped under its label when it does not fit
/// beside it; None when it fits there.
fn swap_hint(p: &mut Painter, app: &App, item: &Item, w: f32) -> Option<Vec<String>> {
    if item.id != ItemId::SwapAb {
        return None;
    }
    let hint = app.t(T::SwapAbBody);
    let lw = p.measure(&item.label, 24.0, Weight::Regular);
    let beside = w - PAD * 2.0 - 54.0 - 20.0 - lw - 16.0;
    (p.measure(hint, 19.0, Weight::Regular) > beside).then(|| p.wrap(hint, w - PAD * 2.0 - 54.0 - 20.0, 18.0, Weight::Regular))
}

/// Precomputed layout for a single settings row so height calculation and
/// text wrapping run ONCE per row instead of 3× per frame.
struct RowLayout {
    y: f32,
    h: f32,
    lines: Vec<String>,
    /// True when `SwapAb` wrapped its hint beneath its label (`lines` non-empty).
    swap_wrapped: bool,
}

fn layout_row(p: &mut Painter, app: &App, item: &Item, w: f32, y: f32) -> RowLayout {
    match &item.value {
        ItemValue::Slider(_) | ItemValue::Bar { .. } => RowLayout { y, h: 96.0, lines: Vec::new(), swap_wrapped: false },
        ItemValue::FreqRange { .. } => RowLayout { y, h: 108.0, lines: Vec::new(), swap_wrapped: false },
        ItemValue::Section => RowLayout { y, h: 54.0, lines: Vec::new(), swap_wrapped: false },
        ItemValue::Notice { body } if !body.is_empty() => {
            let lines = body_lines(p, body, w);
            let h = 86.0 + lines.len() as f32 * BODY_LINE;
            RowLayout { y, h, lines, swap_wrapped: false }
        }
        ItemValue::Notice { .. } => {
            let lines = notice_lines(p, &item.label, w);
            let h = 70.0 + lines.len().saturating_sub(1) as f32 * 30.0;
            RowLayout { y, h, lines, swap_wrapped: false }
        }
        ItemValue::Toggle(_) => {
            if let Some(lines) = swap_hint(p, app, item, w) {
                let h = ROW_H + 4.0 + lines.len().saturating_sub(1) as f32 * 23.0;
                RowLayout { y, h, lines, swap_wrapped: true }
            } else {
                RowLayout { y, h: ROW_H, lines: Vec::new(), swap_wrapped: false }
            }
        }
        _ => RowLayout { y, h: ROW_H, lines: Vec::new(), swap_wrapped: false },
    }
}

fn category_icon(p: &mut Painter, cat: Category, cx: f32, cy: f32, s: f32, c: Color, hole: Color) {
    if p.fonts.has_phosphor() {
        let glyph = match cat {
            Category::Network => '\u{edde}',
            Category::Nets => '\u{e288}',
            Category::Wifi => '\u{e4ea}',
            Category::Bluetooth => '\u{e0da}',
            Category::Ssh => '\u{eae8}',
            Category::Display => '\u{e472}',
            Category::Sound => '\u{e44a}',
            Category::Battery => '\u{e0c2}',
            Category::Controls => '\u{e26e}',
            Category::Usb => '\u{e956}',
            Category::Language => '\u{e288}',
            Category::Time => '\u{e19a}',
            Category::Storage => '\u{e29e}',
            Category::AssetsScan => '\u{e30c}',
            Category::System => '\u{e610}',
            Category::Account => '\u{e4c4}',
            Category::Store => '\u{e470}',
            Category::Profiles => '\u{e4c2}',
            Category::Printers => '\u{e3dc}',
        };
        p.phosphor(glyph, cx, cy, s * 1.15, Weight::Bold, c);
        return;
    }
    match cat {
        Category::Network => icons::network(p, cx, cy, s, c),
        Category::Nets => icons::globe(p, cx, cy, s, c),
        Category::Wifi => icons::wifi(p, cx, cy + s * 0.04, s, 4, c, c),
        Category::Bluetooth => bluetooth_glyph(p, cx, cy, s, c),
        Category::Ssh => icons::terminal(p, cx, cy, s, c, hole),
        Category::Display => icons::sun(p, cx, cy, s, c),
        Category::Sound => icons::speaker(p, cx, cy, s, c),
        Category::Battery => icons::battery(p, cx - s * 0.42, cy, s * 0.42, 70, false, c, c),
        Category::Controls => icons::gamepad(p, cx, cy, s * 1.1, c, hole),
        Category::Usb => usb_glyph(p, cx, cy, s, c),
        Category::Language => icons::globe(p, cx, cy, s, c),
        Category::Time => icons::clock(p, cx, cy, s, c),
        Category::Storage => icons::storage(p, cx, cy, s, c, hole),
        Category::AssetsScan => icons::storage(p, cx, cy, s, c, hole),
        Category::System => icons::chip(p, cx, cy, s, c, hole),
        Category::Account => icons::logo(p, cx, cy, s * 0.9, c, hole),
        Category::Store => icons::globe(p, cx, cy, s, c),
        Category::Profiles => icons::person(p, cx, cy, s, c),
        Category::Printers => icons::printer(p, cx, cy, s, c, hole),
    }
}

pub fn draw(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    let pal = p.colors();
    let focus = app.focus.clone();
    let in_content = focus.in_content;

    if !in_content {
        categories(ui, p, app, dt);
        return;
    }
    if app.remote.qr {
        remote_qr(ui, p, app);
        return;
    }
    p.text_mid(app.t(T::Settings), MARGIN, 27.0, 17.0, Weight::Bold, pal.on_surface_variant);
    p.text_mid(app.t(app.focused_category().title()), MARGIN, 59.0, 32.0, Weight::Display, pal.on_surface);
    chrome::status(p, app);
    let cat = app.focused_category();
    ui.ensure_settings_items(app, cat);
    let items = &ui.settings_items_cache.items;
    let sel = focus.item.min(items.len().saturating_sub(1));
    rows(&mut ui.settings_scroll, p, app, items, in_content.then_some(sel), dt);

    let mut hints = vec![("B", app.t(T::Back))];
    if in_content {
        match items.get(sel).map(|i| (&i.id, &i.value)) {
            Some((ItemId::StoreCancel(_), _)) => hints.push(("A", app.t(T::StoreCancelDownload))),
            Some((ItemId::AssetsScanCancel, _)) => hints.push(("A", app.t(T::AssetsScanCancel))),
            Some((_, ItemValue::Slider(_)))
            | Some((
                ItemId::Theme
                | ItemId::SleepAfter
                | ItemId::SleepAfterCharging
                | ItemId::PrintPaper
                | ItemId::CastQuality
                | ItemId::CastAudioMode
                | ItemId::RgbLedMode
                | ItemId::RgbLedColor,
                _,
            )) => {
                hints.push(("←→", app.t(T::Change)))
            }
            Some((ItemId::None, _)) | None => {}
            Some((ItemId::WifiNetwork(_), ItemValue::Network { status: Some(_), .. })) => {
                hints.push(("X", app.t(T::WifiForget)));
                hints.push(("A", app.t(T::Select)));
            }
            Some((ItemId::BtNearby(_), _)) => hints.push(("A", app.t(T::BtPair))),
            _ => hints.push(("A", app.t(T::Select))),
        }
        if cat == Category::Wifi && matches!(app.snapshot.as_ref().map(|s| &s.wifi), Some(Ok(w)) if w.on && w.adapter) {
            hints.insert(1, ("Y", app.t(T::Refresh)));
        }
        if cat == Category::Bluetooth && app.bt_adapter_present() {
            hints.insert(1, ("Y", app.t(T::Search)));
        }
        if cat == Category::Usb {
            hints.insert(1, ("Y", app.t(T::Refresh)));
        }
        if cat == Category::Nets && app.store.account.is_some() {
            hints.insert(1, ("Y", app.t(T::Refresh)));
            if app.lan.is_connected() {
                let x_label = if app.lan.show_peers { T::LanBackToGateways } else { T::LanPeers };
                hints.insert(2, ("X", app.t(x_label)));
            }
        }
        if cat == Category::Display && !app.cast.is_casting() && !app.cast.is_connecting() && !app.cast.scanning {
            hints.insert(1, ("X", app.t(T::CastScan)));
        }
    } else {
        hints.push(("A", app.t(T::Select)));
    }
    chrome::hints(p, app, &hints);
}

fn category_group(category: Category) -> T {
    match category {
        Category::Network | Category::Nets | Category::Wifi | Category::Bluetooth | Category::Ssh => T::SettingsConnection,
        Category::Display | Category::Sound | Category::Battery | Category::Controls | Category::Usb => T::SettingsDevice,
        Category::Profiles => T::SettingsFamily,
        _ => T::SettingsGeneral,
    }
}

fn category_summary(app: &App, category: Category) -> Option<String> {
    let snapshot = app.snapshot.as_ref();
    match category {
        Category::Network => {
            let snap = snapshot?;
            if snap.usb_internet() && !snap.network.iter().any(|l| l.kind == LinkKind::Wifi) {
                return Some(
                    snap.active_usb_device_port()
                        .and_then(|u| u.relay_host.as_deref())
                        .map(|host| format!("USB · {host}"))
                        .unwrap_or_else(|| app.t(T::LinkUsbSharing).into()),
                );
            }
            snap.ip()
        }
        Category::Nets => {
            if app.lan.is_connected() {
                let name = app.lan.status.gateway_name.as_deref().unwrap_or("LAN");
                match app.lan.status.ipv4.as_deref() {
                    Some(ip) => Some(format!("{name} · {ip}")),
                    None => Some(name.to_string()),
                }
            } else if matches!(app.lan.status.state.as_str(), "connecting" | "reconnecting") {
                Some(app.t(T::LanConnecting).into())
            } else {
                None
            }
        }
        Category::Wifi => snapshot?.wifi.as_ref().ok()?.link.ssid.clone(),
        Category::Bluetooth => snapshot?.bluetooth.as_ref().ok()?.summary_name().map(str::to_string),
        Category::Ssh => {
            let usb_on = snapshot.is_some_and(crate::system::Snapshot::any_usb_device);
            let web = app.t(if app.remote.running() { T::RemoteWebOn } else { T::RemoteWebOff });
            let base = match snapshot.and_then(|s| s.ssh.as_ref().ok()) {
                Some(ssh) => format!("{web} · {}", app.t(if ssh.running { T::RemoteSshOn } else { T::RemoteSshOff })),
                None => web.into(),
            };
            Some(if usb_on { format!("USB · {base}") } else { base })
        }
        Category::Display => Some(
            app.cast
                .active_device()
                .map(|dev| dev.name.clone())
                .unwrap_or_else(|| app.t(if app.settings.theme == Theme::Dark { T::ThemeDark } else { T::ThemeLight }).into()),
        ),
        Category::Sound => Some(format!("{:.0}%", *snapshot?.volume.as_ref().ok()? * 100.0)),
        Category::Battery if app.settings.battery_percent => Some(format!("{}%", snapshot?.battery.as_ref().ok()?.percent)),
        Category::Controls if app.rgb_leds_available => Some(app.rgb_leds_summary()),
        Category::Usb => {
            if snapshot.is_some_and(crate::system::Snapshot::any_usb_device) {
                return Some(app.t(T::UsbDeviceSection).into());
            }
            let usb = &snapshot?.usb;
            match usb.len() {
                0 => None,
                1 => Some(usb[0].display_name()),
                n => Some(T::UsbCount.fmt(app.lang(), &[&n.to_string()])),
            }
        }
        Category::AssetsScan => {
            use gizlet_launcher::local_assets::jobs::{ScanJob, ScanJobState, ScanPhase};
            if let Some(ScanJob {
                state:
                    ScanJobState::Running {
                        phase,
                        files_visited,
                        matches_found,
                        ..
                    },
                ..
            }) = app.asset_scan_job()
            {
                let text = match phase {
                    ScanPhase::SyncingRules => app.t(T::AssetsScanSummarySyncing).to_string(),
                    ScanPhase::IndexingFiles => T::AssetsScanSummaryRunning.fmt(
                        app.lang(),
                        &[&crate::app::format_count(*files_visited)],
                    ),
                    ScanPhase::Matching => T::AssetsScanSummaryMatching.fmt(
                        app.lang(),
                        &[&matches_found.to_string()],
                    ),
                };
                Some(text)
            } else {
                let (vols, files, games) = app.asset_index_summary();
                if vols == 0 {
                    None
                } else if files > 0 {
                    Some(T::AssetsScanSummaryFilesGames.fmt(
                        app.lang(),
                        &[&crate::app::format_count(files), &games.to_string()],
                    ))
                } else {
                    Some(T::AssetsScanSummaryShort.fmt(
                        app.lang(),
                        &[&vols.to_string(), &games.to_string()],
                    ))
                }
            }
        }
        Category::Profiles => Some(app.current_profile_label()),
        _ => None,
    }
}

/// The categories, grouped under headings, the focused one in a card.
fn categories(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    let pal = p.colors();
    chrome::page_title(p, app.t(T::Settings));
    chrome::status(p, app);
    let top = TOP_H;
    let view = p.h - BOTTOM_H - top;
    let width = p.w - MARGIN * 2.0;
    let mut group = None;
    let mut offset = 0.0;
    let mut positions = Vec::new();
    for &category in app.categories() {
        let next = category_group(category);
        let heading = group != Some(next);
        if heading {
            offset += 34.0;
            group = Some(next);
        }
        positions.push((category, heading, offset));
        offset += 66.0;
    }
    let target = positions[app.focus.category].2;
    let scroll = ui.categories_scroll.max(target + 68.0 - view).min(target - 10.0).clamp(0.0, (offset - view).max(0.0));
    ui.categories_scroll = approach(ui.categories_scroll.min((offset - view).max(0.0)), scroll, 22.0, dt);
    p.push_clip(rayui::geom::Rect::new(0.0, top, p.w, view));
    let has_phosphor = p.fonts.has_phosphor();
    let mut visible = Vec::with_capacity(positions.len());
    for (index, (category, heading, offset)) in positions.into_iter().enumerate() {
        let y = top + offset - ui.categories_scroll;
        if y + 66.0 < top || y - 34.0 > top + view {
            continue;
        }
        visible.push((index, category, heading, y));
    }
    let right = p.w - MARGIN;
    // Pass 1 (shapes only): focus card, icon backdrop squares, chevrons, and vector fallback icons.
    for &(index, category, _, y) in &visible {
        let group = category_group(category);
        let color = match group {
            T::SettingsConnection => pal.primary,
            T::SettingsDevice => pal.warning,
            T::SettingsFamily => pal.success,
            _ => pal.on_surface,
        };
        let focused = index == app.focus.category;
        if focused {
            focus_card(p, MARGIN, y + 3.0, width, 60.0, 16.0);
        }
        let cy = y + 33.0;
        let fill = mix(if focused { pal.surface_variant } else { pal.surface }, color, 0.15);
        p.rect(MARGIN + 12.0, cy - 21.0, 42.0, 42.0, 11.0, fill);
        if !has_phosphor {
            category_icon(p, category, MARGIN + 33.0, cy, 23.0, color, fill);
        }
        icons::chevron(p, right - 20.0, cy, 17.0, true, pal.on_surface_variant);
    }
    // Pass 2 (font atlas only): headings, Phosphor icons, labels, and summaries.
    for &(index, category, heading, y) in &visible {
        let group = category_group(category);
        if heading {
            p.text_mid(app.t(group), MARGIN + 6.0, y - 15.0, 17.0, Weight::Bold, pal.on_surface_variant);
        }
        let color = match group {
            T::SettingsConnection => pal.primary,
            T::SettingsDevice => pal.warning,
            T::SettingsFamily => pal.success,
            _ => pal.on_surface,
        };
        let focused = index == app.focus.category;
        let cy = y + 33.0;
        if has_phosphor {
            let fill = mix(if focused { pal.surface_variant } else { pal.surface }, color, 0.15);
            category_icon(p, category, MARGIN + 33.0, cy, 23.0, color, fill);
        }
        let label = p.fit(app.t(category.title()), width * 0.48 - 72.0, 23.0, Weight::Bold);
        p.text_mid(&label, MARGIN + 70.0, cy, 23.0, Weight::Bold, pal.on_surface);
        if let Some(summary) = category_summary(app, category) {
            let value = p.fit(&summary, width * 0.48 - 40.0, 21.0, Weight::Regular);
            p.text_right(&value, right - 42.0, cy, 21.0, Weight::Regular, pal.on_surface_variant);
        }
    }
    p.pop_clip();
    ui.settings_scroll = 0.0;
    scroll_indicator(p, top, view, ui.categories_scroll, offset);
    chrome::hints(p, app, &[("B", app.t(T::Back)), ("A", app.t(T::Open))]);
}

pub fn details(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    let status_left = chrome::status(p, app);
    let title = match app.page() {
        Page::ProfileDetails => app.edited_profile_label(),
        Page::BtRemoteConfig => app.bt_remote_config_title(),
        Page::AppDetails if app.selected_app().is_some_and(|package| app.is_game(package)) => app.t(T::Games).into(),
        Page::AppDetails => app.t(T::Apps).into(),
        _ => app.t(T::Services).into(),
    };
    let title = p.fit(&title, status_left - MARGIN - 24.0, 34.0, Weight::Display);
    chrome::page_title(p, &title);
    let items = app.detail_items();
    let mut hints = vec![("B", app.t(T::Back))];
    let focused = items.get(app.focus.item).filter(|item| item.focusable());
    rows(&mut ui.settings_scroll, p, app, &items, focused.map(|_| app.focus.item), dt);
    if focused.is_some_and(|item| item.id != ItemId::None) {
        hints.push(("A", app.t(T::Select)));
    }
    chrome::hints(p, app, &hints);
}

fn rows(settings_scroll: &mut f32, p: &mut Painter, app: &App, items: &[Item], selected: Option<usize>, dt: f32) {
    let left = MARGIN;
    let right = p.w - MARGIN;
    let width = right - left;
    let top = TOP_H + 10.0;
    let bottom = p.h - BOTTOM_H - 6.0;

    let mut layouts = Vec::with_capacity(items.len());
    let mut y = 0.0;
    for item in items {
        let layout = layout_row(p, app, item, width, y);
        y += layout.h;
        layouts.push(layout);
    }
    let total = y;
    let mut target = 0.0;
    if let Some(sel) = selected.filter(|&index| index < items.len()) {
        target = *settings_scroll;
        let heading = if sel > 0 && items[sel - 1].value == ItemValue::Section { sel - 1 } else { sel };
        let fy = layouts[heading].y;
        let fb = layouts[sel].y + layouts[sel].h;
        let view = bottom - top;
        if fy - target < 0.0 {
            target = fy;
        }
        if fb - target > view {
            target = fb - view;
        }
        target = target.clamp(0.0, (total - view).max(0.0));
    }
    *settings_scroll = approach(*settings_scroll, target, 18.0, dt);

    p.push_clip(rayui::geom::Rect::new(0.0, top - 6.0, p.w, bottom - top + 12.0));
    for (i, (item, layout)) in items.iter().zip(&layouts).enumerate() {
        let y = top + layout.y - *settings_scroll;
        let h = layout.h;
        if y > bottom + 20.0 || y + h < top - 20.0 {
            continue;
        }
        let focused = selected == Some(i) && item.focusable();
        draw_row(p, app, item, layout, left, y, width, h, focused);
    }
    p.pop_clip();
    scroll_indicator(p, top, bottom - top, *settings_scroll, total);
}

fn draw_row(p: &mut Painter, app: &App, item: &Item, layout: &RowLayout, x: f32, y: f32, w: f32, h: f32, focused: bool) {
    let pal = p.colors();
    let cy = y + h / 2.0;
    let size = 24.0;

    match &item.value {
        ItemValue::Section => {
            p.text(&item.label, x + 4.0, y + h - 30.0, 22.0, Weight::Bold, pal.on_surface_variant);
            return;
        }
        ItemValue::Notice { body } => {
            let card_h = h - 14.0;
            p.rect(x, y + 6.0, w, card_h, 16.0, alpha(pal.surface, 0.8));
            if body.is_empty() {
                let first = y + 6.0 + card_h / 2.0 - layout.lines.len().saturating_sub(1) as f32 * 15.0;
                for (index, line) in layout.lines.iter().enumerate() {
                    p.text_mid(line, x + PAD, first + index as f32 * 30.0, size, Weight::Regular, pal.on_surface_variant);
                }
                return;
            }
            let iy = y + 6.0 + 38.0;
            p.circle(x + PAD + 16.0, iy, 16.0, alpha(pal.warning, 0.2));
            p.text_center("!", x + PAD + 16.0, iy, 24.0, Weight::Bold, pal.warning);
            p.text_mid(&item.label, x + PAD + 46.0, iy, 24.0, Weight::Bold, pal.on_surface);
            for (i, line) in layout.lines.iter().enumerate() {
                p.text(line, x + PAD + 46.0, iy + 24.0 + i as f32 * BODY_LINE, BODY_SIZE, Weight::Regular, pal.on_surface_variant);
            }
            return;
        }
        ItemValue::Busy => {
            icons::spinner(p, x + PAD + 10.0, cy, 11.0, 3.0, pal.primary);
            p.text_mid(&item.label, x + PAD + 34.0, cy, size, Weight::Regular, pal.on_surface_variant);
            return;
        }
        ItemValue::Bar { value, fraction, warn } => {
            let (lx, bw) = (x + PAD, w - PAD * 2.0);
            p.text_mid(&item.label, lx, y + 30.0, size, Weight::Regular, pal.on_surface);
            p.text_right(value, lx + bw, y + 30.0, size, Weight::Regular, pal.on_surface_variant);
            p.rect(lx, y + 56.0, bw, 14.0, 7.0, alpha(pal.outline, 0.9));
            let c = if *warn { pal.error } else { pal.primary };
            p.rect(lx, y + 56.0, (bw * fraction.clamp(0.0, 1.0)).max(14.0), 14.0, 7.0, c);
            return;
        }
        ItemValue::FreqRange { summary, opps_mhz, min_idx, max_idx, stock_max_idx, warn } => {
            let (lx, bw) = (x + PAD, w - PAD * 2.0);
            let accent = if *warn { pal.error } else { pal.primary };
            p.text_mid(&item.label, lx, y + 26.0, size, Weight::Regular, pal.on_surface);
            p.text_right(summary, lx + bw, y + 26.0, size, Weight::Bold, accent);
            let n = opps_mhz.len();
            if n >= 2 {
                let track_x = lx + 12.0;
                let track_w = (bw - 24.0).max(40.0);
                let track_y = y + 58.0;
                let step_x = |idx: usize| -> f32 {
                    track_x + track_w * (idx.min(n - 1) as f32 / (n - 1) as f32)
                };
                p.rect(track_x, track_y - 4.0, track_w, 8.0, 4.0, alpha(pal.outline, 0.9));
                if *stock_max_idx + 1 < n {
                    let oc_x = step_x(*stock_max_idx);
                    p.rect(oc_x, track_y - 4.0, (track_x + track_w - oc_x).max(0.0), 8.0, 4.0, alpha(pal.error, 0.25));
                }
                let x0 = step_x(*min_idx);
                let x1 = step_x(*max_idx);
                if x1 > x0 {
                    p.rect(x0, track_y - 4.0, x1 - x0, 8.0, 4.0, accent);
                }
                for (i, &mhz) in opps_mhz.iter().enumerate() {
                    let tx = step_x(i);
                    let is_end = i == *min_idx || i == *max_idx;
                    let inside = i >= *min_idx && i <= *max_idx;
                    let is_oc = i > *stock_max_idx;
                    let (r, dot_c) = if is_end {
                        (9.0, accent)
                    } else if inside {
                        (5.5, accent)
                    } else if is_oc {
                        (4.5, alpha(pal.error, 0.55))
                    } else {
                        (4.5, pal.outline)
                    };
                    p.circle(tx, track_y, r, dot_c);
                    let label = mhz.to_string();
                    let label_w = if is_end { Weight::Bold } else { Weight::Regular };
                    let label_c = if is_end {
                        if is_oc { pal.error } else { pal.on_surface }
                    } else if is_oc {
                        alpha(pal.error, 0.65)
                    } else {
                        pal.faint
                    };
                    let ly = y + 86.0;
                    if i == 0 {
                        p.text_mid(&label, lx, ly, 16.0, label_w, label_c);
                    } else if i + 1 == n {
                        p.text_right(&label, lx + bw, ly, 16.0, label_w, label_c);
                    } else {
                        p.text_center(&label, tx, ly, 16.0, label_w, label_c);
                    }
                }
            }
            return;
        }
        _ => {}
    }

    if focused {
        focus_card(p, x, y + 5.0, w, h - 10.0, 14.0);
    } else {
        p.rect(x + PAD, y + h - 1.0, w - PAD * 2.0, 1.0, 0.0, alpha(pal.outline, 0.6));
    }

    let label_x = x + PAD;
    let right = x + w - PAD;
    match &item.value {
        ItemValue::Info(value) | ItemValue::WideInfo(value) => {
            let lw = p.measure(&item.label, size, Weight::Regular);
            let available = (right - label_x - lw - 30.0).max(60.0);
            // A value too long for beside its label goes under it.
            if p.measure(value, size, Weight::Regular) > available {
                p.text_mid(&item.label, label_x, cy - 13.0, size, Weight::Regular, pal.on_surface);
                let value = p.fit(value, right - label_x, BODY_SIZE, Weight::Regular);
                p.text_right(&value, right, cy + 14.0, BODY_SIZE, Weight::Regular, pal.on_surface_variant);
            } else {
                p.text_mid(&item.label, label_x, cy, size, Weight::Regular, pal.on_surface);
                p.text_right(value, right, cy, size, Weight::Regular, pal.on_surface_variant);
            }
        }
        ItemValue::Button => {
            let c = if matches!(item.id, ItemId::WifiDisconnect | ItemId::PackageUninstall(_) | ItemId::ClearShared(_) | ItemId::CastDisconnect) {
                pal.error
            } else {
                pal.primary
            };
            p.text_mid(&item.label, label_x, cy, size, Weight::Bold, c);
            icons::chevron(p, right - 8.0, cy, 22.0, true, alpha(pal.on_surface_variant, 0.8));
        }
        ItemValue::Toggle(on) => {
            if layout.swap_wrapped {
                // The explanation under the label, wrapped, when it does not fit beside it.
                p.text_mid(&item.label, label_x, y + 24.0, size, Weight::Regular, pal.on_surface);
                for (index, line) in layout.lines.iter().enumerate() {
                    p.text_mid(line, label_x, y + 52.0 + index as f32 * 23.0, 18.0, Weight::Regular, pal.faint);
                }
            } else if item.id == ItemId::SwapAb {
                let lw = p.measure(&item.label, size, Weight::Regular);
                p.text_mid(&item.label, label_x, cy, size, Weight::Regular, pal.on_surface);
                p.text_mid(app.t(T::SwapAbBody), label_x + lw + 16.0, cy + 1.0, 19.0, Weight::Regular, pal.faint);
            } else {
                let label = p.fit(&item.label, right - label_x - 74.0, size, Weight::Regular);
                p.text_mid(&label, label_x, cy, size, Weight::Regular, pal.on_surface);
            }
            switch(p, right - 54.0, cy, *on);
        }
        // The track under the label, across the row.
        ItemValue::Slider(v) => {
            let track_y = y + 65.0;
            let position = (right - label_x) * v;
            p.text_mid(&item.label, label_x, y + 32.0, size, Weight::Regular, pal.on_surface);
            p.text_right(&format!("{:.0}%", v * 100.0), right, y + 32.0, size, Weight::Bold, pal.primary);
            p.rect(label_x, track_y - 5.0, right - label_x, 10.0, 5.0, pal.outline);
            p.rect(label_x, track_y - 5.0, position, 10.0, 5.0, pal.primary);
            p.circle(label_x + position, track_y, 13.0, if focused { p.focus_color() } else { pal.on_surface });
        }
        ItemValue::Radio(selected) => {
            let weight = if *selected { Weight::Bold } else { Weight::Regular };
            p.text_mid(&item.label, label_x, cy, size, weight, pal.on_surface);
            if *selected {
                icons::check(p, right - 12.0, cy, 24.0, pal.primary);
            }
        }
        // Dark and light side by side, Left and Right choosing one.
        ItemValue::Choice(v) if item.id == ItemId::Theme => {
            let options = [T::ThemeDark, T::ThemeLight].map(|key| app.t(key));
            let widths = options.map(|label| p.measure(label, 21.0, Weight::Bold) + 30.0);
            let left = right - widths[0] - widths[1] - 12.0;
            p.text_mid(&item.label, label_x, cy, size, Weight::Regular, pal.on_surface);
            p.rect(left, cy - 23.0, right - left, 46.0, 13.0, pal.background_bottom);
            let mut offset = left + 4.0;
            for (label, width) in options.into_iter().zip(widths) {
                let active = label == v;
                if active {
                    p.rect(offset, cy - 19.0, width, 38.0, 10.0, pal.surface_variant);
                }
                p.text_center(label, offset + width / 2.0, cy, 21.0, Weight::Bold, if active { pal.on_surface } else { pal.on_surface_variant });
                offset += width + 4.0;
            }
        }
        ItemValue::Choice(v) => {
            p.text_mid(&item.label, label_x, cy, size, Weight::Regular, pal.on_surface);
            let vw = p.measure(v, size, Weight::Bold);
            if matches!(item.id, ItemId::BtRemoteSlot(_)) {
                p.text_mid(v, right - 22.0 - vw, cy, size, Weight::Bold, pal.primary);
                icons::chevron(p, right - 6.0, cy, 18.0, true, alpha(pal.on_surface_variant, 0.8));
            } else {
                p.text_mid(v, right - 22.0 - vw, cy, size, Weight::Bold, pal.primary);
                if focused {
                    icons::chevron(p, right - vw - 40.0, cy, 18.0, false, pal.on_surface_variant);
                    icons::chevron(p, right - 6.0, cy, 18.0, true, pal.on_surface_variant);
                }
            }
        }
        ItemValue::Network { signal, secured, status } => {
            let bars = 1 + (signal / 26).min(3);
            if p.fonts.has_phosphor() {
                let glyph = match bars {
                    1 => '\u{e4f0}',
                    2 => '\u{e4ec}',
                    3 => '\u{e4ee}',
                    _ => '\u{e4ea}',
                };
                if bars < 4 {
                    p.phosphor('\u{e4ea}', label_x + 14.0, cy, 26.0, Weight::Bold, alpha(pal.on_surface, 0.22));
                }
                p.phosphor(glyph, label_x + 14.0, cy, 26.0, Weight::Bold, pal.on_surface);
            } else {
                icons::wifi(p, label_x + 14.0, cy, 26.0, bars, pal.on_surface, alpha(pal.on_surface, 0.22));
            }
            let name_x = label_x + 44.0;
            let mut name_right = right;
            if *secured {
                if p.fonts.has_phosphor() {
                    p.phosphor('\u{e2fa}', right - 10.0, cy, 21.0, Weight::Bold, pal.on_surface_variant);
                } else {
                    icons::lock(p, right - 10.0, cy, 20.0, pal.on_surface_variant);
                }
                name_right -= 30.0;
            }
            if let Some(s) = status {
                let c = if s == app.t(T::WifiConnected) { pal.success } else { pal.on_surface_variant };
                let sw = p.measure(s, 21.0, Weight::Regular);
                p.text_mid(s, name_right - sw, cy, 21.0, Weight::Regular, c);
                if s == app.t(T::WifiConnecting) {
                    icons::spinner(p, name_right - sw - 18.0, cy, 9.0, 2.5, pal.primary);
                    name_right -= 24.0;
                }
                name_right -= sw + 20.0;
            }
            let name = p.fit(&item.label, name_right - name_x, size, Weight::Regular);
            p.text_mid(&name, name_x, cy, size, Weight::Regular, pal.on_surface);
        }
        ItemValue::Bluetooth { kind, status, highlight, busy } => {
            bt_device_icon(p, *kind, label_x + 14.0, cy, 24.0, pal.on_surface, pal.surface);
            let name_x = label_x + 44.0;
            let mut name_right = right;
            if !status.is_empty() {
                let c = if *highlight { pal.success } else { pal.on_surface_variant };
                let sw = p.measure(status, 21.0, Weight::Regular);
                p.text_mid(status, name_right - sw, cy, 21.0, Weight::Regular, c);
                if *busy {
                    icons::spinner(p, name_right - sw - 18.0, cy, 9.0, 2.5, pal.primary);
                    name_right -= 24.0;
                }
                name_right -= sw + 20.0;
            }
            let name = p.fit(&item.label, (name_right - name_x).max(60.0), size, Weight::Regular);
            p.text_mid(&name, name_x, cy, size, Weight::Regular, pal.on_surface);
        }
        ItemValue::CastDevice { status, highlight, busy } => {
            let icon_bg = if focused { pal.surface_variant } else { pal.surface };
            let icon_fg = if *highlight { pal.primary } else { pal.on_surface };
            chrome::cast_glyph(p, label_x + 14.0, cy, 25.0, icon_fg, icon_bg);
            let name_x = label_x + 44.0;
            let mut name_right = right;
            if !status.is_empty() {
                let c = if *highlight { pal.success } else { pal.on_surface_variant };
                let sw = p.measure(status, 21.0, Weight::Regular);
                p.text_mid(status, name_right - sw, cy, 21.0, Weight::Regular, c);
                if *busy {
                    icons::spinner(p, name_right - sw - 18.0, cy, 9.0, 2.5, pal.primary);
                    name_right -= 24.0;
                }
                name_right -= sw + 20.0;
            }
            let name = p.fit(&item.label, (name_right - name_x).max(60.0), size, Weight::Regular);
            p.text_mid(&name, name_x, cy, size, Weight::Regular, pal.on_surface);
        }
        _ => {}
    }
}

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
                let glyph = match kind {
                    DeviceKind::Speaker => '\u{ea08}',
                    DeviceKind::Gamepad => '\u{e26e}',
                    DeviceKind::Keyboard => '\u{e2d8}',
                    _ => '\u{e0da}',
                };
                p.phosphor(glyph, cx, cy, s * 1.1, Weight::Bold, c);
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

fn switch(p: &Painter, x: f32, cy: f32, on: bool) {
    let pal = p.colors();
    let (w, h) = (54.0, 30.0);
    p.rect(x, cy - h / 2.0, w, h, h / 2.0, if on { pal.primary } else { mix(pal.outline, pal.on_surface_variant, 0.35) });
    let kx = if on { x + w - h / 2.0 } else { x + h / 2.0 };
    p.circle(kx, cy, h / 2.0 - 4.0, rgb(0xffffff));
}

/// Remote Connection's first address as a QR code over the whole screen,
/// big enough to scan from across a table.
fn remote_qr(ui: &mut Ui, p: &mut Painter, app: &App) {
    let pal = p.colors();
    p.rect(0.0, 0.0, p.w, p.h, 0.0, rgb(0x05060a));
    let addresses = app.remote_addresses();
    let Some(address) = addresses.first() else { return };
    let side = (p.h - BOTTOM_H - 170.0).min(p.w - 240.0);
    let (x, y) = ((p.w - side) / 2.0, 36.0);
    if let Some(code) = crate::qr::cached(&mut ui.remote_qr, address) {
        code.draw(p, x, y, side);
    }
    let shown = p.fit(address, p.w - MARGIN * 2.0, 28.0, Weight::Display);
    p.text_center(&shown, p.w / 2.0, y + side + 36.0, 28.0, Weight::Display, rgb(0xffffff));
    let scan = p.fit(app.t(T::RemoteScan), p.w - MARGIN * 2.0, 20.0, Weight::Regular);
    p.text_center(&scan, p.w / 2.0, y + side + 70.0, 20.0, Weight::Regular, pal.on_surface_variant);
    chrome::hints(p, app, &[("B", app.t(T::Close))]);
}
