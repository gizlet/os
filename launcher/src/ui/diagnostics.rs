//! Hardware diagnostics overview, telemetry, quick-jump launcher, and LED tester (`Page::Diagnostics`).

use super::chrome::{self, BOTTOM_H, MARGIN, TOP_H};
use super::home::{focus_card, scroll_indicator};
use super::{approach, Ui};
use crate::app::{App, DiagQuickJump};
use crate::i18n::T;
use gizlet_launcher::diagnostics::leds::LedInfo;
use gizlet_launcher::diagnostics::SystemHwTelemetry;
use rayui::geom::Rect;
use rayui::icons;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::alpha;

const CARD_H: f32 = 108.0;
const SECTION_H: f32 = 36.0;
const ROW_H: f32 = 50.0;

enum VisualRow<'a> {
    Section(&'a str),
    QuickJump(usize, DiagQuickJump),
    Led(usize, &'a LedInfo),
    Notice(&'a str),
}

impl<'a> VisualRow<'a> {
    fn height(&self) -> f32 {
        match self {
            Self::Section(_) => SECTION_H,
            Self::QuickJump(_, _) | Self::Led(_, _) => ROW_H,
            Self::Notice(_) => 58.0,
        }
    }

    fn interactive_index(&self) -> Option<usize> {
        match self {
            Self::QuickJump(idx, _) | Self::Led(idx, _) => Some(*idx),
            Self::Section(_) | Self::Notice(_) => None,
        }
    }
}

pub fn draw(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    chrome::page_title(p, app.t(T::HardwareDiagnosticsTitle));
    chrome::status(p, app);

    let x = MARGIN;
    let w = p.w - MARGIN * 2.0;
    let card_y = TOP_H + 4.0;
    draw_telemetry_card(p, app, app.diagnostics.telemetry.as_ref(), x, card_y, w);

    let list_top = card_y + CARD_H + 10.0;
    let list_bottom = p.h - BOTTOM_H - 6.0;
    let view_h = (list_bottom - list_top).max(80.0);

    let mut visual = Vec::new();
    visual.push(VisualRow::Section(app.t(T::DiagSectionQuick)));
    let mut focus_idx = 0usize;
    for &jump in DiagQuickJump::ALL {
        visual.push(VisualRow::QuickJump(focus_idx, jump));
        focus_idx += 1;
    }
    visual.push(VisualRow::Section(app.t(T::DiagSectionLeds)));
    if app.diagnostics.leds.is_empty() {
        visual.push(VisualRow::Notice(app.t(T::DiagNoLeds)));
    } else {
        for led in &app.diagnostics.leds {
            visual.push(VisualRow::Led(focus_idx, led));
            focus_idx += 1;
        }
    }

    let sel = app
        .diagnostics
        .focus
        .min(app.diagnostics.rows().len().saturating_sub(1));
    let mut offsets = Vec::with_capacity(visual.len());
    let mut total = 0.0_f32;
    let mut sel_bounds = None;
    for (i, item) in visual.iter().enumerate() {
        let h = item.height();
        if item.interactive_index() == Some(sel) {
            let top_idx = if i > 0 && matches!(visual[i - 1], VisualRow::Section(_)) {
                offsets[i - 1]
            } else {
                total
            };
            sel_bounds = Some((top_idx, total + h));
        }
        offsets.push(total);
        total += h;
    }

    let mut target = ui.diag_scroll;
    if let Some((fy, fb)) = sel_bounds {
        if fy - target < 0.0 {
            target = fy;
        }
        if fb - target > view_h {
            target = fb - view_h;
        }
    }
    target = target.clamp(0.0, (total - view_h).max(0.0));
    ui.diag_scroll = approach(ui.diag_scroll, target, 18.0, dt);

    p.push_clip(rayui::geom::Rect::new(
        0.0,
        list_top - 4.0,
        p.w,
        view_h + 8.0,
    ));
    for (row, &off) in visual.iter().zip(&offsets) {
        let ry = list_top + off - ui.diag_scroll;
        let rh = row.height();
        if ry > list_bottom + 12.0 || ry + rh < list_top - 12.0 {
            continue;
        }
        let focused = row.interactive_index() == Some(sel);
        draw_visual_row(p, app, row, Rect::new(x, ry, w, rh), focused);
    }
    p.pop_clip();
    scroll_indicator(p, list_top, view_h, ui.diag_scroll, total);

    chrome::hints(
        p,
        app,
        &[
            ("B", app.t(T::Back)),
            ("Y", app.t(T::DiagLedsRestore)),
            ("X", app.t(T::DiagLedsTestAll)),
            ("A", app.t(T::DiagToggleLed)),
        ],
    );
}

fn draw_telemetry_card(
    p: &mut Painter,
    app: &App,
    tel: Option<&SystemHwTelemetry>,
    x: f32,
    y: f32,
    w: f32,
) {
    let pal = p.colors();
    p.rect(x, y, w, CARD_H, 16.0, alpha(pal.surface, 0.88));
    p.outline(x, y, w, CARD_H, 16.0, 1.5, alpha(pal.outline, 0.72));

    let Some(tel) = tel else {
        p.text_mid(
            app.t(T::OtaReading),
            x + 18.0,
            y + CARD_H * 0.5,
            20.0,
            Weight::Regular,
            pal.on_surface_variant,
        );
        return;
    };

    let model = tel
        .model_raw
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| tel.board.short_name());
    let kernel = if tel.kernel.is_empty() {
        app.t(T::Unknown)
    } else {
        tel.kernel.as_str()
    };
    let line1 = p.fit(
        &format!("{model}  ·  {kernel}"),
        w - 36.0,
        20.0,
        Weight::Bold,
    );
    p.text_mid(
        &line1,
        x + 18.0,
        y + 23.0,
        20.0,
        Weight::Bold,
        pal.on_surface,
    );

    let compat = if tel.compatible.is_empty() {
        app.t(T::Unknown).to_string()
    } else {
        tel.compatible.join(", ")
    };
    let line2 = p.fit(
        &format!("{}: {compat}", app.t(T::DiagDtCompat)),
        w - 36.0,
        16.5,
        Weight::Regular,
    );
    p.text_mid(
        &line2,
        x + 18.0,
        y + 52.0,
        16.5,
        Weight::Regular,
        pal.on_surface_variant,
    );

    let cpu_s = if tel.cpu_freqs_mhz.is_empty() {
        "CPU --".into()
    } else {
        let max_mhz = tel.cpu_freqs_mhz.iter().copied().max().unwrap_or(0);
        format!("CPU {max_mhz} MHz")
    };
    let therm_s = if tel.thermals.is_empty() {
        format!("{} --", app.t(T::DiagThermal))
    } else {
        let parts: Vec<String> = tel
            .thermals
            .iter()
            .take(2)
            .map(|z| format!("{} {:.1}°C", z.name, z.temp_c))
            .collect();
        parts.join(" ")
    };
    let bat_s = match &tel.battery {
        Some(b) => {
            let v = b
                .voltage_mv
                .map(|mv| format!(" {mv}mV"))
                .unwrap_or_default();
            let c = b
                .current_ma
                .map(|ma| format!(" {ma:+}mA"))
                .unwrap_or_default();
            format!("{} {}%{v}{c}", app.t(T::DiagBatteryDetail), b.capacity_pct)
        }
        None => format!("{} --", app.t(T::DiagBatteryDetail)),
    };
    let line3 = p.fit(
        &format!("{cpu_s}  ·  {therm_s}  ·  {bat_s}"),
        w - 36.0,
        17.0,
        Weight::Regular,
    );
    p.text_mid(
        &line3,
        x + 18.0,
        y + 83.0,
        17.0,
        Weight::Regular,
        pal.primary,
    );
}

fn draw_visual_row(p: &mut Painter, app: &App, row: &VisualRow<'_>, bounds: Rect, focused: bool) {
    let Rect { x, y, w, h } = bounds;
    let pal = p.colors();
    let cy = y + h * 0.5;
    match row {
        VisualRow::Section(title) => {
            p.text_mid(
                title,
                x + 6.0,
                y + h - 14.0,
                18.0,
                Weight::Bold,
                pal.on_surface_variant,
            );
        }
        VisualRow::Notice(text) => {
            p.rect(x, y + 4.0, w, h - 8.0, 12.0, alpha(pal.surface, 0.72));
            p.text_mid(
                text,
                x + 18.0,
                cy,
                19.0,
                Weight::Regular,
                pal.on_surface_variant,
            );
        }
        VisualRow::QuickJump(_, jump) => {
            if focused {
                focus_card(p, x, y + 3.0, w, h - 6.0, 12.0);
            } else {
                p.rect(
                    x + 14.0,
                    y + h - 1.0,
                    w - 28.0,
                    1.0,
                    0.0,
                    alpha(pal.outline, 0.5),
                );
            }
            let label = p.fit(app.t(jump.label()), w - 64.0, 21.0, Weight::Bold);
            p.text_mid(&label, x + 20.0, cy, 21.0, Weight::Bold, pal.primary);
            icons::chevron(
                p,
                x + w - 22.0,
                cy,
                18.0,
                true,
                alpha(pal.on_surface_variant, 0.85),
            );
        }
        VisualRow::Led(_, led) => {
            if focused {
                focus_card(p, x, y + 3.0, w, h - 6.0, 12.0);
            } else {
                p.rect(
                    x + 14.0,
                    y + h - 1.0,
                    w - 28.0,
                    1.0,
                    0.0,
                    alpha(pal.outline, 0.5),
                );
            }
            let lit = led.brightness > 0;
            let dot_color = if lit {
                pal.warning
            } else {
                alpha(pal.on_surface_variant, 0.35)
            };
            p.circle(x + 26.0, cy, 7.0, dot_color);
            if lit {
                p.ring(x + 26.0, cy, 7.0, 10.0, 0.0, 360.0, alpha(pal.warning, 0.3));
            }

            let modified = app.diagnostics.is_led_modified(&led.name);
            let name_txt = if modified {
                format!("{} *", led.name)
            } else {
                led.name.clone()
            };
            let trig = led.active_trigger.as_deref().unwrap_or("none");
            let right_txt = format!("[{trig}]  {}/{}", led.brightness, led.max_brightness);
            let rw = p.measure(&right_txt, 18.0, Weight::Regular);
            let name_fit = p.fit(
                &name_txt,
                (w - 64.0 - rw - 16.0).max(80.0),
                20.0,
                Weight::Regular,
            );
            p.text_mid(
                &name_fit,
                x + 46.0,
                cy,
                20.0,
                Weight::Regular,
                pal.on_surface,
            );
            p.text_right(
                &right_txt,
                x + w - 20.0,
                cy,
                18.0,
                Weight::Regular,
                if lit {
                    pal.primary
                } else {
                    pal.on_surface_variant
                },
            );
        }
    }
}
