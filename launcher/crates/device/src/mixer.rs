//! The sound card's controls, read and set with `amixer`, on RK817 and Allwinner codecs.

use std::io;
use std::process::Command;

/// `Playback Mux` ALSA enum setting on RK817 sound cards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaybackMux {
    Spk,
    Hp,
    Other(String),
}

impl PlaybackMux {
    pub fn as_amixer_arg(&self) -> &str {
        match self {
            Self::Spk => "SPK",
            Self::Hp => "HP",
            Self::Other(s) => s.as_str(),
        }
    }
}

/// Parsed numeric volume & switch values from an `amixer` simple control.
#[derive(Debug, Clone, PartialEq)]
pub struct MixerVolume {
    pub value: i64,
    pub min: i64,
    pub max: i64,
    pub db: Option<f32>,
    pub switch_on: Option<bool>,
}

/// Summary of one simple control in `amixer -c <card> scontents`.
#[derive(Debug, Clone, PartialEq)]
pub struct SimpleMixerControl {
    pub name: String,
    pub items: Vec<String>,
    pub item0: Option<String>,
    pub volume: Option<MixerVolume>,
    pub switch_on: Option<bool>,
}

/// Parsed `amixer -c <card> scontents` state covering RK817 & Allwinner codecs.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MixerState {
    pub playback_mux: Option<PlaybackMux>,
    pub playback_mux_items: Vec<String>,
    pub internal_speakers: Option<bool>,
    pub speaker: Option<bool>,
    pub master: Option<MixerVolume>,
    pub dac: Option<MixerVolume>,
    pub line_out: Option<MixerVolume>,
    pub headphone: Option<MixerVolume>,
    pub controls: Vec<SimpleMixerControl>,
}

/// Parses full `amixer -c <card> scontents` output.
pub fn parse_amixer_scontents(raw: &str) -> MixerState {
    let mut controls = Vec::new();
    let mut current: Option<SimpleMixerControl> = None;
    let mut current_min = 0_i64;
    let mut current_max = 255_i64;

    let flush = |cur: &mut Option<SimpleMixerControl>, out: &mut Vec<SimpleMixerControl>| {
        if let Some(c) = cur.take() {
            out.push(c);
        }
    };

    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("Simple mixer control ") {
            flush(&mut current, &mut controls);
            current_min = 0;
            current_max = 255;
            let name = parse_amixer_control_name(rest);
            current = Some(SimpleMixerControl {
                name,
                items: Vec::new(),
                item0: None,
                volume: None,
                switch_on: None,
            });
            continue;
        }
        let Some(ctrl) = current.as_mut() else {
            continue;
        };
        let trimmed = line.trim();
        if let Some(items_str) = trimmed.strip_prefix("Items:") {
            ctrl.items = parse_quoted_items(items_str);
        } else if let Some(item0_str) = trimmed.strip_prefix("Item0:") {
            ctrl.item0 = Some(trim_quotes(item0_str));
        } else if let Some(limits) = trimmed.strip_prefix("Limits:") {
            if let Some((min, max)) = parse_limits(limits) {
                current_min = min;
                current_max = max;
            }
        } else if trimmed.starts_with("Mono:") || trimmed.starts_with("Front Left:") {
            let switch_on = parse_bracket_switch(trimmed);
            if ctrl.switch_on.is_none() {
                ctrl.switch_on = switch_on;
            }
            if let Some(val) = parse_playback_number(trimmed) {
                let db = parse_bracket_db(trimmed);
                if ctrl.volume.is_none() {
                    ctrl.volume = Some(MixerVolume {
                        value: val,
                        min: current_min,
                        max: current_max,
                        db,
                        switch_on,
                    });
                }
            }
        }
    }
    flush(&mut current, &mut controls);

    let mut state = MixerState {
        controls,
        ..MixerState::default()
    };

    for ctrl in &state.controls {
        match ctrl.name.as_str() {
            "Playback Mux" => {
                state.playback_mux_items = ctrl.items.clone();
                state.playback_mux = ctrl.item0.as_deref().map(|v| match v {
                    "SPK" => PlaybackMux::Spk,
                    "HP" => PlaybackMux::Hp,
                    other => PlaybackMux::Other(other.to_string()),
                });
            }
            "Internal Speakers" => {
                state.internal_speakers = ctrl.switch_on;
            }
            "Speaker" => {
                state.speaker = ctrl.switch_on;
            }
            "Master" => {
                state.master = ctrl.volume.clone();
            }
            "DAC" => {
                state.dac = ctrl.volume.clone();
            }
            "Line Out" => {
                state.line_out = ctrl.volume.clone();
            }
            "Headphone" => {
                state.headphone = ctrl.volume.clone();
            }
            _ => {}
        }
    }

    state
}

fn parse_amixer_control_name(rest: &str) -> String {
    let trimmed = rest.trim();
    if let Some(after_quote) = trimmed.strip_prefix('\'') {
        if let Some(end) = after_quote.find('\'') {
            return after_quote[..end].to_string();
        }
    }
    trimmed
        .split(',')
        .next()
        .unwrap_or(trimmed)
        .trim()
        .to_string()
}

pub fn trim_quotes(raw: &str) -> String {
    raw.trim()
        .trim_matches('\'')
        .trim_matches('"')
        .trim()
        .to_string()
}

fn parse_quoted_items(raw: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut rest = raw;
    while let Some(start) = rest.find('\'') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('\'') else {
            break;
        };
        items.push(after[..end].to_string());
        rest = &after[end + 1..];
    }
    items
}

fn parse_limits(raw: &str) -> Option<(i64, i64)> {
    let playback = raw.split("Capture").next().unwrap_or(raw);
    let mut nums = Vec::new();
    for tok in playback.split_whitespace() {
        if let Ok(n) = tok.parse::<i64>() {
            nums.push(n);
        }
    }
    if nums.len() >= 2 {
        Some((nums[0], nums[1]))
    } else {
        None
    }
}

fn parse_bracket_switch(line: &str) -> Option<bool> {
    if line.contains("[on]") {
        Some(true)
    } else if line.contains("[off]") {
        Some(false)
    } else {
        None
    }
}

fn parse_playback_number(line: &str) -> Option<i64> {
    let (_, rhs) = line.split_once(':')?;
    let rhs = rhs.trim();
    for tok in rhs.split_whitespace() {
        if tok == "Playback" {
            continue;
        }
        if let Ok(n) = tok.parse::<i64>() {
            return Some(n);
        }
        if tok.starts_with('[') {
            break;
        }
    }
    None
}

fn parse_bracket_db(line: &str) -> Option<f32> {
    let mut rest = line;
    while let Some(open) = rest.find('[') {
        let after = &rest[open + 1..];
        let Some(close) = after.find(']') else {
            break;
        };
        let inside = after[..close].trim();
        if let Some(db) = inside
            .strip_suffix("dB")
            .and_then(|num| num.trim().parse::<f32>().ok())
        {
            return Some(db);
        }
        rest = &after[close + 1..];
    }
    None
}

/// Runs `amixer -c <card> <args...>` and returns stdout.
pub fn run_amixer(card: u32, args: &[&str]) -> io::Result<String> {
    let card_s = card.to_string();
    let mut cmd = Command::new("amixer");
    cmd.arg("-c").arg(&card_s).args(args);
    let out = gizlet_base::process::isolate_child(&mut cmd).output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(io::Error::other(format!(
            "amixer -c {card} {} failed: {}",
            args.join(" "),
            stderr.trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Reads and parses all simple mixer controls for `card`.
pub fn read_mixer(card: u32) -> io::Result<MixerState> {
    let raw = run_amixer(card, &["scontents"])?;
    Ok(parse_amixer_scontents(&raw))
}

/// Queries one simple mixer control via `amixer -c <card> sget <control>`.
pub fn sget_control(card: u32, control: &str) -> io::Result<String> {
    run_amixer(card, &["sget", control])
}

/// Sets `Playback Mux` (`SPK` or `HP`).
pub fn set_playback_mux(card: u32, mux: &PlaybackMux) -> io::Result<()> {
    run_amixer(card, &["sset", "Playback Mux", mux.as_amixer_arg()]).map(|_| ())
}

/// Sets a named ALSA simple mixer playback switch (`on` or `off`).
pub fn set_mixer_switch(card: u32, control: &str, on: bool) -> io::Result<()> {
    let arg = if on { "on" } else { "off" };
    run_amixer(card, &["-q", "--", "sset", control, arg]).map(|_| ())
}

/// Sets a named ALSA simple mixer integer playback volume.
pub fn set_mixer_volume(card: u32, control: &str, level: i64) -> io::Result<()> {
    let v = level.to_string();
    run_amixer(card, &["-q", "--", "sset", control, &v]).map(|_| ())
}

/// Sets R36MAX2 `Internal Speakers` external amp switch (`on` or `off`).
pub fn set_internal_speakers(card: u32, on: bool) -> io::Result<()> {
    set_mixer_switch(card, "Internal Speakers", on)
}

/// Sets `Master` playback volume (`0..=255`).
pub fn set_master_volume(card: u32, level: u8) -> io::Result<()> {
    set_mixer_volume(card, "Master", i64::from(level))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_an_rk817s_controls() {
        let scontents = "\
Simple mixer control 'Master',0
  Capabilities: pvolume pvolume-joined
  Playback channels: Mono
  Limits: Playback 0 - 255
  Mono: Playback 195 [-22.50dB]
Simple mixer control 'Internal Speakers',0
  Capabilities: pswitch pswitch-joined
  Playback channels: Mono
  Mono: Playback [on]
Simple mixer control 'Playback Mux',0
  Capabilities: enum
  Items: 'HP' 'SPK'
  Item0: 'HP'
Simple mixer control 'DAC',0
  Capabilities: pvolume
  Playback channels: Front Left - Front Right
  Limits: Playback 0 - 255
  Front Left: Playback 255 [0.00dB]
  Front Right: Playback 255 [0.00dB]
";
        let mixer = parse_amixer_scontents(scontents);
        assert_eq!(mixer.playback_mux, Some(PlaybackMux::Hp));
        assert_eq!(mixer.playback_mux_items, vec!["HP", "SPK"]);
        assert_eq!(mixer.internal_speakers, Some(true));
        let master = mixer.master.as_ref().unwrap();
        assert_eq!(master.value, 195);
        assert_eq!(master.max, 255);
        assert_eq!(master.db, Some(-22.5));
        assert_eq!(mixer.dac.as_ref().unwrap().value, 255);
    }

    #[test]
    fn parses_an_allwinner_codecs_controls() {
        let raw = "\
Simple mixer control 'Line Out',0
  Capabilities: pvolume pvolume-joined pswitch pswitch-joined
  Limits: Playback 0 - 31
  Mono: Playback 28 [90%] [-4.50dB] [on]
Simple mixer control 'DAC',0
  Capabilities: pvolume
  Limits: Playback 0 - 63
  Front Left: Playback 63 [100%] [0.00dB]
Simple mixer control 'Speaker',0
  Capabilities: pswitch pswitch-joined
  Mono: Playback [on]
Simple mixer control 'Headphone',0
  Capabilities: pvolume
  Limits: Playback 0 - 7
  Front Left: Playback 7 [100%] [0.00dB]
";
        let mixer = parse_amixer_scontents(raw);
        assert_eq!(mixer.line_out.as_ref().map(|v| (v.value, v.max, v.db)), Some((28, 31, Some(-4.5))));
        assert_eq!(mixer.dac.as_ref().map(|v| (v.value, v.max)), Some((63, 63)));
        assert_eq!(mixer.speaker, Some(true));
        assert_eq!(mixer.headphone.as_ref().map(|v| (v.value, v.max)), Some((7, 7)));
    }
}
