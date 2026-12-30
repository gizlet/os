//! Interactive ALSA, GPIO, clock, PipeWire, and codec diagnostics page (`Page::AudioTest`).
//!
//! Layout scales responsively to `p.w × p.h` across all supported handheld and
//! desktop screen ratios (4:3 `640×480` / `1024×768`, 1:1 `720×720`, 3:2,
//! 16:9, and 21:9).

use super::chrome::{self, TOP_H};
use super::glyphs::{card, draw_scrollbar, hairline, WHITE};
use super::{approach, Ui};
use crate::app::{audio_test::pattern_label, App, AudioTestRow, AudioTestState};
use crate::i18n::T;
use gizlet_launcher::diagnostics::audio::{rk817_reg_name, AlsaDevice, AudioHardwareReport, Rk817Regmap};
use gizlet_launcher::diagnostics::DebugGpioPin;
use gizlet_launcher::mixer::{PlaybackMux, SimpleMixerControl};
use rayui::geom::Rect;
use rayui::icons;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::{alpha, mix};

const HINT_BAR_H: f32 = 38.0;

pub fn draw(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    let state = &app.audio_test;
    let side_pad = (p.w * 0.025).clamp(14.0, 28.0);
    let title = if state.is_rk817_view() {
        app.t(T::AudioTestTitle)
    } else {
        app.t(T::AudioTestTitleGeneric)
    };
    draw_top_bar(p, app, title, side_pad);

    let body_x = side_pad;
    let body_w = (p.w - side_pad * 2.0).max(200.0);
    let body_y = TOP_H + 6.0;
    let body_h = (p.h - HINT_BAR_H - body_y - 6.0).max(180.0);
    let gap = (p.w * 0.018).clamp(10.0, 18.0);
    let left_w = ((body_w - gap) * 0.43).clamp(240.0, 380.0).min(body_w * 0.52);
    let right_x = body_x + left_w + gap;
    let right_w = (body_w - left_w - gap).max(160.0);

    draw_controls_pane(
        ui,
        p,
        app,
        state,
        Rect::new(body_x, body_y, left_w, body_h),
        dt,
    );
    draw_telemetry_pane(p, app, state, Rect::new(right_x, body_y, right_w, body_h));

    let back_label = if state.playing {
        app.t(T::AudioTestHintStop)
    } else {
        app.t(T::Back)
    };
    let page_label = if state.is_rk817_view() {
        app.t(T::AudioTestRegPage)
    } else {
        app.t(T::AudioTestDetailPage)
    };
    let mut hints = vec![
        ("B", back_label),
        ("L/R", page_label),
        ("Y", app.t(T::AudioTestHintReset)),
        ("X", app.t(T::AudioTestHintSnapshot)),
    ];
    if state.can_save_tuning() {
        hints.push(("START", app.t(T::AudioTestHintSave)));
    }
    hints.push(("A", app.t(T::AudioTestHintPlay)));
    draw_bottom_hints(p, app, &hints, side_pad);
}

fn draw_top_bar(p: &mut Painter, app: &App, title: &str, side_pad: f32) {
    let pal = p.colors();
    p.frosted(0.0, 0.0, p.w, TOP_H, 0.0, alpha(pal.background_bottom, 0.56));
    p.gradient_v(0.0, 0.0, p.w, TOP_H, alpha(WHITE, 0.05), alpha(WHITE, 0.0));
    p.rect(0.0, TOP_H - 1.0, p.w, 1.0, 0.0, hairline(p));
    let status_left = chrome::status(p, app);
    let left_x = chrome::MARGIN;
    let max_title_w = (status_left - left_x - 14.0).max(80.0);
    let fitted = p.fit(title, max_title_w, 22.0, Weight::Display);
    p.text_mid(&fitted, left_x, TOP_H / 2.0 + 0.5, 22.0, Weight::Display, pal.on_surface);
    let _ = side_pad;
}

fn draw_bottom_hints(p: &mut Painter, app: &App, items: &[(&str, &str)], side_pad: f32) {
    let pal = p.colors();
    let top = p.h - HINT_BAR_H;
    p.rect(0.0, top, p.w, 1.0, 0.0, hairline(p));
    let cy = top + HINT_BAR_H * 0.5;
    let hole = mix(pal.background_bottom, pal.background_top, 0.5);

    let avail = (p.w - side_pad * 2.0).max(200.0);
    let mut r = 10.0_f32;
    let mut text_sz = 15.0_f32;
    let mut gap = 16.0_f32;
    let mut inner_gap = 6.0_f32;

    let glyph_w = |p: &mut Painter, g: &str, radius: f32| -> f32 {
        if g.chars().count() == 1 && g.chars().all(|c| c.is_ascii_alphabetic()) {
            radius * 2.0
        } else {
            icons::pill_width(p, g, radius * 2.0)
        }
    };
    let total_w = |p: &mut Painter, radius: f32, sz: f32, ig: f32, g: f32| -> f32 {
        if items.is_empty() {
            return 0.0;
        }
        items
            .iter()
            .map(|(k, label)| {
                glyph_w(p, chrome::glyph(app, k), radius) + ig + p.measure(label, sz, Weight::Regular) + g
            })
            .sum::<f32>()
            - g
    };

    while total_w(p, r, text_sz, inner_gap, gap) > avail
        && (gap > 5.0 || text_sz > 10.5 || r > 7.5 || inner_gap > 3.0)
    {
        if gap > 5.0 {
            gap = (gap - 2.0).max(5.0);
        } else if text_sz > 10.5 {
            text_sz = (text_sz - 0.5).max(10.5);
        } else if r > 7.5 {
            r = (r - 0.5).max(7.5);
        } else {
            inner_gap = (inner_gap - 0.5).max(3.0);
        }
    }

    let mut x = p.w - side_pad;
    for (k, label) in items.iter().rev() {
        let g = chrome::glyph(app, k);
        let lw = p.measure(label, text_sz, Weight::Regular);
        x -= lw;
        p.text_mid(label, x, cy, text_sz, Weight::Regular, pal.on_surface);
        x -= inner_gap;
        let gw = glyph_w(p, g, r);
        if g.chars().count() == 1 && g.chars().all(|c| c.is_ascii_alphabetic()) {
            icons::button_glyph(p, g, x - r, cy, r, pal.on_surface, hole);
        } else {
            icons::pill_glyph(p, g, x - gw / 2.0, cy, r * 2.0, pal.on_surface, hole);
        }
        x -= gw + gap;
    }
}

fn draw_controls_pane(
    ui: &mut Ui,
    p: &mut Painter,
    app: &App,
    state: &AudioTestState,
    bounds: Rect,
    dt: f32,
) {
    let Rect { x, y, w, h } = bounds;
    let pal = p.colors();
    let rows = state.visible_rows();
    if rows.is_empty() {
        return;
    }
    let row_h = if h < 430.0 { 35.0 } else { 40.0 };
    let font_sz = if w < 300.0 { 15.5 } else { 17.0 };
    let inner_h = (h - 8.0).max(row_h);
    let total = rows.len() as f32 * row_h;
    let sel = state.focus.min(rows.len() - 1);
    let sel_top = sel as f32 * row_h;
    let sel_bot = sel_top + row_h;
    let mut target = ui.audio_scroll;
    if sel_top - target < 0.0 {
        target = sel_top;
    }
    if sel_bot - target > inner_h {
        target = sel_bot - inner_h;
    }
    target = target.clamp(0.0, (total - inner_h).max(0.0));
    ui.audio_scroll = approach(ui.audio_scroll, target, 18.0, dt);

    card(p, x, y, w, h, 12.0);
    p.outline(x, y, w, h, 12.0, 1.0, hairline(p));

    let has_scroll = total > inner_h + 1.0;
    let card_right_pad = if has_scroll { 10.0 } else { 5.0 };
    let text_right_pad = card_right_pad + 8.0;
    p.push_clip(Rect::new(x, y + 1.0, w, (h - 2.0).max(1.0)));
    for (idx, &row) in rows.iter().enumerate() {
        let ry = y + 4.0 + idx as f32 * row_h - ui.audio_scroll;
        if ry + row_h < y || ry > y + h {
            continue;
        }
        let focused = idx == sel;
        if focused {
            let (fx, fy, fw, fh) = (x + 5.0, ry + 2.0, w - 5.0 - card_right_pad, row_h - 4.0);
            p.rect(fx, fy, fw, fh, 9.0, alpha(pal.primary, 0.12));
            super::glyphs::tight_ring(p, fx, fy, fw, fh, 9.0, 0.0);
        } else if idx + 1 < rows.len() {
            p.rect(
                x + 12.0,
                ry + row_h - 1.0,
                w - 12.0 - text_right_pad,
                1.0,
                0.0,
                alpha(pal.on_surface, 0.07),
            );
        }
        let (label, value, accent) = row_text(app, state, row);
        let cy = ry + row_h * 0.5;
        let lx = x + 13.0;
        let rx = x + w - text_right_pad;
        let avail_w = (rx - lx).max(80.0);
        let spin_w = if row == AudioTestRow::PlayStop && state.playing {
            16.0
        } else {
            0.0
        };
        let value_fit = p.fit(&value, (avail_w * 0.66 - spin_w).max(48.0), font_sz, Weight::Bold);
        let vw = p.measure(&value_fit, font_sz, Weight::Bold);
        let label_fit = p.fit(
            &label,
            (avail_w - vw - spin_w - 8.0).max(40.0),
            font_sz,
            Weight::Regular,
        );
        p.text_mid(&label_fit, lx, cy, font_sz, Weight::Regular, pal.on_surface);
        let v_color = if accent {
            pal.primary
        } else {
            pal.on_surface_variant
        };
        if row == AudioTestRow::PlayStop && state.playing {
            icons::spinner(p, rx - vw - 10.0, cy, 5.5, 2.0, pal.primary);
        }
        p.text_right(&value_fit, rx, cy, font_sz, Weight::Bold, v_color);
    }
    p.pop_clip();
    draw_scrollbar(p, x + w - 5.0, y + 4.0, inner_h, ui.audio_scroll, total);
}

fn row_text(app: &App, state: &AudioTestState, row: AudioTestRow) -> (String, String, bool) {
    let t = |k: T| app.t(k).to_string();
    match row {
        AudioTestRow::PlayStop => {
            if state.playing {
                (t(T::AudioTestStop), "■ PCM".into(), true)
            } else {
                (t(T::AudioTestPlay), "▶ WAV".into(), true)
            }
        }
        AudioTestRow::Route => {
            let amplified = state.report.as_ref().is_some_and(|r| {
                r.mixer.internal_speakers.is_some() || r.board.uses_external_speaker_amp()
            });
            if amplified {
                let on = state
                    .report
                    .as_ref()
                    .and_then(|r| r.mixer.internal_speakers)
                    .unwrap_or(true);
                (
                    t(T::AudioTestIntSpk),
                    t(if on { T::AudioTestOn } else { T::AudioTestOff }),
                    on,
                )
            } else {
                let mux = state
                    .report
                    .as_ref()
                    .and_then(|r| r.mixer.playback_mux.as_ref())
                    .map(PlaybackMux::as_amixer_arg)
                    .unwrap_or("SPK")
                    .to_string();
                (t(T::AudioTestPlaybackMux), mux, true)
            }
        }
        AudioTestRow::Gpio3Pa7 => (
            t(T::AudioTestGpioOverride),
            t(state.gpio_override.label()),
            state.gpio_override != crate::app::Gpio3Pa7Override::Default,
        ),
        AudioTestRow::Master => {
            let db = state
                .report
                .as_ref()
                .and_then(|r| r.mixer.master.as_ref())
                .and_then(|m| m.db)
                .map(|d| format!(" ({d:.1}dB)"))
                .unwrap_or_default();
            (
                t(T::AudioTestMaster),
                format!("{}{db}", state.master_vol),
                true,
            )
        }
        AudioTestRow::Dac => {
            let (max, db) = state
                .report
                .as_ref()
                .and_then(|r| r.mixer.dac.as_ref())
                .map(|m| {
                    let db = m.db.map(|d| format!(" ({d:.1}dB)")).unwrap_or_default();
                    (m.max, db)
                })
                .unwrap_or((63, String::new()));
            (
                t(T::AudioTestDac),
                format!("{}/{max}{db}", state.dac_vol),
                true,
            )
        }
        AudioTestRow::LineOut => {
            let (max, db) = state
                .report
                .as_ref()
                .and_then(|r| r.mixer.line_out.as_ref())
                .map(|m| {
                    let db = m.db.map(|d| format!(" ({d:.1}dB)")).unwrap_or_default();
                    (m.max, db)
                })
                .unwrap_or((31, String::new()));
            (
                t(T::AudioTestLineOut),
                format!("{}/{max}{db}", state.line_out_vol),
                true,
            )
        }
        AudioTestRow::SpeakerSwitch => {
            let on = state
                .report
                .as_ref()
                .and_then(|r| r.mixer.speaker)
                .unwrap_or(true);
            (
                t(T::AudioTestSpeaker),
                t(if on { T::AudioTestOn } else { T::AudioTestOff }),
                on,
            )
        }
        AudioTestRow::Headphone => {
            let (max, db) = state
                .report
                .as_ref()
                .and_then(|r| r.mixer.headphone.as_ref())
                .map(|m| {
                    let db = m.db.map(|d| format!(" ({d:.1}dB)")).unwrap_or_default();
                    (m.max, db)
                })
                .unwrap_or((7, String::new()));
            (
                t(T::AudioTestHeadphone),
                format!("{}/{max}{db}", state.headphone_vol),
                true,
            )
        }
        AudioTestRow::Boost => {
            let val = if state.boost_db.abs() < 0.05 {
                "0.0 dB".to_string()
            } else {
                format!("{:+.1} dB", state.boost_db)
            };
            (t(T::AudioTestBoost), val, state.boost_db > 0.05)
        }
        AudioTestRow::Pattern => (
            t(T::AudioTestPattern),
            t(pattern_label(state.pattern)),
            false,
        ),
        AudioTestRow::SampleRate => (
            t(T::AudioTestSampleRate),
            format!("{} Hz", state.sample_rate.as_hz()),
            false,
        ),
        AudioTestRow::AlsaDevice => {
            let card = state.report.as_ref().and_then(|r| r.card.as_ref()).map_or(0, |c| c.index);
            let label = match state.alsa_device {
                AlsaDevice::Default => "default (PW)".to_string(),
                other => other.as_aplay_arg_for_card(card),
            };
            (
                t(T::AudioTestAlsaDevice),
                label,
                state.alsa_device == AlsaDevice::Default,
            )
        }
        AudioTestRow::Prewarm => (
            t(T::AudioTestPrewarm),
            format!("{} ms", state.prewarm_ms),
            state.prewarm_ms > 0,
        ),
        AudioTestRow::PmdownTime => (
            t(T::AudioTestPmdown),
            format!("{} ms", state.pmdown_ms),
            state.pmdown_ms != 5000,
        ),
        AudioTestRow::JackService => (
            t(T::AudioTestJackService),
            t(if state.jack_paused {
                T::AudioTestPaused
            } else {
                T::AudioTestRunning
            }),
            state.jack_paused,
        ),
        AudioTestRow::RegmapView => (
            t(if state.is_rk817_view() {
                T::AudioTestRegmapToggle
            } else {
                T::AudioTestControlsToggle
            }),
            t(if state.regmap_expanded {
                T::AudioTestViewExpanded
            } else {
                T::AudioTestViewCompact
            }),
            state.regmap_expanded,
        ),
    }
}

fn draw_telemetry_pane(p: &mut Painter, app: &App, state: &AudioTestState, bounds: Rect) {
    let Rect { x, y, w, h } = bounds;
    let pal = p.colors();
    let Some(rep) = &state.report else {
        draw_card_box(p, bounds);
        icons::spinner(p, x + w * 0.5, y + h * 0.5 - 12.0, 12.0, 2.5, pal.primary);
        p.text_center(
            app.t(T::OtaReading),
            x + w * 0.5,
            y + h * 0.5 + 17.5,
            16.5,
            Weight::Regular,
            pal.on_surface_variant,
        );
        return;
    };

    if state.regmap_expanded {
        if state.is_rk817_view() {
            draw_regmap_card(p, state, rep.rk817.as_ref(), bounds, true);
        } else {
            draw_controls_table_card(p, state, rep, bounds, true);
        }
        return;
    }

    let compact = h < 430.0;
    let gap = if compact { 7.0 } else { 10.0 };
    let jack_h = if compact { 72.0 } else { 88.0 };
    let clk_h = if compact { 78.0 } else { 98.0 };
    let reg_h = (h - jack_h - clk_h - gap * 2.0).max(120.0);

    draw_jack_gpio_card(p, app, rep, Rect::new(x, y, w, jack_h));
    draw_clock_pcm_card(p, rep, Rect::new(x, y + jack_h + gap, w, clk_h));
    let bottom = Rect::new(x, y + jack_h + clk_h + gap * 2.0, w, reg_h);
    if state.is_rk817_view() {
        draw_regmap_card(p, state, rep.rk817.as_ref(), bottom, false);
    } else {
        draw_controls_table_card(p, state, rep, bottom, false);
    }
}

fn draw_card_box(p: &Painter, bounds: Rect) {
    card(p, bounds.x, bounds.y, bounds.w, bounds.h, 12.0);
    p.outline(bounds.x, bounds.y, bounds.w, bounds.h, 12.0, 1.0, hairline(p));
}

fn format_gpio_short(pin: Option<&DebugGpioPin>) -> String {
    let Some(pin) = pin else {
        return "n/a".into();
    };
    let lvl = match pin.level_high {
        Some(true) => "hi",
        Some(false) => "lo",
        None => "?",
    };
    let irq = if pin.raw_line.contains("IRQ") {
        " IRQ"
    } else {
        ""
    };
    format!("{} {lvl}{irq}", pin.direction.as_str())
}

fn draw_jack_gpio_card(p: &mut Painter, app: &App, rep: &AudioHardwareReport, bounds: Rect) {
    let Rect { x, y, w, h } = bounds;
    let pal = p.colors();
    draw_card_box(p, bounds);

    let pad = 12.0;
    let compact = w < 380.0 || h < 82.0;
    let title_sz = if compact { 14.5 } else { 15.5 };
    let body_sz = if compact { 13.5 } else { 15.0 };

    let jack_str = match rep.jack_inserted {
        Some(true) => app.t(T::AudioTestJackInserted),
        Some(false) => app.t(T::AudioTestJackRemoved),
        None => "n/a",
    };
    let jack_color = match rep.jack_inserted {
        Some(true) => pal.primary,
        Some(false) => pal.success,
        None => pal.on_surface_variant,
    };

    let board = rep.board.short_name();
    let jw = p.measure(jack_str, title_sz, Weight::Bold);
    let header = p.fit(
        &format!("{board} · SW_HEADPHONE_INSERT"),
        (w - pad * 2.0 - jw - 10.0).max(60.0),
        title_sz,
        Weight::Bold,
    );
    let y1 = y + h * 0.20;
    let y2 = y + h * 0.50;
    let y3 = y + h * 0.80;

    p.text_mid(&header, x + pad, y1, title_sz, Weight::Bold, pal.on_surface);
    p.text_right(jack_str, x + w - pad, y1, title_sz, Weight::Bold, jack_color);

    let trans = format!(
        "{}: {}",
        app.t(T::AudioTestTransitions),
        rep.jack_transitions
    );
    let svc = match rep.jack_service_active {
        Some(true) => format!("jack-svc: {}", app.t(T::AudioTestRunning)),
        Some(false) => format!("jack-svc: {}", app.t(T::AudioTestPaused)),
        None => "jack-svc: n/a".into(),
    };
    let line2 = p.fit(
        &format!("{trans}  ·  {svc}"),
        (w - pad * 2.0).max(60.0),
        body_sz,
        Weight::Regular,
    );
    p.text_mid(&line2, x + pad, y2, body_sz, Weight::Regular, pal.on_surface_variant);

    let hp_g = format_gpio_short(rep.gpio_hp_det.as_ref());
    let amp_g = format_gpio_short(rep.gpio_ext_amp.as_ref());
    let line3_raw = if let Some(pw) = &rep.pipewire_sink {
        let mode = if rep.pipewire_suspended { " [HW]" } else { " [PW]" };
        format!("PW: {pw}{mode}")
    } else if rep.rk817.is_some() {
        format!("GPIO2_PC6: {hp_g}  |  GPIO3_PA7: {amp_g}")
    } else {
        format!("HP_DET: {hp_g}  |  PA_EN: {amp_g}")
    };
    let line3 = p.fit(&line3_raw, (w - pad * 2.0).max(60.0), body_sz, Weight::Regular);
    p.text_mid(&line3, x + pad, y3, body_sz, Weight::Regular, pal.on_surface);
}

fn draw_clock_pcm_card(p: &mut Painter, rep: &AudioHardwareReport, bounds: Rect) {
    let Rect { x, y, w, h } = bounds;
    let pal = p.colors();
    draw_card_box(p, bounds);

    let pad = 12.0;
    let compact = w < 380.0 || h < 88.0;
    let title_sz = if compact { 14.0 } else { 15.5 };
    let body_sz = if compact { 13.5 } else { 15.0 };

    let boost_suffix = rep
        .boost_gain_db
        .map(|d| format!(" · Boost: {d:+.1}dB"))
        .unwrap_or_default();
    let line1_raw = if rep.mixer.master.is_none()
        && (rep.mixer.dac.is_some() || rep.mixer.line_out.is_some())
    {
        let fmt = |v: Option<&gizlet_launcher::mixer::MixerVolume>| {
            v.map(|m| {
                let db = m.db.map(|d| format!(" ({d:.1}dB)")).unwrap_or_default();
                format!("{}/{}{db}", m.value, m.max)
            })
            .unwrap_or_else(|| "n/a".into())
        };
        format!(
            "DAC: {} · LO: {}{boost_suffix}",
            fmt(rep.mixer.dac.as_ref()),
            fmt(rep.mixer.line_out.as_ref()),
        )
    } else {
        let mux = rep
            .mixer
            .playback_mux
            .as_ref()
            .map(PlaybackMux::as_amixer_arg)
            .unwrap_or("n/a");
        let spk = match rep.mixer.internal_speakers {
            Some(true) => "ON",
            Some(false) => "OFF",
            None => "n/a",
        };
        let master = rep
            .mixer
            .master
            .as_ref()
            .map(|m| {
                let db = m.db.map(|d| format!(" ({d:.1}dB)")).unwrap_or_default();
                if w < 380.0 {
                    format!("{}{db}", m.value)
                } else {
                    format!("{}/{}{db}", m.value, m.max)
                }
            })
            .unwrap_or_else(|| "n/a".into());
        if w < 380.0 {
            format!("Mux:{mux} · Spk:{spk} · M:{master}{boost_suffix}")
        } else {
            format!("Mux: {mux} · IntSpk: {spk} · Master: {master}{boost_suffix}")
        }
    };

    let y1 = y + h * 0.21;
    let y2 = y + h * 0.51;
    let y3 = y + h * 0.80;

    let line1 = p.fit(&line1_raw, (w - pad * 2.0).max(60.0), title_sz, Weight::Bold);
    p.text_mid(&line1, x + pad, y1, title_sz, Weight::Bold, pal.on_surface);

    let clk = rep
        .audio_clock
        .as_ref()
        .or(rep.clk_i2s1_out.as_ref())
        .map(|c| {
            format!(
                "{}: {} Hz (en={} prep={})",
                c.name, c.rate_hz, c.enable_cnt, c.prepare_cnt
            )
        })
        .unwrap_or_else(|| "audio clk: n/a".into());
    let line2 = p.fit(&clk, (w - pad * 2.0).max(60.0), body_sz, Weight::Regular);
    p.text_mid(&line2, x + pad, y2, body_sz, Weight::Regular, pal.on_surface_variant);

    let pcm_rate = rep
        .pcm_status
        .rate_hz
        .map(|r| format!(" @ {r} Hz"))
        .unwrap_or_default();
    let pcm_fmt = rep
        .pcm_status
        .format
        .as_deref()
        .map(|f| format!(" {f}"))
        .unwrap_or_default();
    let pm = rep
        .pmdown_time_ms
        .map(|ms| format!("{ms}ms"))
        .unwrap_or_else(|| "n/a".into());
    let pcm_text = p.fit(
        &format!(
            "pcm0p: {}{pcm_rate}{pcm_fmt}  ·  pmdown: {pm}",
            rep.pcm_status.state
        ),
        (w - pad * 2.0).max(60.0),
        body_sz,
        Weight::Regular,
    );
    let pcm_color = if rep.pcm_status.state == "RUNNING" {
        pal.primary
    } else {
        pal.on_surface
    };
    p.text_mid(&pcm_text, x + pad, y3, body_sz, Weight::Regular, pcm_color);
}

fn draw_regmap_card(
    p: &mut Painter,
    state: &AudioTestState,
    regmap: Option<&Rk817Regmap>,
    bounds: Rect,
    expanded: bool,
) {
    let Rect { x, y, w, h } = bounds;
    let pal = p.colors();
    draw_card_box(p, bounds);

    let pad = 12.0;
    let compact = w < 380.0 || h < 240.0;
    let title_sz = if compact { 14.5 } else { 16.0 };
    let sub_sz = if compact { 13.0 } else { 14.5 };

    let page_num = state.regmap_page + 1;
    let total_pages = AudioTestState::REGMAP_PAGES;
    let title = p.fit(
        &format!("RK817 Regmap 0x12..0x4f  [{page_num}/{total_pages}]"),
        (w - pad * 2.0).max(60.0),
        title_sz,
        Weight::Bold,
    );
    p.text_mid(&title, x + pad, y + 17.0, title_sz, Weight::Bold, pal.on_surface);

    let Some(map) = regmap else {
        p.text_mid(
            "regmap unavailable (requires debugfs)",
            x + pad,
            y + 44.0,
            sub_sz,
            Weight::Regular,
            pal.on_surface_variant,
        );
        return;
    };

    let s = map.summarize();
    let hex = |v: Option<u8>| v.map_or_else(|| "--".into(), |b| format!("{b:02x}"));
    let sum_line = format!(
        "15:{} APLL(47):{} DAC(30):{} HP(3d):{} SPK(40):{}",
        hex(s.dtop_digen_0x15),
        hex(s.apll_cfg5_0x47),
        hex(s.ddac_popd_0x30),
        hex(s.ahp_cfg0_0x3d),
        hex(s.aclassd_cfg1_0x40),
    );
    let sum_fit = p.fit(&sum_line, (w - pad * 2.0).max(60.0), sub_sz, Weight::Bold);
    p.text_mid(&sum_fit, x + pad, y + if compact { 35.0 } else { 40.0 }, sub_sz, Weight::Bold, pal.primary);

    let vol_line = format!(
        "DAC Vol L/R: {} / {} dB  ·  MUTE(38):{}  CP(3f):{}",
        s.dac_voll_db
            .map_or_else(|| "--".into(), |d| format!("{d:.1}")),
        s.dac_volr_db
            .map_or_else(|| "--".into(), |d| format!("{d:.1}")),
        hex(s.ddac_mute_0x38),
        hex(s.ahp_cp_0x3f),
    );
    let vol_fit = p.fit(&vol_line, (w - pad * 2.0).max(60.0), sub_sz, Weight::Regular);
    p.text_mid(
        &vol_fit,
        x + pad,
        y + if compact { 53.0 } else { 61.0 },
        sub_sz,
        Weight::Regular,
        pal.on_surface_variant,
    );

    // Paged register block covering 0x12..=0x4f (62 registers across 4 pages of 16).
    let addrs: Vec<u8> = (0x12_u8..=0x4f_u8).collect();
    let per_page = 16;
    let start = (state.regmap_page * per_page).min(addrs.len());
    let end = (start + per_page).min(addrs.len());
    let slice = &addrs[start..end];

    let grid_y = y + if compact { 66.0 } else { 78.0 };
    let grid_h = (h - (grid_y - y) - 8.0).max(20.0);
    let cols = if expanded {
        if w >= 580.0 {
            3
        } else if w >= 380.0 {
            2
        } else {
            1
        }
    } else if w >= 280.0 {
        4
    } else {
        2
    };
    let rows = slice.len().div_ceil(cols).max(1);
    let col_w = (w - pad * 2.0) / cols as f32;
    let row_h = (grid_h / rows as f32).min(if expanded { 32.0 } else { 26.0 });
    let entry_sz = if compact { 13.5 } else { 15.0 };

    for (i, &addr) in slice.iter().enumerate() {
        let c = i / rows;
        let r = i % rows;
        let rx = x + pad + c as f32 * col_w;
        let ry = grid_y + r as f32 * row_h + row_h * 0.5;
        let val = map.registers.get(&addr).copied();
        let color = if val.is_some() {
            mix(
                pal.on_surface,
                pal.primary,
                if matches!(addr, 0x15 | 0x30 | 0x38 | 0x3d | 0x40 | 0x47) {
                    0.35
                } else {
                    0.0
                },
            )
        } else {
            alpha(pal.on_surface_variant, 0.55)
        };
        if expanded {
            let hv = hex(val);
            let hw = p.measure(&hv, entry_sz, Weight::Bold);
            let name_raw = format!("{addr:02x} {}", rk817_reg_name(addr));
            let name_fit = p.fit(&name_raw, (col_w - hw - 14.0).max(32.0), entry_sz, Weight::Regular);
            p.text_mid(&name_fit, rx, ry, entry_sz, Weight::Regular, color);
            p.text_right(&hv, rx + col_w - 8.0, ry, entry_sz, Weight::Bold, color);
        } else {
            let entry = format!("{addr:02x}:{}", hex(val));
            let entry_fit = p.fit(&entry, (col_w - 6.0).max(32.0), entry_sz, Weight::Regular);
            p.text_mid(&entry_fit, rx, ry, entry_sz, Weight::Regular, color);
        }
    }
}

fn format_simple_control_value(ctrl: &SimpleMixerControl) -> String {
    let mut parts = Vec::new();
    if let Some(v) = &ctrl.volume {
        let db = v.db.map(|d| format!(" ({d:.1}dB)")).unwrap_or_default();
        parts.push(format!("{}/{}{db}", v.value, v.max));
    }
    if let Some(sw) = ctrl.switch_on {
        parts.push(if sw { "ON" } else { "OFF" }.to_string());
    }
    if let Some(it) = &ctrl.item0 {
        parts.push(it.clone());
    }
    if parts.is_empty() {
        "-".to_string()
    } else {
        parts.join(" ")
    }
}

fn draw_controls_table_card(
    p: &mut Painter,
    state: &AudioTestState,
    rep: &AudioHardwareReport,
    bounds: Rect,
    expanded: bool,
) {
    let Rect { x, y, w, h } = bounds;
    let pal = p.colors();
    draw_card_box(p, bounds);

    let pad = 12.0;
    let compact = w < 380.0 || h < 240.0;
    let title_sz = if compact { 14.5 } else { 15.5 };
    let sub_sz = if compact { 13.0 } else { 14.0 };
    let font_sz = if compact { 13.5 } else { 14.5 };

    let list_y = y + if compact { 46.0 } else { 52.0 };
    let list_h = (h - (list_y - y) - 8.0).max(20.0);
    let cols = if expanded && w >= 520.0 { 2 } else { 1 };
    let target_row_h = if expanded { 25.0 } else { 22.0 };
    let rows_per_col = ((list_h / target_row_h).floor() as usize).clamp(4, 20);
    let per_page = rows_per_col * cols;
    state.controls_per_page.set(per_page);

    let total_pages = rep.mixer.controls.len().div_ceil(per_page).max(1);
    let page = state.regmap_page.min(total_pages.saturating_sub(1));
    let page_num = page + 1;
    let card_name = rep
        .card
        .as_ref()
        .map_or("ALSA Controls", |c| c.id.as_str());
    let title = p.fit(
        &format!("{card_name} · ALSA [{page_num}/{total_pages}]"),
        (w - pad * 2.0).max(60.0),
        title_sz,
        Weight::Bold,
    );
    p.text_mid(&title, x + pad, y + 17.0, title_sz, Weight::Bold, pal.on_surface);

    let hp_g = format_gpio_short(rep.gpio_hp_det.as_ref());
    let amp_g = format_gpio_short(rep.gpio_ext_amp.as_ref());
    let gpio_line = p.fit(
        &format!("HP_DET: {hp_g}  ·  PA_EN: {amp_g}"),
        (w - pad * 2.0).max(60.0),
        sub_sz,
        Weight::Regular,
    );
    p.text_mid(
        &gpio_line,
        x + pad,
        y + if compact { 34.0 } else { 38.0 },
        sub_sz,
        Weight::Regular,
        pal.on_surface_variant,
    );

    if rep.mixer.controls.is_empty() {
        p.text_mid(
            "no simple mixer controls",
            x + pad,
            list_y + 18.0,
            font_sz,
            Weight::Regular,
            pal.on_surface_variant,
        );
        return;
    }

    let start = (page * per_page).min(rep.mixer.controls.len());
    let end = (start + per_page).min(rep.mixer.controls.len());
    let slice = &rep.mixer.controls[start..end];
    let rows = slice.len().div_ceil(cols).max(1);
    let col_gap = 16.0;
    let col_w = (w - pad * 2.0 - col_gap * (cols - 1) as f32) / cols as f32;
    let row_h = (list_h / rows as f32).min(if expanded { 28.0 } else { 24.0 });

    for (i, ctrl) in slice.iter().enumerate() {
        let c = i / rows;
        let r = i % rows;
        let cx0 = x + pad + c as f32 * (col_w + col_gap);
        let cx1 = cx0 + col_w;
        let cy = list_y + r as f32 * row_h + row_h * 0.5;
        let val = format_simple_control_value(ctrl);
        let val_fit = p.fit(&val, (col_w * 0.52).max(40.0), font_sz, Weight::Bold);
        let vw = p.measure(&val_fit, font_sz, Weight::Bold);
        let name = p.fit(&ctrl.name, (col_w - vw - 8.0).max(40.0), font_sz, Weight::Regular);
        let is_key = matches!(
            ctrl.name.as_str(),
            "DAC" | "Line Out" | "Headphone" | "Speaker" | "Master"
        );
        let val_color = if is_key {
            pal.primary
        } else {
            pal.on_surface_variant
        };
        p.text_mid(&name, cx0, cy, font_sz, Weight::Regular, pal.on_surface);
        p.text_right(&val_fit, cx1, cy, font_sz, Weight::Bold, val_color);
    }
}
