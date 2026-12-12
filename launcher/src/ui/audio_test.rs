//! Interactive ALSA, GPIO, clock, and RK817 codec diagnostics page (`Page::AudioTest`).

use super::chrome::{self, BOTTOM_H, TOP_H};
use super::home::{focus_card, scroll_indicator};
use super::{approach, Ui};
use crate::app::{audio_test::pattern_label, App, AudioTestRow, AudioTestState};
use crate::i18n::T;
use gizlet_launcher::diagnostics::audio::{
    rk817_reg_name, AudioHardwareReport, PlaybackMux, Rk817Regmap,
};
use gizlet_launcher::diagnostics::DebugGpioPin;
use rayui::geom::Rect;
use rayui::icons;
use rayui::paint::Painter;
use rayui::platform::fonts::Weight;
use rayui::theme::{alpha, mix};

const SIDE_PAD: f32 = 36.0;
const ROW_H: f32 = 42.0;

pub fn draw(ui: &mut Ui, p: &mut Painter, app: &App, dt: f32) {
    chrome::page_title(p, app.t(T::AudioTestTitle));
    chrome::status(p, app);

    let state = &app.audio_test;
    let body_x = SIDE_PAD;
    let body_w = p.w - SIDE_PAD * 2.0;
    let body_y = TOP_H + 4.0;
    let body_h = p.h - BOTTOM_H - body_y - 6.0;
    let gap = 16.0;
    let left_w = ((body_w - gap) * 0.46).max(310.0);
    let right_x = body_x + left_w + gap;
    let right_w = body_w - left_w - gap;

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
    chrome::hints(
        p,
        app,
        &[
            ("B", back_label),
            ("L/R", app.t(T::AudioTestRegPage)),
            ("Y", app.t(T::AudioTestHintReset)),
            ("X", app.t(T::AudioTestHintSnapshot)),
            ("A", app.t(T::AudioTestHintPlay)),
        ],
    );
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
    let rows = AudioTestRow::ALL;
    let total = rows.len() as f32 * ROW_H;
    let sel = state.focus.min(rows.len() - 1);
    let sel_top = sel as f32 * ROW_H;
    let sel_bot = sel_top + ROW_H;
    let mut target = ui.audio_scroll;
    if sel_top - target < 0.0 {
        target = sel_top;
    }
    if sel_bot - target > h {
        target = sel_bot - h;
    }
    target = target.clamp(0.0, (total - h).max(0.0));
    ui.audio_scroll = approach(ui.audio_scroll, target, 18.0, dt);

    p.rect(x, y, w, h, 14.0, alpha(pal.surface, 0.72));
    p.outline(x, y, w, h, 14.0, 1.5, alpha(pal.outline, 0.65));

    p.push_clip(rayui::geom::Rect::new(x, y + 4.0, w, h - 8.0));
    for (idx, &row) in rows.iter().enumerate() {
        let ry = y + 4.0 + idx as f32 * ROW_H - ui.audio_scroll;
        if ry + ROW_H < y || ry > y + h {
            continue;
        }
        let focused = idx == sel;
        if focused {
            focus_card(p, x + 6.0, ry + 2.0, w - 16.0, ROW_H - 4.0, 10.0);
        } else {
            p.rect(
                x + 14.0,
                ry + ROW_H - 1.0,
                w - 28.0,
                1.0,
                0.0,
                alpha(pal.outline, 0.45),
            );
        }
        let (label, value, accent) = row_text(app, state, row);
        let cy = ry + ROW_H * 0.5;
        let lx = x + 16.0;
        let rx = x + w - 18.0;
        let vw = p.measure(&value, 17.0, Weight::Bold);
        let label_fit = p.fit(
            &label,
            (rx - lx - vw - 14.0).max(60.0),
            17.0,
            Weight::Regular,
        );
        p.text_mid(&label_fit, lx, cy, 17.0, Weight::Regular, pal.on_surface);
        let v_color = if accent {
            pal.primary
        } else {
            pal.on_surface_variant
        };
        if row == AudioTestRow::PlayStop && state.playing {
            icons::spinner(p, rx - vw - 14.0, cy, 7.0, 2.2, pal.primary);
        }
        p.text_right(&value, rx, cy, 17.0, Weight::Bold, v_color);
    }
    p.pop_clip();
    scroll_indicator(p, y + 4.0, h - 8.0, ui.audio_scroll, total);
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
        AudioTestRow::AlsaDevice => (
            t(T::AudioTestAlsaDevice),
            state.alsa_device.as_aplay_arg().into(),
            false,
        ),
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
            t(T::AudioTestRegmapToggle),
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
        p.rect(x, y, w, h, 14.0, alpha(pal.surface, 0.72));
        p.outline(x, y, w, h, 14.0, 1.5, alpha(pal.outline, 0.65));
        icons::spinner(p, x + w * 0.5, y + h * 0.5 - 16.0, 14.0, 3.0, pal.primary);
        p.text_center(
            app.t(T::OtaReading),
            x + w * 0.5,
            y + h * 0.5 + 18.0,
            18.0,
            Weight::Regular,
            pal.on_surface_variant,
        );
        return;
    };

    if state.regmap_expanded {
        draw_regmap_card(p, state, rep.rk817.as_ref(), bounds, true);
        return;
    }

    let gap = 8.0;
    let jack_h = 92.0;
    let clk_h = 106.0;
    let reg_h = (h - jack_h - clk_h - gap * 2.0).max(160.0);

    draw_jack_gpio_card(p, app, rep, Rect::new(x, y, w, jack_h));
    draw_clock_pcm_card(p, rep, Rect::new(x, y + jack_h + gap, w, clk_h));
    draw_regmap_card(
        p,
        state,
        rep.rk817.as_ref(),
        Rect::new(x, y + jack_h + clk_h + gap * 2.0, w, reg_h),
        false,
    );
}

fn draw_card_box(p: &Painter, bounds: Rect) {
    let pal = p.colors();
    p.rect(
        bounds.x,
        bounds.y,
        bounds.w,
        bounds.h,
        14.0,
        alpha(pal.surface, 0.85),
    );
    p.outline(
        bounds.x,
        bounds.y,
        bounds.w,
        bounds.h,
        14.0,
        1.5,
        alpha(pal.outline, 0.7),
    );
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
    let Rect { x, y, w, .. } = bounds;
    let pal = p.colors();
    draw_card_box(p, bounds);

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
    let header = p.fit(
        &format!("{board} · SW_HEADPHONE_INSERT"),
        w - 130.0,
        16.0,
        Weight::Bold,
    );
    p.text_mid(
        &header,
        x + 14.0,
        y + 20.0,
        16.0,
        Weight::Bold,
        pal.on_surface,
    );
    p.text_right(
        jack_str,
        x + w - 14.0,
        y + 20.0,
        16.0,
        Weight::Bold,
        jack_color,
    );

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
        w - 28.0,
        15.5,
        Weight::Regular,
    );
    p.text_mid(
        &line2,
        x + 14.0,
        y + 46.0,
        15.5,
        Weight::Regular,
        pal.on_surface_variant,
    );

    let hp_g = format_gpio_short(rep.gpio_hp_det.as_ref());
    let amp_g = format_gpio_short(rep.gpio_ext_amp.as_ref());
    let line3 = p.fit(
        &format!("GPIO2_PC6: {hp_g}  |  GPIO3_PA7: {amp_g}"),
        w - 28.0,
        15.5,
        Weight::Regular,
    );
    p.text_mid(
        &line3,
        x + 14.0,
        y + 72.0,
        15.5,
        Weight::Regular,
        pal.on_surface,
    );
}

fn draw_clock_pcm_card(p: &mut Painter, rep: &AudioHardwareReport, bounds: Rect) {
    let Rect { x, y, w, .. } = bounds;
    let pal = p.colors();
    draw_card_box(p, bounds);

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
            format!("{}/{}{db}", m.value, m.max)
        })
        .unwrap_or_else(|| "n/a".into());
    let line1 = p.fit(
        &format!("Mux: {mux} · IntSpk: {spk} · Master: {master}"),
        w - 28.0,
        16.0,
        Weight::Bold,
    );
    p.text_mid(
        &line1,
        x + 14.0,
        y + 21.0,
        16.0,
        Weight::Bold,
        pal.on_surface,
    );

    let clk = rep
        .clk_i2s1_out
        .as_ref()
        .map(|c| {
            format!(
                "clk_i2s1_out: {} Hz (en={} prep={})",
                c.rate_hz, c.enable_cnt, c.prepare_cnt
            )
        })
        .unwrap_or_else(|| "clk_i2s1_out: n/a".into());
    let line2 = p.fit(&clk, w - 28.0, 15.5, Weight::Regular);
    p.text_mid(
        &line2,
        x + 14.0,
        y + 51.0,
        15.5,
        Weight::Regular,
        pal.on_surface_variant,
    );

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
        w - 28.0,
        15.5,
        Weight::Regular,
    );
    let pcm_color = if rep.pcm_status.state == "RUNNING" {
        pal.primary
    } else {
        pal.on_surface
    };
    p.text_mid(
        &pcm_text,
        x + 14.0,
        y + 81.0,
        15.5,
        Weight::Regular,
        pcm_color,
    );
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

    let page_num = state.regmap_page + 1;
    let total_pages = AudioTestState::REGMAP_PAGES;
    let title = format!("RK817 Regmap 0x12..0x4f  [{page_num}/{total_pages}]");
    p.text_mid(
        &title,
        x + 14.0,
        y + 19.0,
        16.0,
        Weight::Bold,
        pal.on_surface,
    );

    let Some(map) = regmap else {
        p.text_mid(
            "regmap unavailable (requires debugfs)",
            x + 14.0,
            y + 52.0,
            16.0,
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
    let sum_fit = p.fit(&sum_line, w - 28.0, 15.0, Weight::Bold);
    p.text_mid(
        &sum_fit,
        x + 14.0,
        y + 42.0,
        15.0,
        Weight::Bold,
        pal.primary,
    );

    let vol_line = format!(
        "DAC Vol L/R: {} / {} dB  ·  MUTE(38):{}  CP(3f):{}",
        s.dac_voll_db
            .map_or_else(|| "--".into(), |d| format!("{d:.1}")),
        s.dac_volr_db
            .map_or_else(|| "--".into(), |d| format!("{d:.1}")),
        hex(s.ddac_mute_0x38),
        hex(s.ahp_cp_0x3f),
    );
    let vol_fit = p.fit(&vol_line, w - 28.0, 14.5, Weight::Regular);
    p.text_mid(
        &vol_fit,
        x + 14.0,
        y + 64.0,
        14.5,
        Weight::Regular,
        pal.on_surface_variant,
    );

    // Paged register block covering 0x12..=0x4f (62 registers across 4 pages of 16).
    let addrs: Vec<u8> = (0x12_u8..=0x4f_u8).collect();
    let per_page = 16;
    let start = (state.regmap_page * per_page).min(addrs.len());
    let end = (start + per_page).min(addrs.len());
    let slice = &addrs[start..end];

    let grid_y = y + 82.0;
    let grid_h = (h - 90.0).max(20.0);
    let cols = if expanded { 2 } else { 4 };
    let rows = slice.len().div_ceil(cols).max(1);
    let col_w = (w - 28.0) / cols as f32;
    let row_h = (grid_h / rows as f32).min(if expanded { 34.0 } else { 28.0 });

    for (i, &addr) in slice.iter().enumerate() {
        let c = i / rows;
        let r = i % rows;
        let rx = x + 14.0 + c as f32 * col_w;
        let ry = grid_y + r as f32 * row_h + row_h * 0.5;
        let val = map.registers.get(&addr).copied();
        let entry = if expanded {
            format!("{addr:02x} {:<15} {}", rk817_reg_name(addr), hex(val))
        } else {
            format!("{addr:02x}:{}", hex(val))
        };
        let entry_fit = p.fit(
            &entry,
            col_w - 8.0,
            if expanded { 15.0 } else { 15.5 },
            Weight::Regular,
        );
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
        p.text_mid(
            &entry_fit,
            rx,
            ry,
            if expanded { 15.0 } else { 15.5 },
            Weight::Regular,
            color,
        );
    }
}
