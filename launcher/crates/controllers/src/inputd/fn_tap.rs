//! Pure single-tap vs double-tap state machine for physical `FN` (`BTN_MODE`) on Player 1 (`slot0`).
//!
//! Design contract:
//! - Reuses [`gizlet_device::fn_debounce::FnDebounce`] (`60 ms` post-release cooldown) to
//!   filter 5–50 ms tactile microswitch & SARADC release chatter before tap counting.
//! - **Tap #1 press (`t = 0 ms`)**: immediately emits `pre_capture = true` so `system-ui`
//!   snapshots the clean active DRM frame into RAM at `0 ms` without opening the menu,
//!   pausing the game, or interrupting held right-hand buttons (e.g. holding `Y` to shoot).
//! - **Tap #2 press (within [`DOUBLE_TAP_WINDOW`] = 230 ms after Tap #1 release)**:
//!   emits `commit_screenshot = true` and suppresses `BTN_MODE` completely (zero menu flash).
//! - **Single tap (timeout expires with no Tap #2)**: emits a guaranteed
//!   [`SINGLE_TAP_MODE_PULSE`] (60 ms) `BTN_MODE` pulse to open the FN menu / Quick drawer.
//! - **Sustained hold (`>= HOLD_PASSTHROUGH_THRESHOLD`)**: passes `BTN_MODE` through directly.
//! - **Bypass (`ButtonTest` / `UsbGamepad`) & seeded held state**: passes raw `BTN_MODE`
//!   through at `0 ms` with zero pre-capture or screenshot side effects.
//! - Completely orthogonal to Hold-`SELECT` virtual FN (`SelectHoldFilter`), which merges
//!   into `mode_out` after this filter so no-FN handhelds pay zero extra delay.

use gizlet_device::fn_debounce::FnDebounce;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// Post-release window after Tap #1 during which a debounced Tap #2 commits a screenshot.
pub const DOUBLE_TAP_WINDOW: Duration = Duration::from_millis(230);

/// Continuous physical `FN` hold duration after which `BTN_MODE` passes through directly.
pub const HOLD_PASSTHROUGH_THRESHOLD: Duration = Duration::from_millis(320);

/// Guaranteed virtual `BTN_MODE` pulse duration for a single tap (exceeds `system-ui`'s
/// 40 ms `EVIOCGKEY` probe interval).
pub const SINGLE_TAP_MODE_PULSE: Duration = Duration::from_millis(60);

/// Output of filtering one `slot0` physical device's raw `BTN_MODE` state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FnTapOutput {
    pub mode_out: bool,
    pub pre_capture: bool,
    pub commit_screenshot: bool,
}

impl FnTapOutput {
    pub fn merge(self, other: Self) -> Self {
        Self {
            mode_out: self.mode_out || other.mode_out,
            pre_capture: self.pre_capture || other.pre_capture,
            commit_screenshot: self.commit_screenshot || other.commit_screenshot,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum TapPhase {
    #[default]
    Idle,
    FirstDown { since: Instant },
    WaitSecond { until: Instant },
    DoubleDown,
    ModePulse { until: Instant },
    PassedThrough { min_until: Option<Instant> },
}

#[derive(Clone, Debug, Default)]
struct DeviceTapState {
    phase: TapPhase,
    raw_down: bool,
    debounce: FnDebounce,
}

impl DeviceTapState {
    fn deadline(&self) -> Option<Instant> {
        match self.phase {
            TapPhase::FirstDown { since } => Some(since + HOLD_PASSTHROUGH_THRESHOLD),
            TapPhase::WaitSecond { until } | TapPhase::ModePulse { until } => Some(until),
            TapPhase::Idle | TapPhase::DoubleDown | TapPhase::PassedThrough { .. } => None,
        }
    }

    fn is_clean_idle(&self) -> bool {
        self.phase == TapPhase::Idle && !self.raw_down
    }

    fn step(&mut self, raw_mode: bool, bypass: bool, now: Instant) -> FnTapOutput {
        let rising = raw_mode && !self.raw_down;
        let falling = !raw_mode && self.raw_down;
        self.raw_down = raw_mode;

        if bypass {
            self.debounce.reset();
            self.phase = if raw_mode { TapPhase::PassedThrough { min_until: None } } else { TapPhase::Idle };
            return FnTapOutput { mode_out: raw_mode, ..FnTapOutput::default() };
        }

        if falling {
            self.debounce.on_release(now);
        }

        match self.phase {
            TapPhase::Idle => {
                if rising && self.debounce.on_press(now) {
                    self.phase = TapPhase::FirstDown { since: now };
                    FnTapOutput { pre_capture: true, ..FnTapOutput::default() }
                } else {
                    FnTapOutput::default()
                }
            }
            TapPhase::FirstDown { since } => {
                if !raw_mode {
                    self.phase = TapPhase::WaitSecond { until: now + DOUBLE_TAP_WINDOW };
                    FnTapOutput::default()
                } else if now.saturating_duration_since(since) >= HOLD_PASSTHROUGH_THRESHOLD {
                    self.phase = TapPhase::PassedThrough { min_until: Some(now + SINGLE_TAP_MODE_PULSE) };
                    FnTapOutput { mode_out: true, ..FnTapOutput::default() }
                } else {
                    FnTapOutput::default()
                }
            }
            TapPhase::WaitSecond { until } => {
                if rising {
                    if self.debounce.on_press(now) {
                        if now <= until {
                            self.phase = TapPhase::DoubleDown;
                            return FnTapOutput { commit_screenshot: true, ..FnTapOutput::default() };
                        }
                        self.phase = TapPhase::FirstDown { since: now };
                        return FnTapOutput { pre_capture: true, ..FnTapOutput::default() };
                    }
                    // Contact chatter inside the 60 ms post-release debounce window: ignore.
                    return FnTapOutput::default();
                }
                if !raw_mode {
                    if now >= until {
                        self.phase = TapPhase::ModePulse { until: now + SINGLE_TAP_MODE_PULSE };
                        return FnTapOutput { mode_out: true, ..FnTapOutput::default() };
                    }
                    FnTapOutput::default()
                } else if now >= until {
                    // A bounced second press stayed held past the double-tap window:
                    // transition cleanly to hold passthrough so poll_timeout_ms never spins.
                    self.phase = TapPhase::PassedThrough { min_until: Some(now + SINGLE_TAP_MODE_PULSE) };
                    FnTapOutput { mode_out: true, ..FnTapOutput::default() }
                } else {
                    FnTapOutput::default()
                }
            }
            TapPhase::DoubleDown => {
                if !raw_mode {
                    self.phase = TapPhase::Idle;
                }
                FnTapOutput::default()
            }
            TapPhase::ModePulse { until } => {
                if rising && self.debounce.on_press(now) {
                    self.phase = TapPhase::FirstDown { since: now };
                    FnTapOutput { mode_out: false, pre_capture: true, commit_screenshot: false }
                } else if now >= until {
                    self.phase = TapPhase::Idle;
                    FnTapOutput::default()
                } else {
                    FnTapOutput { mode_out: true, ..FnTapOutput::default() }
                }
            }
            TapPhase::PassedThrough { min_until } => {
                if raw_mode {
                    FnTapOutput { mode_out: true, ..FnTapOutput::default() }
                } else if let Some(until) = min_until.filter(|&u| now < u) {
                    self.phase = TapPhase::ModePulse { until };
                    FnTapOutput { mode_out: true, ..FnTapOutput::default() }
                } else {
                    self.phase = TapPhase::Idle;
                    FnTapOutput::default()
                }
            }
        }
    }
}

/// Per-device physical `BTN_MODE` single/double-tap gesture filter for Player 1 (`slot0`).
#[derive(Clone, Debug, Default)]
pub struct FnTapFilter {
    devices: BTreeMap<String, DeviceTapState>,
}

impl FnTapFilter {
    /// Seeds initial `BTN_MODE` state from `EVIOCGKEY` (on device open or `SYN_DROPPED` resync).
    pub fn seed_state(&mut self, device_id: &str, mode_held: bool) {
        if mode_held {
            self.devices.insert(
                device_id.to_string(),
                DeviceTapState {
                    phase: TapPhase::PassedThrough { min_until: None },
                    raw_down: true,
                    debounce: FnDebounce::default(),
                },
            );
        } else {
            self.devices.remove(device_id);
        }
    }

    pub fn remove_device(&mut self, device_id: &str) {
        self.devices.remove(device_id);
    }

    pub fn retain_devices(&mut self, active_slot0_ids: &[&str]) {
        self.devices.retain(|id, _| active_slot0_ids.iter().any(|&a| a == id.as_str()));
    }

    pub fn reset_all(&mut self) {
        self.devices.clear();
    }

    pub fn update(&mut self, device_id: &str, raw_mode: bool, bypass: bool, now: Instant) -> FnTapOutput {
        let entry = self.devices.entry(device_id.to_string()).or_default();
        let out = entry.step(raw_mode, bypass, now);
        // Keep entry briefly when debounce cooldown may still be active; only drop once
        // completely idle and no timers remain (or keep small per-device map bounded by slot0).
        let _ = entry.is_clean_idle();
        out
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        self.devices.values().filter_map(DeviceTapState::deadline).min()
    }

    pub fn has_due_deadline(&self, now: Instant) -> bool {
        self.next_deadline().is_some_and(|d| now >= d)
    }

    pub fn poll_timeout_ms(&self, base_timeout_ms: i32, now: Instant) -> i32 {
        let Some(deadline) = self.next_deadline() else {
            return base_timeout_ms;
        };
        if deadline <= now {
            return 0;
        }
        let rem = deadline.saturating_duration_since(now);
        let ms = rem.as_millis().min(base_timeout_ms.max(0) as u128) as i32;
        if ms == 0 { 1 } else { ms }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn single_tap_precaptures_then_emits_60ms_mode_pulse() {
        let mut f = FnTapFilter::default();
        let t0 = Instant::now();

        let o1 = f.update("builtin", true, false, t0);
        assert_eq!(o1, FnTapOutput { mode_out: false, pre_capture: true, commit_screenshot: false });

        let o2 = f.update("builtin", false, false, t0 + ms(70));
        assert_eq!(o2, FnTapOutput::default());
        assert_eq!(f.next_deadline(), Some(t0 + ms(70) + DOUBLE_TAP_WINDOW));

        // Window expires with no 2nd tap -> emits 60 ms BTN_MODE pulse.
        let t_fire = t0 + ms(70) + DOUBLE_TAP_WINDOW;
        let o3 = f.update("builtin", false, false, t_fire);
        assert_eq!(o3, FnTapOutput { mode_out: true, pre_capture: false, commit_screenshot: false });

        let o4 = f.update("builtin", false, false, t_fire + ms(40));
        assert!(o4.mode_out);

        let o5 = f.update("builtin", false, false, t_fire + SINGLE_TAP_MODE_PULSE);
        assert_eq!(o5, FnTapOutput::default());
        assert_eq!(f.next_deadline(), None);
    }

    #[test]
    fn release_chatter_inside_60ms_debounce_never_triggers_double_tap_screenshot() {
        let mut f = FnTapFilter::default();
        let t0 = Instant::now();

        assert!(f.update("builtin", true, false, t0).pre_capture);
        assert_eq!(f.update("builtin", false, false, t0 + ms(60)), FnTapOutput::default());

        // Hardware microswitch / SARADC chatter at +15 ms and +35 ms after release.
        let b1 = f.update("builtin", true, false, t0 + ms(75));
        assert_eq!(b1, FnTapOutput::default(), "15 ms bounce must be suppressed");
        assert_eq!(f.update("builtin", false, false, t0 + ms(85)), FnTapOutput::default());
        let b2 = f.update("builtin", true, false, t0 + ms(105));
        assert_eq!(b2, FnTapOutput::default(), "trailing bounce within 60 ms must be suppressed");
        assert_eq!(f.update("builtin", false, false, t0 + ms(115)), FnTapOutput::default());

        // Window expires -> single tap opens menu cleanly, zero screenshot committed.
        let t_end = t0 + ms(60) + DOUBLE_TAP_WINDOW;
        let out = f.update("builtin", false, false, t_end);
        assert!(out.mode_out && !out.commit_screenshot);
    }

    #[test]
    fn deliberate_double_tap_commits_screenshot_without_emitting_mode() {
        let mut f = FnTapFilter::default();
        let t0 = Instant::now();

        // Tap #1 at 0 ms -> 0 ms pre-capture.
        let o1 = f.update("builtin", true, false, t0);
        assert!(o1.pre_capture && !o1.mode_out && !o1.commit_screenshot);
        assert_eq!(f.update("builtin", false, false, t0 + ms(60)), FnTapOutput::default());

        // Tap #2 at 110 ms after release (well past 60 ms debounce, inside 230 ms window).
        let o2 = f.update("builtin", true, false, t0 + ms(170));
        assert_eq!(o2, FnTapOutput { mode_out: false, pre_capture: false, commit_screenshot: true });

        // Holding Tap #2 down does not emit BTN_MODE or re-fire.
        assert_eq!(f.update("builtin", true, false, t0 + ms(220)), FnTapOutput::default());
        assert_eq!(f.update("builtin", false, false, t0 + ms(240)), FnTapOutput::default());
        assert_eq!(f.next_deadline(), None);
    }

    #[test]
    fn bypass_and_seeded_held_pass_mode_through_at_zero_latency() {
        let mut f = FnTapFilter::default();
        let t0 = Instant::now();

        let o = f.update("builtin", true, true, t0);
        assert_eq!(o, FnTapOutput { mode_out: true, pre_capture: false, commit_screenshot: false });
        assert_eq!(f.update("builtin", false, true, t0 + ms(20)), FnTapOutput::default());

        f.seed_state("builtin", true);
        let seeded = f.update("builtin", true, false, t0 + ms(50));
        assert_eq!(seeded, FnTapOutput { mode_out: true, pre_capture: false, commit_screenshot: false });
        assert_eq!(f.update("builtin", false, false, t0 + ms(80)), FnTapOutput::default());
    }

    #[test]
    fn hold_passthrough_released_right_after_threshold_keeps_60ms_minimum_pulse() {
        let mut f = FnTapFilter::default();
        let t0 = Instant::now();

        assert!(f.update("builtin", true, false, t0).pre_capture);
        let t_hold = t0 + HOLD_PASSTHROUGH_THRESHOLD;
        let o_hold = f.update("builtin", true, false, t_hold);
        assert!(o_hold.mode_out);

        // Release 10 ms after hold passthrough started -> must still keep BTN_MODE high
        // until 60 ms have elapsed so system-ui's 40 ms EVIOCGKEY probe never misses it.
        let o_rel = f.update("builtin", false, false, t_hold + ms(10));
        assert!(o_rel.mode_out);
        assert_eq!(f.next_deadline(), Some(t_hold + SINGLE_TAP_MODE_PULSE));

        assert!(f.update("builtin", false, false, t_hold + ms(50)).mode_out);
        assert_eq!(f.update("builtin", false, false, t_hold + SINGLE_TAP_MODE_PULSE), FnTapOutput::default());
        assert_eq!(f.next_deadline(), None);
    }

    #[test]
    fn rejected_second_press_held_past_deadline_transitions_cleanly_without_spinning() {
        let mut f = FnTapFilter::default();
        let t0 = Instant::now();

        assert!(f.update("builtin", true, false, t0).pre_capture);
        assert_eq!(f.update("builtin", false, false, t0 + ms(60)), FnTapOutput::default());

        // Bounced rising edge at +20 ms after release (inside 60 ms debounce) stays held down.
        let t_bounce = t0 + ms(80);
        assert_eq!(f.update("builtin", true, false, t_bounce), FnTapOutput::default());

        // When the double-tap deadline expires while raw_mode is still held, transition cleanly
        // into hold passthrough (emitting BTN_MODE and clearing the expired WaitSecond deadline).
        let t_due = t0 + ms(60) + DOUBLE_TAP_WINDOW;
        let out = f.update("builtin", true, false, t_due);
        assert!(out.mode_out && !out.commit_screenshot);
        assert_eq!(f.next_deadline(), None, "no expired deadline should remain to cause busy-polling");
        assert_eq!(f.poll_timeout_ms(500, t_due), 500);

        // Releasing shortly after still guarantees the 60 ms minimum output pulse.
        assert!(f.update("builtin", false, false, t_due + ms(10)).mode_out);
        assert_eq!(f.update("builtin", false, false, t_due + SINGLE_TAP_MODE_PULSE), FnTapOutput::default());
    }
}
