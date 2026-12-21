//! Interactive rumble and gamepad RGB LED state for `Page::ButtonTest`.

use crate::i18n::T;
use crate::input::{Capabilities, Controls, LedPosition};

/// Selectable rumble test pattern cycled with `Y` on `Page::ButtonTest`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum RumbleMode {
    #[default]
    Short,
    Pulse,
    StrongWeak,
    Off,
}

impl RumbleMode {
    pub const ALL: &'static [Self] = &[Self::Short, Self::Pulse, Self::StrongWeak, Self::Off];

    pub fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|&m| m == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }

    pub fn label(self) -> T {
        match self {
            Self::Short => T::ButtonTestModeShort,
            Self::Pulse => T::ButtonTestModePulse,
            Self::StrongWeak => T::ButtonTestModeDual,
            Self::Off => T::ButtonTestOff,
        }
    }
}

/// Selectable gamepad RGB LED test pattern cycled with `X` on `Page::ButtonTest`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum LedTestPattern {
    #[default]
    Off,
    Red,
    Green,
    Blue,
    Yellow,
    Cyan,
    Magenta,
    White,
    ZoneByZone,
    Marquee,
}

impl LedTestPattern {
    pub const ALL: &'static [Self] = &[
        Self::Off,
        Self::Red,
        Self::Green,
        Self::Blue,
        Self::Yellow,
        Self::Cyan,
        Self::Magenta,
        Self::White,
        Self::ZoneByZone,
        Self::Marquee,
    ];

    pub fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|&p| p == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }

    pub fn label(self) -> T {
        match self {
            Self::Off => T::ButtonTestOff,
            Self::Red => T::ButtonTestLedRed,
            Self::Green => T::ButtonTestLedGreen,
            Self::Blue => T::ButtonTestLedBlue,
            Self::Yellow => T::ButtonTestLedYellow,
            Self::Cyan => T::ButtonTestLedCyan,
            Self::Magenta => T::ButtonTestLedMagenta,
            Self::White => T::ButtonTestLedWhite,
            Self::ZoneByZone => T::ButtonTestLedZones,
            Self::Marquee => T::ButtonTestLedMarquee,
        }
    }

    pub const fn static_rgb(self) -> Option<(u8, u8, u8)> {
        match self {
            Self::Off => Some((0, 0, 0)),
            Self::Red => Some((255, 0, 0)),
            Self::Green => Some((0, 255, 0)),
            Self::Blue => Some((0, 0, 255)),
            Self::Yellow => Some((255, 220, 0)),
            Self::Cyan => Some((0, 230, 255)),
            Self::Magenta => Some((255, 0, 220)),
            Self::White => Some((255, 255, 255)),
            Self::ZoneByZone | Self::Marquee => None,
        }
    }
}

/// Hardware rumble action emitted by [`ButtonTestState::step_feedback`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RumbleCommand {
    None,
    Set {
        strong: f32,
        weak: f32,
        duration_ms: u32,
    },
    Stop,
}

/// Hardware LED action emitted by [`ButtonTestState::step_feedback`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LedCommand {
    Unchanged,
    Clear,
    SetAll(u8, u8, u8),
    SetZones(Vec<(usize, u8, u8, u8)>),
}

/// Combined hardware feedback delta for one frame of `Page::ButtonTest`.
#[derive(Clone, Debug, PartialEq)]
pub struct FeedbackCommand {
    pub rumble: RumbleCommand,
    pub led: LedCommand,
}

impl FeedbackCommand {
    /// Applies any changed rumble and LED commands to [`Controls`].
    pub fn apply(self, controls: &mut Controls) {
        match self.rumble {
            RumbleCommand::None => {}
            RumbleCommand::Set {
                strong,
                weak,
                duration_ms,
            } => controls.rumble(strong, weak, duration_ms),
            RumbleCommand::Stop => controls.stop_rumble(),
        }
        match self.led {
            LedCommand::Unchanged => {}
            LedCommand::Clear => controls.clear_leds(),
            LedCommand::SetAll(r, g, b) => controls.set_led(r, g, b),
            LedCommand::SetZones(zones) => {
                for (idx, r, g, b) in zones {
                    controls.set_led_zone(idx, r, g, b);
                }
            }
        }
    }
}

/// Holds rumble and RGB LED test state for `Page::ButtonTest`.
#[derive(Clone, Debug, Default)]
pub struct ButtonTestState {
    pub caps: Capabilities,
    /// True once real controller capabilities have been populated via `enter` or `set_capabilities`.
    pub caps_probed: bool,
    pub rumble_mode: RumbleMode,
    pub led_pattern: LedTestPattern,
    pub active_strong: f32,
    pub active_weak: f32,
    pub led_preview: Vec<(u8, u8, u8)>,
    a_rumble_timer: f32,
    a_pulse_phase: f32,
    was_rumbling: bool,
    led_anim_timer: f32,
    led_step: usize,
    last_led_output: Option<Vec<(u8, u8, u8)>>,
}

const ZONE_CYCLE_COLORS: [(u8, u8, u8); 6] = [
    (255, 0, 0),
    (0, 255, 0),
    (0, 0, 255),
    (255, 220, 0),
    (0, 230, 255),
    (255, 0, 220),
];

impl ButtonTestState {
    /// Resets transient test state and records freshly discovered device capabilities.
    pub fn enter(&mut self, caps: Capabilities) {
        *self = Self {
            caps,
            caps_probed: true,
            ..Self::default()
        };
    }

    /// Updates capabilities without disrupting active pattern selection.
    pub fn set_capabilities(&mut self, caps: Capabilities) {
        self.caps_probed = true;
        if self.caps != caps {
            self.caps = caps;
            self.last_led_output = None;
        }
    }

    /// Clears active state when leaving `Page::ButtonTest`.
    pub fn leave(&mut self) {
        self.caps_probed = false;
        self.rumble_mode = RumbleMode::Short;
        self.led_pattern = LedTestPattern::Off;
        self.active_strong = 0.0;
        self.active_weak = 0.0;
        self.a_rumble_timer = 0.0;
        self.a_pulse_phase = 0.0;
        self.was_rumbling = false;
        self.led_anim_timer = 0.0;
        self.led_step = 0;
        self.led_preview.clear();
        self.last_led_output = None;
    }

    /// Cycles rumble test mode (`Y`). Stops rumble immediately if switched to `Off`.
    pub fn cycle_rumble_mode(&mut self) {
        self.rumble_mode = self.rumble_mode.next();
        if self.rumble_mode == RumbleMode::Off {
            self.a_rumble_timer = 0.0;
            self.active_strong = 0.0;
            self.active_weak = 0.0;
        }
    }

    /// Triggers or toggles the `A`-button rumble test according to the active mode.
    pub fn trigger_rumble(&mut self) {
        match self.rumble_mode {
            RumbleMode::Short => {
                self.a_rumble_timer = 0.22;
            }
            RumbleMode::Pulse => {
                if self.a_rumble_timer > 0.0 {
                    self.a_rumble_timer = 0.0;
                } else {
                    self.a_rumble_timer = 1.8;
                    self.a_pulse_phase = 0.0;
                }
            }
            RumbleMode::StrongWeak => {
                if self.a_rumble_timer > 0.0 {
                    self.a_rumble_timer = 0.0;
                } else {
                    self.a_rumble_timer = 1.2;
                }
            }
            RumbleMode::Off => {
                self.a_rumble_timer = 0.0;
            }
        }
    }

    /// Cycles the gamepad RGB LED test pattern (`X`).
    pub fn cycle_led_pattern(&mut self) {
        self.led_pattern = self.led_pattern.next();
        self.led_anim_timer = 0.0;
        self.led_step = 0;
        self.last_led_output = None;
    }

    /// Advances rumble/LED state by `dt` seconds and emits only changed hardware commands.
    pub fn step_feedback(
        &mut self,
        l2_pull: f32,
        r2_pull: f32,
        a_held: bool,
        dt: f32,
    ) -> FeedbackCommand {
        let dt = dt.max(0.0);
        if self.a_rumble_timer > 0.0 {
            self.a_rumble_timer = (self.a_rumble_timer - dt).max(0.0);
        }

        let (a_strong, a_weak): (f32, f32) = match self.rumble_mode {
            RumbleMode::Off => {
                self.a_rumble_timer = 0.0;
                (0.0, 0.0)
            }
            RumbleMode::Short => {
                if self.a_rumble_timer > 0.0 {
                    (0.9, 0.6)
                } else {
                    (0.0, 0.0)
                }
            }
            RumbleMode::Pulse => {
                if self.a_rumble_timer > 0.0 || a_held {
                    self.a_pulse_phase = (self.a_pulse_phase + dt) % 0.36;
                    if self.a_pulse_phase < 0.18 {
                        (0.9, 0.7)
                    } else {
                        (0.0, 0.0)
                    }
                } else {
                    self.a_pulse_phase = 0.0;
                    (0.0, 0.0)
                }
            }
            RumbleMode::StrongWeak => {
                if self.a_rumble_timer > 0.0 || a_held {
                    (1.0, 1.0)
                } else {
                    (0.0, 0.0)
                }
            }
        };

        let (trig_strong, trig_weak) = if self.rumble_mode == RumbleMode::Off {
            (0.0, 0.0)
        } else {
            let r2 = if r2_pull > 0.03 {
                r2_pull.clamp(0.0, 1.0)
            } else {
                0.0
            };
            let l2 = if l2_pull > 0.03 {
                l2_pull.clamp(0.0, 1.0)
            } else {
                0.0
            };
            (r2, l2)
        };

        let strong = a_strong.max(trig_strong);
        let weak = a_weak.max(trig_weak);
        self.active_strong = strong;
        self.active_weak = weak;

        let rumble = if strong > 0.0 || weak > 0.0 {
            self.was_rumbling = true;
            RumbleCommand::Set {
                strong,
                weak,
                duration_ms: 140,
            }
        } else if self.was_rumbling {
            self.was_rumbling = false;
            RumbleCommand::Stop
        } else {
            RumbleCommand::None
        };

        let led = self.step_leds(dt);
        FeedbackCommand { rumble, led }
    }

    fn step_leds(&mut self, dt: f32) -> LedCommand {
        let zone_count = self.caps.leds.len().max(1);
        let period = match self.led_pattern {
            LedTestPattern::ZoneByZone => Some(0.35),
            LedTestPattern::Marquee => Some(0.14),
            _ => None,
        };
        if let Some(step_secs) = period {
            self.led_anim_timer += dt;
            if self.led_anim_timer >= step_secs {
                self.led_anim_timer %= step_secs;
                self.led_step = self.led_step.wrapping_add(1);
            }
        }

        let colors = self.compute_zone_colors(zone_count);
        self.led_preview = colors.clone();
        if self.last_led_output.as_ref() == Some(&colors) {
            return LedCommand::Unchanged;
        }
        self.last_led_output = Some(colors.clone());

        if self.caps.leds.is_empty() {
            // Keep preview updated while avoiding needless driver writes if none exist,
            // except Clear when explicitly Off so any transient device state resets.
            return if self.led_pattern == LedTestPattern::Off {
                LedCommand::Clear
            } else {
                LedCommand::Unchanged
            };
        }

        if self.led_pattern == LedTestPattern::Off {
            return LedCommand::Clear;
        }
        if let Some((r, g, b)) = self.led_pattern.static_rgb() {
            return LedCommand::SetAll(r, g, b);
        }
        LedCommand::SetZones(
            colors
                .into_iter()
                .enumerate()
                .map(|(idx, (r, g, b))| (idx, r, g, b))
                .collect(),
        )
    }

    fn compute_zone_colors(&self, zone_count: usize) -> Vec<(u8, u8, u8)> {
        if let Some(rgb) = self.led_pattern.static_rgb() {
            return vec![rgb; zone_count];
        }
        match self.led_pattern {
            LedTestPattern::ZoneByZone => {
                if zone_count == 1 {
                    let c = ZONE_CYCLE_COLORS[self.led_step % ZONE_CYCLE_COLORS.len()];
                    vec![c]
                } else {
                    let active = self.led_step % zone_count;
                    let color = ZONE_CYCLE_COLORS[self.led_step % ZONE_CYCLE_COLORS.len()];
                    (0..zone_count)
                        .map(|idx| if idx == active { color } else { (0, 0, 0) })
                        .collect()
                }
            }
            LedTestPattern::Marquee => (0..zone_count)
                .map(|idx| {
                    let hue = ((self.led_step * 36 + idx * 90) % 360) as f32;
                    hsv_to_rgb(hue, 1.0, 1.0)
                })
                .collect(),
            _ => vec![(0, 0, 0); zone_count],
        }
    }
}

/// Concise short tag for an `LedPosition` in status badges.
pub fn led_position_label(pos: LedPosition) -> T {
    match pos {
        LedPosition::All => T::ButtonTestZoneAll,
        LedPosition::Left => T::ButtonTestZoneLeft,
        LedPosition::Right => T::ButtonTestZoneRight,
        LedPosition::Center => T::ButtonTestZoneCenter,
    }
}

fn hsv_to_rgb(h_deg: f32, s: f32, v: f32) -> (u8, u8, u8) {
    let c = v * s;
    let sector = (h_deg / 60.0).rem_euclid(6.0);
    let x = c * (1.0 - (sector % 2.0 - 1.0).abs());
    let m = v - c;
    let (r1, g1, b1) = match sector as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    (
        ((r1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((g1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((b1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
    )
}
