//! Settings: categories in a sidebar, the focused category's rows beside it.

use super::chrome::{self, BOTTOM_H, MARGIN, TOP_H};
use super::home::{comfort_focus, focus_ring, scroll_indicator};
use super::{approach, Ui};
use crate::app::{App, Category, Item, ItemId, ItemValue, Page};
use crate::i18n::T;
use crate::settings::{Layout, Theme};
use rayui::ffi::Color;
use rayui::icons;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::{alpha, mix, rgb};

const SIDEBAR_W: f32 = 330.0;
const CAT_H: f32 = 62.0;
/// The shortest a category's row gets; with more categories the sidebar scrolls.
const MIN_CAT_H: f32 = 48.0;
/// How far the sidebar fades out at an edge with more categories beyond it.
const SIDEBAR_FADE: f32 = 40.0;
/// The arrow marking an edge of the sidebar with more categories beyond it.
const SCROLL_MARK_W: f32 = 44.0;
const SCROLL_MARK_H: f32 = 32.0;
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

fn row_height(p: &mut Painter, app: &App, item: &Item, w: f32) -> f32 {
    match &item.value {
        ItemValue::Slider(_) if app.settings.layout == Layout::Comfort => 96.0,
        ItemValue::Section => 54.0,
        ItemValue::Notice { body } if !body.is_empty() => 86.0 + body_lines(p, body, w).len() as f32 * BODY_LINE,
        ItemValue::Notice { .. } => 70.0 + notice_lines(p, &item.label, w).len().saturating_sub(1) as f32 * 30.0,
        ItemValue::Bar { .. } => 96.0,
        ItemValue::Toggle(_) => ROW_H + swap_hint(p, app, item, w).map_or(0.0, |lines| 4.0 + lines.len().saturating_sub(1) as f32 * 23.0),
        _ => ROW_H,
    }
}

fn category_icon(p: &mut Painter, cat: Category, cx: f32, cy: f32, s: f32, c: Color, hole: Color) {
    if p.fonts.has_phosphor() {
        let glyph = match cat {
            Category::Network => '\u{edde}',
            Category::Wifi => '\u{e4ea}',
            Category::Ssh => '\u{eae8}',
            Category::Display => '\u{e472}',
            Category::Sound => '\u{e44a}',
            Category::Battery => '\u{e0c2}',
            Category::Controls => '\u{e26e}',
            Category::Language => '\u{e288}',
            Category::Time => '\u{e19a}',
            Category::Storage => '\u{e29e}',
            Category::System => '\u{e610}',
            Category::Account => '\u{e4c4}',
            Category::Store => '\u{e416}',
            Category::Profiles => '\u{e4c2}',
            Category::Printers => '\u{e3dc}',
        };
        p.phosphor(glyph, cx, cy, s * 1.15, Weight::Bold, c);
        return;
    }
    match cat {
        Category::Network => icons::network(p, cx, cy, s, c),
        Category::Wifi => icons::wifi(p, cx, cy + s * 0.04, s, 4, c, c),
        Category::Ssh => icons::terminal(p, cx, cy, s, c, hole),
        Category::Display => icons::sun(p, cx, cy, s, c),
        Category::Sound => icons::speaker(p, cx, cy, s, c),
        Category::Battery => icons::battery(p, cx - s * 0.42, cy, s * 0.42, 70, false, c, c),
        Category::Controls => icons::gamepad(p, cx, cy, s * 1.1, c, hole),
        Category::Language => icons::globe(p, cx, cy, s, c),
        Category::Time => icons::clock(p, cx, cy, s, c),
        Category::Storage => icons::storage(p, cx, cy, s, c, hole),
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

    if app.settings.layout == Layout::Comfort {
        if !in_content {
            comfort_categories(ui, p, app, dt);
            return;
        }
        p.text_mid(app.t(T::Settings), MARGIN, 27.0, 17.0, Weight::Bold, pal.on_surface_variant);
        p.text_mid(app.t(app.focused_category().title()), MARGIN, 59.0, 32.0, Weight::Display, pal.on_surface);
        chrome::status(p, app);
    } else {
        sidebar(ui, p, app, dt, in_content);
    }
    let cat = app.focused_category();
    let items = app.settings_items(cat);
    let sel = focus.item.min(items.len().saturating_sub(1));
    rows(ui, p, app, &items, in_content.then_some(sel), dt);

    let mut hints = vec![("B", app.t(T::Back))];
    if in_content {
        match items.get(sel).map(|i| (&i.id, &i.value)) {
            Some((ItemId::StoreCancel(_), _)) => hints.push(("A", app.t(T::StoreCancelDownload))),
            Some((_, ItemValue::Slider(_))) | Some((ItemId::Theme | ItemId::Layout | ItemId::SleepAfter | ItemId::PrintPaper, _)) => hints.push(("←→", app.t(T::Change))),
            Some((ItemId::None, _)) | None => {}
            Some((ItemId::WifiNetwork(_), ItemValue::Network { status: Some(_), .. })) => {
                hints.push(("X", app.t(T::WifiForget)));
                hints.push(("A", app.t(T::Select)));
            }
            _ => hints.push(("A", app.t(T::Select))),
        }
        if cat == Category::Wifi && matches!(app.snapshot.as_ref().map(|s| &s.wifi), Some(Ok(w)) if w.on && w.adapter) {
            hints.insert(1, ("Y", app.t(T::Refresh)));
        }
    } else {
        hints.push(("A", app.t(T::Select)));
    }
    chrome::hints(p, app, &hints);
}

fn sidebar(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32, in_content: bool) {
    let pal = p.colors();
    let side_bg = if pal.dark { alpha(rgb(0x000000), 0.16) } else { alpha(rgb(0xffffff), 0.5) };
    p.rect(0.0, 0.0, SIDEBAR_W, p.h - BOTTOM_H, 0.0, side_bg);
    chrome::page_title(p, app.t(T::Settings));
    chrome::status(p, app);

    let list_top = TOP_H + 14.0;
    let view = p.h - BOTTOM_H - 6.0 - list_top;
    let count = app.categories().len() as f32;
    // The categories close up to fit above the hints, down to the shortest
    // row; past that the sidebar scrolls, keeping a neighbor of the focus in view.
    let cat_h = CAT_H.min(view / count).max(MIN_CAT_H);
    let total = cat_h * count;
    let focus_y = app.focus.category as f32 * cat_h;
    let mut scroll_target = ui.sidebar_scroll;
    if focus_y - cat_h < scroll_target {
        scroll_target = focus_y - cat_h;
    }
    if focus_y + cat_h * 2.0 > scroll_target + view {
        scroll_target = focus_y + cat_h * 2.0 - view;
    }
    scroll_target = scroll_target.clamp(0.0, (total - view).max(0.0));
    let target_y = list_top + focus_y;
    if ui.sidebar_y == 0.0 {
        ui.sidebar_y = target_y;
        ui.sidebar_scroll = scroll_target;
    } else {
        ui.sidebar_y = approach(ui.sidebar_y, target_y, 22.0, dt);
        ui.sidebar_scroll = approach(ui.sidebar_scroll, scroll_target, 22.0, dt);
    }
    let scroll = ui.sidebar_scroll;
    // Categories fade toward an edge with more of them beyond it.
    let (above, below) = ((scroll / cat_h).min(1.0), ((total - view - scroll) / cat_h).clamp(0.0, 1.0));
    let fade = |cy: f32| {
        let top = ((cy - list_top) / SIDEBAR_FADE).clamp(0.0, 1.0);
        let bottom = ((list_top + view - cy) / SIDEBAR_FADE).clamp(0.0, 1.0);
        (1.0 - above * (1.0 - top)) * (1.0 - below * (1.0 - bottom))
    };
    let hl_x = MARGIN * 0.5;
    let hl_w = SIDEBAR_W - MARGIN * 0.5 - 18.0;
    let hl_y = ui.sidebar_y - scroll;
    p.push_clip(rayui::geom::Rect::new(0.0, list_top, SIDEBAR_W, view));
    if in_content {
        p.rect(hl_x, hl_y + 4.0, hl_w, cat_h - 8.0, 12.0, alpha(pal.surface_variant, 0.6));
    } else {
        p.rect(hl_x, hl_y + 4.0, hl_w, cat_h - 8.0, 12.0, pal.surface_variant);
        p.rect(hl_x + 8.0, hl_y + 18.0, 5.0, cat_h - 36.0, 2.5, p.focus_color());
    }
    for (i, cat) in app.categories().iter().enumerate() {
        let cy = list_top + i as f32 * cat_h + cat_h / 2.0 - scroll;
        if cy + cat_h < list_top || cy - cat_h > list_top + view {
            continue;
        }
        let selected = i == app.focus.category;
        let c = alpha(match (selected, in_content) {
            (true, true) => pal.primary,
            (true, false) => pal.on_surface,
            _ => pal.on_surface_variant,
        }, fade(cy));
        let hole = if selected { pal.surface_variant } else { mix(pal.background_top, pal.background_bottom, 0.4) };
        category_icon(p, *cat, hl_x + 44.0, cy, 26.0, c, hole);
        let weight = if selected { Weight::Bold } else { Weight::Regular };
        p.text_mid(app.t(cat.title()), hl_x + 76.0, cy, 24.0, weight, c);
    }
    // Arrows at the edges with more categories beyond them, right of the names.
    let mark_x = hl_x + hl_w - SCROLL_MARK_W / 2.0 - 10.0;
    for (shown, up, y) in [(above, true, list_top + cat_h / 2.0), (below, false, list_top + view - cat_h / 2.0)] {
        if shown <= 0.0 {
            continue;
        }
        p.rect(mark_x - SCROLL_MARK_W / 2.0, y - SCROLL_MARK_H / 2.0, SCROLL_MARK_W, SCROLL_MARK_H, SCROLL_MARK_H / 2.0, alpha(pal.surface_variant, 0.95 * shown));
        icons::chevron_v(p, mark_x, y, 26.0, up, alpha(pal.on_surface, shown));
    }
    p.pop_clip();
}

fn category_group(category: Category) -> T {
    match category {
        Category::Network | Category::Wifi | Category::Ssh => T::SettingsConnection,
        Category::Display | Category::Sound | Category::Battery | Category::Controls => T::SettingsDevice,
        Category::Profiles => T::SettingsFamily,
        _ => T::SettingsGeneral,
    }
}

fn category_summary(app: &App, category: Category) -> Option<String> {
    let snapshot = app.snapshot.as_ref();
    match category {
        Category::Network => snapshot?.ip(),
        Category::Wifi => snapshot?.wifi.as_ref().ok()?.link.ssid.clone(),
        Category::Ssh => {
            let running = snapshot?.ssh.as_ref().ok()?.running;
            Some(app.t(if running { T::SshRunning } else { T::SshStopped }).into())
        }
        Category::Display => {
            let theme = app.t(if app.settings.theme == Theme::Dark { T::ThemeDark } else { T::ThemeLight });
            Some(format!("{theme}  ·  {}", app.t(T::LayoutComfort)))
        }
        Category::Sound => Some(format!("{:.0}%", *snapshot?.volume.as_ref().ok()? * 100.0)),
        Category::Battery if app.settings.battery_percent => Some(format!("{}%", snapshot?.battery.as_ref().ok()?.percent)),
        Category::Profiles => Some(app.current_profile_label()),
        _ => None,
    }
}

fn comfort_categories(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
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
    let scroll = ui.sidebar_scroll.max(target + 68.0 - view).min(target - 10.0).clamp(0.0, (offset - view).max(0.0));
    ui.sidebar_scroll = approach(ui.sidebar_scroll.min((offset - view).max(0.0)), scroll, 22.0, dt);
    p.push_clip(rayui::geom::Rect::new(0.0, top, p.w, view));
    for (index, (category, heading, offset)) in positions.into_iter().enumerate() {
        let y = top + offset - ui.sidebar_scroll;
        if y + 66.0 < top || y - 34.0 > top + view {
            continue;
        }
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
        if focused {
            comfort_focus(p, MARGIN, y + 3.0, width, 60.0, 16.0);
        }
        let cy = y + 33.0;
        let fill = mix(if focused { pal.surface_variant } else { pal.surface }, color, 0.15);
        p.rect(MARGIN + 12.0, cy - 21.0, 42.0, 42.0, 11.0, fill);
        category_icon(p, category, MARGIN + 33.0, cy, 23.0, color, fill);
        let label = p.fit(app.t(category.title()), width * 0.48 - 72.0, 23.0, Weight::Bold);
        p.text_mid(&label, MARGIN + 70.0, cy, 23.0, Weight::Bold, pal.on_surface);
        let right = p.w - MARGIN;
        if let Some(summary) = category_summary(app, category) {
            let value = p.fit(&summary, width * 0.48 - 40.0, 21.0, Weight::Regular);
            p.text_right(&value, right - 42.0, cy, 21.0, Weight::Regular, pal.on_surface_variant);
        }
        icons::chevron(p, right - 20.0, cy, 17.0, true, pal.on_surface_variant);
    }
    p.pop_clip();
    ui.settings_scroll = 0.0;
    scroll_indicator(p, top, view, ui.sidebar_scroll, offset);
    chrome::hints(p, app, &[("B", app.t(T::Back)), ("A", app.t(T::Open))]);
}

pub fn details(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    let status_left = chrome::status(p, app);
    let title = match app.page() {
        Page::ProfileDetails => app.edited_profile_label(),
        Page::AppDetails if app.selected_app().is_some_and(|package| app.library_page(package) == Page::Games) => app.t(T::Games).into(),
        Page::AppDetails => app.t(T::Apps).into(),
        _ => app.t(T::Services).into(),
    };
    let title = p.fit(&title, status_left - MARGIN - 24.0, 34.0, Weight::Display);
    chrome::page_title(p, &title);
    let items = app.detail_items();
    let mut hints = vec![("B", app.t(T::Back))];
    let focused = items.get(app.focus.item).filter(|item| item.focusable());
    rows(ui, p, app, &items, focused.map(|_| app.focus.item), dt);
    if focused.is_some_and(|item| item.id != ItemId::None) {
        hints.push(("A", app.t(T::Select)));
    }
    chrome::hints(p, app, &hints);
}

fn rows(ui: &mut Ui, p: &mut Painter, app: &App, items: &[Item], selected: Option<usize>, dt: f32) {
    let comfort = app.settings.layout == Layout::Comfort;
    let full_width = matches!(app.page(), Page::ServiceDetails | Page::AppDetails | Page::ProfileDetails) || comfort;
    let clip_left = if full_width { 0.0 } else { SIDEBAR_W };
    let left = if full_width { MARGIN } else { SIDEBAR_W + 40.0 };
    let right = p.w - MARGIN;
    let width = right - left;
    let top = TOP_H + 10.0;
    let bottom = p.h - BOTTOM_H - 6.0;

    let mut ys = Vec::with_capacity(items.len());
    let mut y = 0.0;
    for item in items {
        ys.push(y);
        y += row_height(p, app, item, width);
    }
    let total = y;
    let mut target = 0.0;
    if let Some(sel) = selected.filter(|&index| index < items.len()) {
        target = ui.settings_scroll;
        let heading = if sel > 0 && items[sel - 1].value == ItemValue::Section { sel - 1 } else { sel };
        let fy = ys[heading];
        let fb = ys.get(sel + 1).copied().unwrap_or(total);
        let view = bottom - top;
        if fy - target < 0.0 {
            target = fy;
        }
        if fb - target > view {
            target = fb - view;
        }
        target = target.clamp(0.0, (total - view).max(0.0));
    }
    ui.settings_scroll = approach(ui.settings_scroll, target, 18.0, dt);
    let key = if full_width { 3 } else { 4 + app.focus.category as u8 };
    let pop = ui.list_pop.update((key, selected.unwrap_or(usize::MAX)), dt);

    p.push_clip(rayui::geom::Rect::new(clip_left, top - 6.0, p.w - clip_left, bottom - top + 12.0));
    if comfort && app.page() == Page::Settings && app.focused_category() == Category::Display {
        p.rect(left - 6.0, top - ui.settings_scroll, width + 12.0, total, 20.0, p.theme.colors.surface);
        let help = p.wrap(app.t(T::LayoutComfortBody), width - PAD * 2.0, 19.0, Weight::Regular);
        for (index, line) in help.iter().enumerate() {
            p.text(line, left + PAD, top + total + 16.0 + index as f32 * 25.0, 19.0, Weight::Regular, p.theme.colors.on_surface_variant);
        }
    }
    for (i, item) in items.iter().enumerate() {
        let y = top + ys[i] - ui.settings_scroll;
        let h = row_height(p, app, item, width);
        if y > bottom + 20.0 || y + h < top - 20.0 {
            continue;
        }
        let focused = selected == Some(i) && item.focusable();
        draw_row(p, app, item, left, y, width, h, focused, pop);
    }
    p.pop_clip();
    if comfort {
        scroll_indicator(p, top, bottom - top, ui.settings_scroll, total);
    }
}

fn draw_row(p: &mut Painter, app: &App, item: &Item, x: f32, y: f32, w: f32, h: f32, focused: bool, pop: f32) {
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
                let lines = notice_lines(p, &item.label, w);
                let first = y + 6.0 + card_h / 2.0 - lines.len().saturating_sub(1) as f32 * 15.0;
                for (index, line) in lines.iter().enumerate() {
                    p.text_mid(line, x + PAD, first + index as f32 * 30.0, size, Weight::Regular, pal.on_surface_variant);
                }
                return;
            }
            let iy = y + 6.0 + 38.0;
            p.circle(x + PAD + 16.0, iy, 16.0, alpha(pal.warning, 0.2));
            p.text_center("!", x + PAD + 16.0, iy, 24.0, Weight::Bold, pal.warning);
            p.text_mid(&item.label, x + PAD + 46.0, iy, 24.0, Weight::Bold, pal.on_surface);
            for (i, line) in body_lines(p, body, w).iter().enumerate() {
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
        _ => {}
    }

    let comfort = app.settings.layout == Layout::Comfort;
    if focused && comfort {
        comfort_focus(p, x, y + 5.0, w, h - 10.0, 14.0);
    } else if focused {
        p.rect(x, y + 3.0, w, h - 6.0, 14.0, pal.surface_variant);
        focus_ring(p, x + 6.0, y + 9.0, w - 12.0, h - 18.0, 8.0, pop * 0.5 - 3.0);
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
            let c = if matches!(item.id, ItemId::WifiDisconnect | ItemId::PackageUninstall(_)) { pal.error } else { pal.primary };
            p.text_mid(&item.label, label_x, cy, size, Weight::Bold, c);
            icons::chevron(p, right - 8.0, cy, 22.0, true, alpha(pal.on_surface_variant, 0.8));
        }
        ItemValue::Toggle(on) => {
            if let Some(lines) = swap_hint(p, app, item, w) {
                // The explanation under the label, wrapped, when it does not fit beside it.
                p.text_mid(&item.label, label_x, y + 24.0, size, Weight::Regular, pal.on_surface);
                for (index, line) in lines.iter().enumerate() {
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
        ItemValue::Slider(v) if comfort => {
            let track_y = y + 65.0;
            let position = (right - label_x) * v;
            p.text_mid(&item.label, label_x, y + 32.0, size, Weight::Regular, pal.on_surface);
            p.text_right(&format!("{:.0}%", v * 100.0), right, y + 32.0, size, Weight::Bold, pal.primary);
            p.rect(label_x, track_y - 5.0, right - label_x, 10.0, 5.0, pal.outline);
            p.rect(label_x, track_y - 5.0, position, 10.0, 5.0, pal.primary);
            p.circle(label_x + position, track_y, 13.0, if focused { p.focus_color() } else { pal.on_surface });
        }
        ItemValue::Slider(v) => {
            p.text_mid(&item.label, label_x, cy, size, Weight::Regular, pal.on_surface);
            let bw = (w * 0.42).min(340.0);
            let bx = right - bw;
            p.text_right(&format!("{}%", (v * 100.0).round() as i32), bx - 18.0, cy, 23.0, Weight::Regular, pal.on_surface_variant);
            p.rect(bx, cy - 4.0, bw, 8.0, 4.0, alpha(pal.outline, 0.9));
            p.rect(bx, cy - 4.0, bw * v, 8.0, 4.0, pal.primary);
            let kx = bx + bw * v;
            p.circle(kx, cy, if focused { 14.0 } else { 11.0 }, if focused { p.focus_color() } else { pal.on_surface });
            p.circle(kx, cy, 5.0, pal.surface_variant);
        }
        ItemValue::Radio(selected) => {
            let weight = if *selected { Weight::Bold } else { Weight::Regular };
            p.text_mid(&item.label, label_x, cy, size, weight, pal.on_surface);
            if *selected {
                icons::check(p, right - 12.0, cy, 24.0, pal.primary);
            }
        }
        ItemValue::Choice(v) if comfort && matches!(item.id, ItemId::Theme | ItemId::Layout) => {
            let keys = if item.id == ItemId::Theme { [T::ThemeDark, T::ThemeLight] } else { [T::LayoutCompact, T::LayoutComfort] };
            let options = keys.map(|key| app.t(key));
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
            p.text_mid(v, right - 22.0 - vw, cy, size, Weight::Bold, pal.primary);
            if focused {
                icons::chevron(p, right - vw - 40.0, cy, 18.0, false, pal.on_surface_variant);
                icons::chevron(p, right - 6.0, cy, 18.0, true, pal.on_surface_variant);
            }
        }
        ItemValue::Network { signal, secured, status } => {
            let bars = 1 + (signal / 26).min(3);
            icons::wifi(p, label_x + 14.0, cy, 26.0, bars, pal.on_surface, alpha(pal.on_surface, 0.22));
            let name_x = label_x + 44.0;
            let mut name_right = right;
            if *secured {
                icons::lock(p, right - 10.0, cy, 20.0, pal.on_surface_variant);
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
        _ => {}
    }
}

fn switch(p: &Painter, x: f32, cy: f32, on: bool) {
    let pal = p.colors();
    let (w, h) = (54.0, 30.0);
    p.rect(x, cy - h / 2.0, w, h, h / 2.0, if on { pal.primary } else { mix(pal.outline, pal.on_surface_variant, 0.35) });
    let kx = if on { x + w - h / 2.0 } else { x + h / 2.0 };
    p.circle(kx, cy, h / 2.0 - 4.0, rgb(0xffffff));
}
