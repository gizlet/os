//! Wi-Fi Transfer: the QR code, address and access code to connect with,
//! then who is connected and what moves, and the question before an install.

use super::{chrome, ease_out, Ui};
use crate::app::App;
use crate::i18n::{human_size, T};
use crate::transfer::{Moving, Pending, Phase};
use gizlet_launcher::apps::Kind;
use gizlet_launcher::files::fs::{Place, PlaceId};
use gizlet_launcher::files::Direction;
use rayui::icons;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::{alpha, mix, rgb};

const M: f32 = chrome::MARGIN;

pub fn draw(ui: &mut Ui, p: &mut Painter, app: &App) {
    let pal = p.colors();
    chrome::page_title(p, app.t(T::Transfer));
    chrome::status(p, app);
    let t = &app.transfer;
    let asking = t.asking();
    let installing = t.installing.as_ref().map(|(pending, _)| pending);
    match &t.phase {
        Phase::Offline => notice(p, app, Notice::Offline),
        Phase::Starting => notice(p, app, Notice::Starting),
        Phase::Failed(reason) => notice(p, app, Notice::Failed(reason)),
        Phase::Running => match &t.ready {
            Some(ready) if !ready.urls.is_empty() => {
                let link = ready.qr().unwrap_or_default();
                let address = ready.urls[0].trim_start_matches("http://").to_string();
                let local = ready.local.as_deref().map(|l| l.trim_start_matches("http://").to_string());
                let code = format!("{} {}", &ready.code[..3.min(ready.code.len())], ready.code.get(3..).unwrap_or(""));
                let qr = crate::qr::cached(&mut ui.transfer_qr, &link);
                if t.clients.is_empty() && t.moving.is_empty() {
                    waiting(p, app, qr, &address, local.as_deref(), &code);
                } else {
                    busy(p, app, qr, &address, &code);
                }
            }
            _ => notice(p, app, Notice::Offline),
        },
    }
    let hints: Vec<(&str, &str)> = if asking.is_some() {
        vec![("A", app.t(T::TransferInstall)), ("B", app.t(T::TransferDecline))]
    } else if installing.is_some() {
        Vec::new()
    } else {
        match &t.phase {
            Phase::Running if t.ready.as_ref().is_some_and(|r| !r.urls.is_empty()) => vec![("X", app.t(T::TransferReset)), ("B", app.t(T::Close))],
            Phase::Failed(_) => vec![("A", app.t(T::TransferRetry)), ("B", app.t(T::Back))],
            Phase::Offline | Phase::Running => vec![("A", app.t(T::TransferWifi)), ("B", app.t(T::Back))],
            Phase::Starting => vec![("B", app.t(T::Back))],
        }
    };
    chrome::hints(p, app, &hints);
    if let Some(pending) = asking {
        question(p, app, pending, false);
    } else if let Some(pending) = installing {
        question(p, app, pending, true);
    }
    let _ = pal;
}

enum Notice<'a> {
    Offline,
    Starting,
    Failed(&'a str),
}

/// A message in the middle of the page, with its icon.
fn notice(p: &mut Painter, app: &App, notice: Notice) {
    let pal = p.colors();
    let cx = p.w / 2.0;
    let top = chrome::TOP_H;
    let mid = top + (p.h - chrome::BOTTOM_H - top) / 2.0;
    let (title, body) = match notice {
        Notice::Offline => {
            icons::wifi(p, cx, mid - 70.0, 84.0, 0, alpha(pal.on_surface_variant, 0.8), alpha(pal.on_surface_variant, 0.35));
            p.line(cx - 34.0, mid - 106.0, cx + 34.0, mid - 38.0, 7.0, pal.error);
            (app.t(T::TransferOffline).to_string(), app.t(T::TransferOfflineBody).to_string())
        }
        Notice::Starting => {
            icons::spinner(p, cx, mid - 70.0, 30.0, 6.0, pal.primary);
            (app.t(T::TransferStarting).to_string(), String::new())
        }
        Notice::Failed(reason) => {
            icons::cross_circle(p, cx, mid - 70.0, 84.0, pal.error);
            (app.t(T::TransferFailed).to_string(), reason.to_string())
        }
    };
    p.text_center(&title, cx, mid + 6.0, 30.0, Weight::Display, pal.on_surface);
    let lines = p.wrap(&body, (p.w - M * 2.0).min(560.0), 21.0, Weight::Regular);
    for (i, line) in lines.iter().take(3).enumerate() {
        p.text_center(line, cx, mid + 46.0 + i as f32 * 30.0, 21.0, Weight::Regular, pal.on_surface_variant);
    }
}

/// Before anyone connects: a large QR code, the address and the code.
fn waiting(p: &mut Painter, app: &App, qr: Option<&crate::qr::Qr>, address: &str, local: Option<&str>, code: &str) {
    let pal = p.colors();
    let top = chrome::TOP_H + 4.0;
    let sub = p.fit(app.t(T::TransferSub), p.w - M * 2.0, 21.0, Weight::Regular);
    p.text_mid(&sub, M, top + 8.0, 21.0, Weight::Regular, pal.on_surface_variant);
    let side = (p.h - chrome::BOTTOM_H - top - 54.0).min(310.0);
    let qy = top + 34.0;
    if let Some(qr) = qr {
        qr.draw(p, M, qy, side);
    }
    let x = M + side + 44.0;
    let w = p.w - M - x;
    let mut y = qy + 14.0;
    p.text_mid(app.t(T::TransferAddress), x, y, 19.0, Weight::Bold, pal.faint);
    y += 34.0;
    let size = fit_size(p, address, w, 42.0, 26.0);
    p.text_mid(address, x, y, size, Weight::Display, pal.on_surface);
    if let Some(local) = local {
        y += 36.0;
        let line = p.fit(&T::TransferOr.fmt(app.lang(), &[local]), w, 21.0, Weight::Regular);
        p.text_mid(&line, x, y, 21.0, Weight::Regular, pal.on_surface_variant);
    }
    y += 54.0;
    p.text_mid(app.t(T::TransferCode), x, y, 19.0, Weight::Bold, pal.faint);
    y += 38.0;
    p.text_mid(code, x, y, 50.0, Weight::Display, pal.primary_bright);
    y += 54.0;
    places(p, app, x, y, w);
    let note = p.fit(app.t(T::TransferStops), w, 19.0, Weight::Regular);
    p.text_mid(&note, x, qy + side - 8.0, 19.0, Weight::Regular, pal.faint);
}

/// The places the browser sees, as chips.
fn places(p: &mut Painter, app: &App, x: f32, cy: f32, w: f32) {
    let pal = p.colors();
    let mut labels = vec![T::TransferHome.fmt(app.lang(), &[&app.current_profile_label()])];
    if cfg!(feature = "gizlet-os") && Place::new(PlaceId::Tf2, gizlet_launcher::files::link::TF2.into()).present() {
        labels.push(app.t(T::TransferTf2).to_string());
    }
    let mut cx = x;
    for label in labels {
        let label = p.fit(&label, w - (cx - x) - 28.0, 19.0, Weight::Regular);
        let lw = p.measure(&label, 19.0, Weight::Regular) + 28.0;
        if cx + lw > x + w {
            break;
        }
        p.rect(cx, cy - 17.0, lw, 34.0, 17.0, pal.surface_variant);
        p.text_mid(&label, cx + 14.0, cy, 19.0, Weight::Regular, pal.on_surface);
        cx += lw + 10.0;
    }
}

/// The largest size up to `max` at which `text` fits `w`, down to `min`.
fn fit_size(p: &mut Painter, text: &str, w: f32, max: f32, min: f32) -> f32 {
    let mut size = max;
    while size > min && p.measure(text, size, Weight::Display) > w {
        size -= 2.0;
    }
    size
}

/// With browsers connected: a small code to connect more, who is connected, and what moves.
fn busy(p: &mut Painter, app: &App, qr: Option<&crate::qr::Qr>, address: &str, code: &str) {
    let pal = p.colors();
    let t = &app.transfer;
    let top = chrome::TOP_H + 12.0;
    let side = 168.0;
    if let Some(qr) = qr {
        qr.draw(p, M, top, side);
    }
    let address = p.fit(address, side + 20.0, 20.0, Weight::Bold);
    p.text_mid(&address, M, top + side + 24.0, 20.0, Weight::Bold, pal.on_surface_variant);
    p.text_mid(app.t(T::TransferCode), M, top + side + 54.0, 18.0, Weight::Regular, pal.faint);
    p.text_mid(code, M, top + side + 84.0, 30.0, Weight::Display, pal.primary_bright);

    let x = M + side + 40.0;
    let w = p.w - M - x;
    let mut y = top + 14.0;
    if !t.clients.is_empty() {
        let names: Vec<&str> = t.clients.iter().map(|c| c.agent.as_str()).collect();
        let who = T::TransferConnected.fmt(app.lang(), &[&names.join(", ")]);
        let who = p.fit(&who, w - 24.0, 21.0, Weight::Regular);
        p.circle(x + 6.0, y, 6.0, pal.success);
        p.circle(x + 6.0, y, 11.0, alpha(pal.success, 0.18));
        p.text_mid(&who, x + 24.0, y, 21.0, Weight::Regular, pal.on_surface);
    }
    y += 26.0;
    let card_h = 138.0;
    p.rect(x, y, w, card_h, 18.0, pal.surface);
    match t.current() {
        Some(moving) => transfer_card(p, app, moving, x + 20.0, y, w - 40.0),
        None => {
            p.text_center(app.t(T::TransferWaiting), x + w / 2.0, y + card_h / 2.0, 22.0, Weight::Regular, pal.on_surface_variant);
        }
    }
    y += card_h + 26.0;
    let (files, bytes) = t.clients.iter().fold((0, 0), |(f, b), c| (f + c.queued_files, b + c.queued_bytes));
    let others = t.moving.len().saturating_sub(1) as u64;
    if files + others > 0 {
        let line = T::TransferQueued.fmt(app.lang(), &[&(files + others).to_string(), &human_size(bytes)]);
        p.text_mid(&line, x, y, 19.0, Weight::Regular, pal.on_surface_variant);
        y += 34.0;
    }
    let bottom = p.h - chrome::BOTTOM_H - 12.0;
    if !t.received.is_empty() && y + 40.0 < bottom {
        p.text_mid(app.t(T::TransferRecent), x, y, 18.0, Weight::Bold, pal.faint);
        y += 30.0;
        for received in &t.received {
            if y + 14.0 > bottom {
                break;
            }
            icons::check(p, x + 10.0, y, 22.0, pal.success);
            let dest = destination(app, received.place, &received.path);
            let dest = p.fit(&dest, w * 0.45, 17.0, Weight::Regular);
            let dw = p.measure(&dest, 17.0, Weight::Regular);
            p.text_right(&dest, x + w, y, 17.0, Weight::Regular, pal.faint);
            let name = received.path.rsplit('/').next().unwrap_or(&received.path);
            let name = p.fit(name, w - dw - 50.0, 20.0, Weight::Regular);
            p.text_mid(&name, x + 30.0, y, 20.0, Weight::Regular, pal.on_surface);
            y += 32.0;
        }
    }
}

/// Where a path is, as people read it: the place and the folders.
fn destination(app: &App, place: PlaceId, path: &str) -> String {
    let label = app.t(if place == PlaceId::Home { T::TransferHomeShort } else { T::TransferTf2 });
    let folders: Vec<&str> = path.split('/').collect();
    let folders = &folders[..folders.len().saturating_sub(1)];
    std::iter::once(label).chain(folders.iter().copied()).collect::<Vec<_>>().join(" / ")
}

fn transfer_card(p: &mut Painter, app: &App, moving: &Moving, x: f32, y: f32, w: f32) {
    let pal = p.colors();
    let tr = &moving.transfer;
    let name = tr.path.rsplit('/').next().unwrap_or(&tr.path);
    let name = p.fit(name, w, 25.0, Weight::Bold);
    p.text_mid(&name, x, y + 32.0, 25.0, Weight::Bold, pal.on_surface);
    let dest = destination(app, tr.place, &tr.path);
    let line = match tr.dir {
        Direction::Up => T::TransferUpTo.fmt(app.lang(), &[&dest]),
        Direction::Down => T::TransferDownFrom.fmt(app.lang(), &[&dest]),
    };
    let line = p.fit(&line, w, 19.0, Weight::Regular);
    p.text_mid(&line, x, y + 62.0, 19.0, Weight::Regular, pal.on_surface_variant);
    let frac = if tr.total > 0 { (tr.done as f32 / tr.total as f32).clamp(0.0, 1.0) } else { 0.0 };
    p.rect(x, y + 84.0, w, 10.0, 5.0, mix(pal.surface, pal.background_bottom, 0.6));
    if frac > 0.0 {
        p.rect(x, y + 84.0, (w * frac).max(10.0), 10.0, 5.0, pal.primary);
    }
    let nums = format!("{} / {}", human_size(tr.done), human_size(tr.total));
    p.text_mid(&nums, x, y + 116.0, 19.0, Weight::Regular, pal.on_surface);
    if moving.speed > 1.0 {
        let left = tr.total.saturating_sub(tr.done) as f64 / moving.speed;
        let eta = if left >= 90.0 {
            T::TransferEtaMin.fmt(app.lang(), &[&((left / 60.0).round() as u64).to_string()])
        } else {
            T::TransferEtaSec.fmt(app.lang(), &[&(left.ceil() as u64).max(1).to_string()])
        };
        let rate = format!("{}/s · {eta}", human_size(moving.speed as u64));
        p.text_right(&rate, x + w, y + 116.0, 19.0, Weight::Regular, pal.on_surface_variant);
    }
}

/// The question before installing a package a browser sent, or its progress.
fn question(p: &mut Painter, app: &App, pending: &Pending, installing: bool) {
    let pal = p.colors();
    p.rect(0.0, 0.0, p.w, p.h - chrome::BOTTOM_H, 0.0, alpha(pal.scrim, 0.9));
    let m = &pending.manifest;
    let name = m.name_for(app.lang_code()).to_string();
    let service = m.kind() == Kind::Service;
    let w = 600.0f32.min(p.w - 80.0);
    let pad = 30.0;
    let warn = if service { p.wrap(&T::StoreServiceConfirm.fmt(app.lang(), &[&name]), w - pad * 2.0, 19.0, Weight::Regular) } else { Vec::new() };
    let h = 284.0 + warn.len() as f32 * 27.0;
    let x = (p.w - w) / 2.0;
    let y = ((p.h - chrome::BOTTOM_H - h) / 2.0).max(chrome::TOP_H * 0.5);
    p.shadow(x, y, w, h, 22.0, 24.0, 1.0);
    p.rect(x, y, w, h, 22.0, pal.surface);

    let tile = 76.0;
    let color = m.rgb().map(|[r, g, b]| rgb(((r as u32) << 16) | ((g as u32) << 8) | b as u32)).unwrap_or(pal.primary);
    p.rect(x + pad, y + pad, tile, tile, 20.0, color);
    let initial: String = name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
    p.text_center(&initial, x + pad + tile / 2.0, y + pad + tile / 2.0, 38.0, Weight::Display, rgb(0xffffff));
    let tx = x + pad + tile + 20.0;
    let tw = x + w - pad - tx;
    let title = if installing { T::TransferInstalling.fmt(app.lang(), &[&name]) } else { T::TransferInstallTitle.fmt(app.lang(), &[&name]) };
    let title = p.fit(&title, tw, 27.0, Weight::Display);
    p.text_mid(&title, tx, y + pad + 22.0, 27.0, Weight::Display, pal.on_surface);
    let kind = app.t(match m.kind() {
        Kind::Service => T::StoreService,
        Kind::App if m.category.as_deref() == Some("game") => T::StoreGame,
        _ => T::StoreApp,
    });
    let meta = format!("{kind} · {} · {}", m.version, human_size(pending.size));
    let meta = p.fit(&meta, tw, 19.0, Weight::Regular);
    p.text_mid(&meta, tx, y + pad + 54.0, 19.0, Weight::Regular, pal.on_surface_variant);
    let id = p.fit(&m.id, tw, 16.0, Weight::Regular);
    p.text_mid(&id, tx, y + pad + 76.0, 16.0, Weight::Regular, pal.faint);

    let mut ly = y + pad + tile + 30.0;
    let from = if pending.agent.is_empty() { app.t(T::TransferInstallFromAny).to_string() } else { T::TransferInstallFrom.fmt(app.lang(), &[&pending.agent]) };
    let from = p.fit(&from, w - pad * 2.0, 19.0, Weight::Regular);
    p.text_mid(&from, x + pad, ly, 19.0, Weight::Regular, pal.on_surface);
    ly += 26.0;
    let path = format!("{} / {}", app.t(if pending.request.place == PlaceId::Home { T::TransferHomeShort } else { T::TransferTf2 }), pending.request.path.replace('/', " / "));
    let path = p.fit(&path, w - pad * 2.0, 17.0, Weight::Regular);
    p.text_mid(&path, x + pad, ly, 17.0, Weight::Regular, pal.faint);
    ly += 12.0;
    for line in &warn {
        ly += 27.0;
        p.text_mid(line, x + pad, ly, 19.0, Weight::Regular, pal.warning);
    }

    let by = y + h - pad - 50.0;
    if installing {
        icons::spinner(p, x + w / 2.0 - 90.0, by + 25.0, 14.0, 4.0, pal.primary);
        p.text_mid(app.t(T::TransferInstallingShort), x + w / 2.0 - 64.0, by + 25.0, 22.0, Weight::Regular, pal.on_surface_variant);
        return;
    }
    let bw = (w - pad * 2.0 - 14.0) / 2.0;
    let pulse = 0.5 + 0.5 * ease_out(((app.time * 1.6).sin() as f32 + 1.0) / 2.0);
    p.rect(x + pad, by, bw, 50.0, 14.0, pal.primary);
    p.outline(x + pad - 4.0, by - 4.0, bw + 8.0, 58.0, 17.0, 3.0, alpha(pal.primary_bright, 0.5 + 0.3 * pulse));
    button(p, app, "A", app.t(T::TransferInstall), x + pad + bw / 2.0, by + 25.0, pal.on_primary, pal.primary);
    p.rect(x + pad + bw + 14.0, by, bw, 50.0, 14.0, pal.surface_variant);
    button(p, app, "B", app.t(T::TransferDecline), x + pad + bw * 1.5 + 14.0, by + 25.0, pal.on_surface, pal.surface_variant);
}

/// A button's glyph and label, centered on (cx, cy).
fn button(p: &mut Painter, app: &App, glyph: &str, label: &str, cx: f32, cy: f32, ink: rayui::ffi::Color, fill: rayui::ffi::Color) {
    let g = chrome::glyph(app, glyph);
    let lw = p.measure(label, 22.0, Weight::Bold);
    let total = 28.0 + 10.0 + lw;
    let left = cx - total / 2.0;
    icons::button_glyph(p, g, left + 14.0, cy, 14.0, ink, fill);
    p.text_mid(label, left + 38.0, cy, 22.0, Weight::Bold, ink);
}
