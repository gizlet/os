//! Hardware diagnostics overview, telemetry, full hardware/sleep viewer, quick-jump launcher, and LED tester (`Page::Diagnostics`).

use super::chrome::{self, BOTTOM_H, MARGIN, TOP_H};
use super::glyphs::{hairline, WHITE};
use super::home::{focus_card, scroll_indicator};
use super::{approach, Ui};
use crate::app::diagnostics::report_tab_label;
use crate::app::{App, DiagQuickJump};
use crate::i18n::T;
use gizlet_launcher::diagnostics::leds::LedInfo;
use gizlet_launcher::diagnostics::report::ReportTab;
use gizlet_launcher::diagnostics::SystemHwTelemetry;
use rayui::geom::Rect;
use rayui::icons;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::alpha;

const CARD_H: f32 = 108.0;
const SECTION_H: f32 = 36.0;
const ROW_H: f32 = 50.0;
const REPORT_ROW_H: f32 = 38.0;

enum VisualRow<'a> {
    Section(&'a str),
    CompatibilityTest(usize),
    CompatibilityAuto(usize),
    CompatibilityManual(usize),
    ViewReport(usize),
    ExportSnapshot(usize),
    QuickJump(usize, DiagQuickJump),
    Led(usize, &'a LedInfo),
    Notice(&'a str),
}

impl<'a> VisualRow<'a> {
    fn height(&self) -> f32 {
        match self {
            Self::Section(_) => SECTION_H,
            Self::CompatibilityTest(_)
            | Self::CompatibilityAuto(_)
            | Self::CompatibilityManual(_)
            | Self::ViewReport(_)
            | Self::ExportSnapshot(_)
            | Self::QuickJump(_, _)
            | Self::Led(_, _) => ROW_H,
            Self::Notice(_) => 58.0,
        }
    }

    fn interactive_index(&self) -> Option<usize> {
        match self {
            Self::CompatibilityTest(idx)
            | Self::CompatibilityAuto(idx)
            | Self::CompatibilityManual(idx)
            | Self::ViewReport(idx)
            | Self::ExportSnapshot(idx)
            | Self::QuickJump(idx, _)
            | Self::Led(idx, _) => Some(*idx),
            Self::Section(_) | Self::Notice(_) => None,
        }
    }
}

pub fn draw(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    if app.diagnostics.report_viewer_open {
        draw_report_viewer(p, app);
        return;
    }

    draw_diag_top_bar(p, app, app.t(T::HardwareDiagnosticsTitle));

    let x = MARGIN;
    let w = p.w - MARGIN * 2.0;
    let card_y = TOP_H + 10.0;
    draw_telemetry_card(p, app, app.diagnostics.telemetry.as_ref(), x, card_y, w);

    let list_top = card_y + CARD_H + 10.0;
    let list_bottom = p.h - BOTTOM_H - 6.0;
    let view_h = (list_bottom - list_top).max(80.0);

    let mut visual = Vec::new();
    let mut focus_idx = 0usize;

    visual.push(VisualRow::Section(app.t(T::DiagSectionReport)));
    visual.push(VisualRow::CompatibilityTest(focus_idx));
    focus_idx += 1;
    visual.push(VisualRow::CompatibilityAuto(focus_idx));
    focus_idx += 1;
    visual.push(VisualRow::CompatibilityManual(focus_idx));
    focus_idx += 1;
    visual.push(VisualRow::ViewReport(focus_idx));
    focus_idx += 1;
    visual.push(VisualRow::ExportSnapshot(focus_idx));
    focus_idx += 1;

    visual.push(VisualRow::Section(app.t(T::DiagSectionQuick)));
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

    p.push_clip(Rect::new(0.0, list_top - 4.0, p.w, view_h + 8.0));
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

fn draw_diag_top_bar(p: &mut Painter, app: &App, title: &str) {
    let pal = p.colors();
    p.frosted(
        0.0,
        0.0,
        p.w,
        TOP_H,
        0.0,
        alpha(pal.background_bottom, 0.56),
    );
    p.gradient_v(0.0, 0.0, p.w, TOP_H, alpha(WHITE, 0.05), alpha(WHITE, 0.0));
    p.rect(0.0, TOP_H - 1.0, p.w, 1.0, 0.0, hairline(p));
    let status_left = chrome::status(p, app);
    let max_w = (status_left - MARGIN - 14.0).max(80.0);
    let fitted = p.fit(title, max_w, 22.0, Weight::Display);
    p.text_mid(
        &fitted,
        MARGIN,
        TOP_H / 2.0 + 0.5,
        22.0,
        Weight::Display,
        pal.on_surface,
    );
}

fn draw_report_viewer(p: &mut Painter, app: &App) {
    draw_diag_top_bar(p, app, app.t(T::DiagReportTitle));

    let pal = p.colors();
    let x = MARGIN;
    let w = p.w - MARGIN * 2.0;

    // Tab strip (Overview / Sleep / Hardware / Boot).
    let tab_y = TOP_H + 6.0;
    let tab_h = 38.0;
    let gap = 10.0;
    let tab_w = (w - gap * (ReportTab::ALL.len() as f32 - 1.0)) / ReportTab::ALL.len() as f32;
    for (i, &tab) in ReportTab::ALL.iter().enumerate() {
        let tx = x + i as f32 * (tab_w + gap);
        let active = app.diagnostics.report_tab == tab;
        let bg = if active {
            alpha(pal.primary, 0.24)
        } else {
            alpha(pal.surface, 0.72)
        };
        let border = if active {
            pal.primary
        } else {
            alpha(pal.outline, 0.65)
        };
        p.rect(tx, tab_y, tab_w, tab_h, 12.0, bg);
        p.outline(
            tx,
            tab_y,
            tab_w,
            tab_h,
            12.0,
            if active { 2.0 } else { 1.0 },
            border,
        );
        let label = p.fit(
            app.t(report_tab_label(tab)),
            tab_w - 16.0,
            18.0,
            Weight::Bold,
        );
        let lw = p.measure(&label, 18.0, Weight::Bold);
        p.text_mid(
            &label,
            tx + (tab_w - lw) * 0.5,
            tab_y + tab_h * 0.5,
            18.0,
            Weight::Bold,
            if active {
                pal.primary
            } else {
                pal.on_surface_variant
            },
        );
    }

    let panel_y = tab_y + tab_h + 12.0;
    let panel_bottom = p.h - BOTTOM_H - 8.0;
    let panel_h = (panel_bottom - panel_y).max(120.0);
    p.rect(x, panel_y, w, panel_h, 14.0, alpha(pal.surface, 0.88));
    p.outline(x, panel_y, w, panel_h, 14.0, 1.5, alpha(pal.outline, 0.72));

    if app.diagnostics.report_loading && app.diagnostics.report.is_none() {
        let msg = app.t(T::DiagReportLoading);
        p.text_mid(
            msg,
            x + 22.0,
            panel_y + panel_h * 0.5,
            20.0,
            Weight::Regular,
            pal.on_surface_variant,
        );
    } else if let Some(report) = &app.diagnostics.report {
        let lines = report.tab_lines(app.diagnostics.report_tab);
        if lines.is_empty() {
            p.text_mid(
                app.t(T::DiagReportEmpty),
                x + 22.0,
                panel_y + panel_h * 0.5,
                19.0,
                Weight::Regular,
                pal.on_surface_variant,
            );
        } else {
            let inner_top = panel_y + 10.0;
            let inner_h = (panel_h - 20.0).max(REPORT_ROW_H);
            let visible = (inner_h / REPORT_ROW_H).floor().max(1.0) as usize;
            app.diagnostics.report_visible_rows.set(visible);
            let max_scroll = lines.len().saturating_sub(visible);
            let scroll = app.diagnostics.report_scroll.min(max_scroll);

            p.push_clip(Rect::new(x + 4.0, inner_top, w - 8.0, inner_h));
            let key_w = (w * 0.28).clamp(135.0, 210.0);
            let val_w = (w - key_w - 36.0).max(120.0);
            for (row_idx, (k, v)) in lines.iter().skip(scroll).take(visible).enumerate() {
                let ry = inner_top + row_idx as f32 * REPORT_ROW_H;
                let cy = ry + REPORT_ROW_H * 0.5;
                if row_idx > 0 {
                    p.rect(x + 18.0, ry, w - 36.0, 1.0, 0.0, alpha(pal.outline, 0.35));
                }
                let k_fit = p.fit(k, key_w - 8.0, 17.0, Weight::Bold);
                let v_fit = p.fit(v, val_w, 17.0, Weight::Regular);
                p.text_mid(
                    &k_fit,
                    x + 18.0,
                    cy,
                    17.0,
                    Weight::Bold,
                    pal.on_surface_variant,
                );
                p.text_mid(
                    &v_fit,
                    x + 18.0 + key_w,
                    cy,
                    17.0,
                    Weight::Regular,
                    pal.on_surface,
                );
            }
            p.pop_clip();
            super::glyphs::draw_scrollbar(
                p,
                x + w - 7.0,
                inner_top,
                visible as f32 * REPORT_ROW_H,
                scroll as f32 * REPORT_ROW_H,
                lines.len() as f32 * REPORT_ROW_H,
            );
        }
    }

    chrome::hints(
        p,
        app,
        &[
            ("B", app.t(T::Back)),
            ("L/R", app.t(T::DiagReportTabsHint)),
            ("Y", app.t(T::DiagReportRefresh)),
            ("X", app.t(T::DiagReportExport)),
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
        y + 24.0,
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
        y + 54.0,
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
        y + 84.0,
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
        VisualRow::CompatibilityTest(_)
        | VisualRow::CompatibilityAuto(_)
        | VisualRow::CompatibilityManual(_) => {
            draw_row_bg(p, x, y, w, h, focused);
            let title = match row {
                VisualRow::CompatibilityTest(_) => T::DiagCompatibilityStart,
                VisualRow::CompatibilityAuto(_) => T::DiagCompatibilityAuto,
                VisualRow::CompatibilityManual(_) => T::DiagCompatibilityManual,
                _ => unreachable!(),
            };
            let label = p.fit(app.t(title), w - 64.0, 21.0, Weight::Bold);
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
        VisualRow::ViewReport(_) => {
            draw_row_bg(p, x, y, w, h, focused);
            let label = p.fit(app.t(T::DiagViewReport), w - 64.0, 21.0, Weight::Bold);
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
        VisualRow::ExportSnapshot(_) => {
            draw_row_bg(p, x, y, w, h, focused);
            let right = if app.diagnostics.snapshot_saving {
                app.t(T::DiagReportSaving).to_string()
            } else {
                app.diagnostics
                    .last_snapshot_label
                    .as_deref()
                    .and_then(|s| s.rsplit('/').next())
                    .unwrap_or("")
                    .to_string()
            };
            let r_fit = if right.is_empty() {
                String::new()
            } else {
                p.fit(&right, (w * 0.42).max(120.0), 16.5, Weight::Regular)
            };
            let rw = if r_fit.is_empty() {
                0.0
            } else {
                p.measure(&r_fit, 16.5, Weight::Regular) + 16.0
            };
            let label = p.fit(
                app.t(T::DiagExportSnapshot),
                (w - 40.0 - rw).max(120.0),
                21.0,
                Weight::Bold,
            );
            p.text_mid(&label, x + 20.0, cy, 21.0, Weight::Bold, pal.primary);
            if !r_fit.is_empty() {
                p.text_right(
                    &r_fit,
                    x + w - 20.0,
                    cy,
                    16.5,
                    Weight::Regular,
                    pal.on_surface_variant,
                );
            }
        }
        VisualRow::QuickJump(_, jump) => {
            draw_row_bg(p, x, y, w, h, focused);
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
            draw_row_bg(p, x, y, w, h, focused);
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
                (w - 66.0 - rw - 16.0).max(80.0),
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

fn draw_row_bg(p: &mut Painter, x: f32, y: f32, w: f32, h: f32, focused: bool) {
    let pal = p.colors();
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
}
