//! System-reserved Hold-`SELECT` -> virtual `FN` (`BTN_MODE`) state machine.
//!
//! Pure Rust with zero OS syscalls so every timer, chord, rapid-tap, and resync
//! edge case runs deterministically under `cargo test` on every host platform.
//!
//! Design contract (active on Player 1 / `slot0` physical controller groups that
//! do NOT advertise a dedicated physical `BTN_MODE` or `KEY_HOMEPAGE` key, such as
//! Anbernic RG351MP or retro external gamepads without a Guide button):
//! - Physical controller groups advertising `BTN_MODE` or `KEY_HOMEPAGE` (including
//!   sibling Consumer Control nodes) bypass this filter completely so `SELECT`
//!   passes straight through with zero latency and never synthesizes `BTN_MODE`.
//! - On no-FN controllers, pressing and holding `SELECT` alone for [`HOLD_THRESHOLD`]
//!   (1500 ms) drives canonical `BTN_MODE` high until `SELECT` is released (with a
//!   [`MIN_MODE_PULSE_DURATION`] 60 ms floor so `gizlet-system-ui`'s 40 ms
//!   `EVIOCGKEY` probe under an app's `EVIOCGRAB` always catches it), without
//!   ever leaking `BTN_SELECT` to the Launcher or foreground game.
//! - Releasing `SELECT` before [`HOLD_THRESHOLD`] emits a guaranteed
//!   [`TAP_PULSE_DURATION`] (50 ms, 3 frames @ 60 Hz) `BTN_SELECT` tap so
//!   frame-polled games never drop quick taps.
//! - Activating any other button, D-pad direction, post-deadzone stick axis, or
//!   trigger while `SELECT` is pending cancels the hold timer immediately and
//!   requests [`SelectPreSync::PressSelectFirst`] so hotkey consumers (such as
//!   RetroArch `SELECT+X` or USB Gamepad `SELECT+START`) observe `BTN_SELECT`
//!   down in a strictly earlier `SYN_REPORT` frame before the companion input.
//! - Keys already held at startup or `SYN_DROPPED` resync (`seed_held`) enter
//!   `PassedThrough` directly so boot escape (`hold_select`) and kernel resyncs
//!   never misfire `BTN_MODE`.

use super::normalize::CanonicalState;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// How long `SELECT` must be held alone on a no-FN controller before virtual `BTN_MODE` engages.
pub const HOLD_THRESHOLD: Duration = Duration::from_millis(1500);

/// Guaranteed virtual `BTN_SELECT` hold duration for a short tap (3 frames @ 60 Hz).
pub const TAP_PULSE_DURATION: Duration = Duration::from_millis(50);

/// Minimum virtual `BTN_MODE` hold duration once triggered (exceeds `gizlet-system-ui`'s
/// 40 ms `EVIOCGKEY` polling interval when a foreground app holds `EVIOCGRAB`).
pub const MIN_MODE_PULSE_DURATION: Duration = Duration::from_millis(60);

/// Minimum analog trigger pull (`0..=255`) treated as an intentional companion input
/// (ignores tiny resting noise on worn analog Hall/pot triggers while digital L2/R2 = 255).
pub const TRIGGER_ACTIVE_THRESHOLD: u8 = 32;

/// Optional extra `SYN_REPORT` frame to emit on `gizlet-vpad/slot0` immediately
/// before syncing the new merged `CanonicalState`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SelectPreSync {
    #[default]
    None,
    /// Emit `BTN_SELECT = 1; SYN_REPORT` strictly before the chord's companion input.
    PressSelectFirst,
    /// Emit `BTN_SELECT = 1; SYN_REPORT` followed by `BTN_SELECT = 0; SYN_REPORT`
    /// strictly before the new frame when `SELECT` releases and a companion input
    /// activates in the same `SYN_REPORT`, preventing an unintended chord.
    TapSelectFirst,
    /// Emit `BTN_SELECT = 0; SYN_REPORT` strictly before the new frame to end a
    /// decaying short-tap pulse cleanly before a follow-up button or rapid double-tap.
    ReleaseSelectFirst,
}

impl SelectPreSync {
    pub fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::PressSelectFirst, _) | (_, Self::PressSelectFirst) => Self::PressSelectFirst,
            (Self::TapSelectFirst, _) | (_, Self::TapSelectFirst) => Self::TapSelectFirst,
            (Self::ReleaseSelectFirst, _) | (_, Self::ReleaseSelectFirst) => Self::ReleaseSelectFirst,
            (Self::None, Self::None) => Self::None,
        }
    }
}

/// Output of filtering one physical device's resolved canonical state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeviceFilterOutput {
    pub select_out: bool,
    pub mode_out: bool,
    pub pre_sync: SelectPreSync,
}

/// Whether any canonical control other than `select` is actively engaged on this
/// device (using post-deadzone axes so ADC stick jitter never cancels hold-`SELECT`).
pub fn other_inputs_active(st: &CanonicalState) -> bool {
    st.south
        || st.east
        || st.north
        || st.west
        || st.l1
        || st.r1
        || st.start
        || st.mode
        || st.l3
        || st.r3
        || st.hat_x != 0
        || st.hat_y != 0
        || st.lx != 0
        || st.ly != 0
        || st.rx != 0
        || st.ry != 0
        || st.lt >= TRIGGER_ACTIVE_THRESHOLD
        || st.rt >= TRIGGER_ACTIVE_THRESHOLD
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum DeviceState {
    #[default]
    Idle,
    Pending { since: Instant },
    TapPulse { until: Instant },
    PassedThrough,
    Fired { since: Instant },
    ModePulse { until: Instant },
}

impl DeviceState {
    fn deadline(self) -> Option<Instant> {
        match self {
            Self::Pending { since } => Some(since + HOLD_THRESHOLD),
            Self::TapPulse { until } | Self::ModePulse { until } => Some(until),
            Self::Idle | Self::PassedThrough | Self::Fired { .. } => None,
        }
    }

    fn step(
        &mut self,
        raw_select: bool,
        other_active: bool,
        bypass: bool,
        now: Instant,
    ) -> DeviceFilterOutput {
        if bypass {
            if raw_select {
                *self = Self::PassedThrough;
                return DeviceFilterOutput { select_out: true, mode_out: false, pre_sync: SelectPreSync::None };
            }
            *self = Self::Idle;
            return DeviceFilterOutput::default();
        }

        match *self {
            Self::Idle => {
                if !raw_select {
                    DeviceFilterOutput::default()
                } else if other_active {
                    *self = Self::PassedThrough;
                    DeviceFilterOutput { select_out: true, mode_out: false, pre_sync: SelectPreSync::None }
                } else {
                    *self = Self::Pending { since: now };
                    DeviceFilterOutput::default()
                }
            }
            Self::Pending { since } => {
                let hold_due = now.saturating_duration_since(since) >= HOLD_THRESHOLD;
                if !raw_select {
                    if hold_due {
                        *self = Self::ModePulse { until: now + MIN_MODE_PULSE_DURATION };
                        DeviceFilterOutput { select_out: false, mode_out: true, pre_sync: SelectPreSync::None }
                    } else if other_active {
                        // SELECT released and a companion input pressed in the same SYN_REPORT:
                        // emit a completed SELECT tap strictly before the companion press so no
                        // unintended SELECT+companion chord (e.g. RetroArch SELECT+X) is formed.
                        *self = Self::Idle;
                        DeviceFilterOutput {
                            select_out: false,
                            mode_out: false,
                            pre_sync: SelectPreSync::TapSelectFirst,
                        }
                    } else {
                        *self = Self::TapPulse { until: now + TAP_PULSE_DURATION };
                        DeviceFilterOutput { select_out: true, mode_out: false, pre_sync: SelectPreSync::None }
                    }
                } else if other_active && !hold_due {
                    *self = Self::PassedThrough;
                    DeviceFilterOutput {
                        select_out: true,
                        mode_out: false,
                        pre_sync: SelectPreSync::PressSelectFirst,
                    }
                } else if hold_due {
                    *self = Self::Fired { since: now };
                    DeviceFilterOutput { select_out: false, mode_out: true, pre_sync: SelectPreSync::None }
                } else {
                    DeviceFilterOutput::default()
                }
            }
            Self::TapPulse { until } => {
                if raw_select {
                    if other_active {
                        *self = Self::PassedThrough;
                        DeviceFilterOutput {
                            select_out: true,
                            mode_out: false,
                            pre_sync: SelectPreSync::ReleaseSelectFirst,
                        }
                    } else {
                        *self = Self::Pending { since: now };
                        DeviceFilterOutput::default()
                    }
                } else if now >= until {
                    *self = Self::Idle;
                    DeviceFilterOutput::default()
                } else if other_active {
                    // End the decaying tap pulse strictly before the follow-up button
                    // goes down so sequential taps never look like a SELECT+X chord.
                    *self = Self::Idle;
                    DeviceFilterOutput {
                        select_out: false,
                        mode_out: false,
                        pre_sync: SelectPreSync::ReleaseSelectFirst,
                    }
                } else {
                    DeviceFilterOutput { select_out: true, mode_out: false, pre_sync: SelectPreSync::None }
                }
            }
            Self::PassedThrough => {
                if raw_select {
                    DeviceFilterOutput { select_out: true, mode_out: false, pre_sync: SelectPreSync::None }
                } else {
                    *self = Self::Idle;
                    DeviceFilterOutput::default()
                }
            }
            Self::Fired { since } => {
                if raw_select {
                    DeviceFilterOutput { select_out: false, mode_out: true, pre_sync: SelectPreSync::None }
                } else {
                    let mode_end = since + MIN_MODE_PULSE_DURATION;
                    if now < mode_end {
                        *self = Self::ModePulse { until: mode_end };
                        DeviceFilterOutput { select_out: false, mode_out: true, pre_sync: SelectPreSync::None }
                    } else {
                        *self = Self::Idle;
                        DeviceFilterOutput::default()
                    }
                }
            }
            Self::ModePulse { until } => {
                if raw_select {
                    if other_active {
                        *self = Self::PassedThrough;
                        DeviceFilterOutput { select_out: true, mode_out: false, pre_sync: SelectPreSync::None }
                    } else {
                        *self = Self::Pending { since: now };
                        DeviceFilterOutput::default()
                    }
                } else if now >= until {
                    *self = Self::Idle;
                    DeviceFilterOutput::default()
                } else {
                    DeviceFilterOutput { select_out: false, mode_out: true, pre_sync: SelectPreSync::None }
                }
            }
        }
    }
}

/// Per-device Hold-`SELECT` -> virtual `BTN_MODE` filter for Player 1 (`slot0`).
#[derive(Clone, Debug, Default)]
pub struct SelectHoldFilter {
    devices: BTreeMap<String, DeviceState>,
}

impl SelectHoldFilter {
    /// Seeds a device's initial `SELECT` state from `EVIOCGKEY` (on device open or
    /// `SYN_DROPPED` resync). Held `SELECT` enters `PassedThrough` directly so boot
    /// escape and resyncs never trigger virtual `BTN_MODE`.
    pub fn seed_state(&mut self, device_id: &str, select_held: bool) {
        if select_held {
            self.devices.insert(device_id.to_string(), DeviceState::PassedThrough);
        } else {
            self.devices.remove(device_id);
        }
    }

    /// Removes a disconnected or re-slotted device cleanly.
    pub fn remove_device(&mut self, device_id: &str) {
        self.devices.remove(device_id);
    }

    /// Retains only currently active `slot0` device IDs (cleans up devices reassigned
    /// to 2P-4P or Disabled).
    pub fn retain_devices(&mut self, active_slot0_ids: &[&str]) {
        self.devices.retain(|id, _| active_slot0_ids.iter().any(|&a| a == id.as_str()));
    }

    /// Cancels all active timers and states (used on screen-off).
    pub fn reset_all(&mut self) {
        self.devices.clear();
    }

    /// Advances the filter for one `slot0` physical device.
    pub fn update(
        &mut self,
        device_id: &str,
        resolved: &CanonicalState,
        bypass: bool,
        now: Instant,
    ) -> DeviceFilterOutput {
        let entry = self.devices.entry(device_id.to_string()).or_default();
        let out = entry.step(resolved.select, other_inputs_active(resolved), bypass, now);
        if *entry == DeviceState::Idle {
            self.devices.remove(device_id);
        }
        out
    }

    /// Earliest pending timer deadline across all tracked devices, or `None` when idle
    /// (zero extra `poll()` wakeups at rest).
    pub fn next_deadline(&self) -> Option<Instant> {
        self.devices.values().filter_map(|s| s.deadline()).min()
    }

    /// Whether any tracked timer has reached or passed `now`.
    pub fn has_due_deadline(&self, now: Instant) -> bool {
        self.next_deadline().is_some_and(|d| now >= d)
    }

    /// Computes the `poll()` timeout in milliseconds, clamping `base_timeout_ms` only
    /// while a hold/tap/mode timer is active.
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
    use crate::inputd::config::{DeviceProfile, InputdConfig, SlotMode};
    use crate::inputd::fn_tap::{FnTapFilter, DOUBLE_TAP_WINDOW};
    use crate::inputd::normalize::{
        AbsAxis, PhysicalDeviceInfo, PhysicalDeviceState, SlotRouter, Transport, ABS_X, ABS_Y,
        BTN_MODE, BTN_NORTH, BTN_SELECT, BTN_SOUTH, BTN_START, BTN_WEST, BUS_BLUETOOTH, BUS_HOST,
        EV_ABS, EV_KEY, KEY_BACK,
    };

    fn sel_only() -> CanonicalState {
        CanonicalState { select: true, ..CanonicalState::default() }
    }

    fn mk_pad_with_mode(id: &str, transport: Transport, bus: u16, has_mode: bool) -> PhysicalDeviceState {
        let mut abs = BTreeMap::new();
        abs.insert(ABS_X, AbsAxis { value: 0, min: -32768, max: 32767, flat: 128 });
        abs.insert(ABS_Y, AbsAxis { value: 0, min: -32768, max: 32767, flat: 128 });
        PhysicalDeviceState::new(
            PhysicalDeviceInfo {
                id: id.into(),
                name: id.into(),
                transport,
                bustype: bus,
                vendor: 0,
                product: 0,
                version: 0,
                has_sticks: true,
                has_right_stick: false,
                has_dpad: true,
                has_rumble: false,
                has_mode,
                has_f1: false,
                has_f2: false,
                has_fn_switch: false,
                connected: true,
            },
            abs,
        )
    }

    fn mk_pad(id: &str, transport: Transport, bus: u16) -> PhysicalDeviceState {
        mk_pad_with_mode(id, transport, bus, false)
    }

    #[test]
    fn short_tap_emits_guaranteed_50ms_select_pulse_without_mode() {
        let mut f = SelectHoldFilter::default();
        let t0 = Instant::now();

        // Press SELECT alone: withheld while pending.
        let o1 = f.update("builtin", &sel_only(), false, t0);
        assert_eq!(o1, DeviceFilterOutput::default());
        assert_eq!(f.next_deadline(), Some(t0 + HOLD_THRESHOLD));

        // Release after 120ms: enters 50ms TapPulse.
        let t1 = t0 + Duration::from_millis(120);
        let o2 = f.update("builtin", &CanonicalState::default(), false, t1);
        assert_eq!(o2, DeviceFilterOutput { select_out: true, mode_out: false, pre_sync: SelectPreSync::None });
        assert_eq!(f.next_deadline(), Some(t1 + TAP_PULSE_DURATION));

        // Still high at +40ms.
        let o3 = f.update("builtin", &CanonicalState::default(), false, t1 + Duration::from_millis(40));
        assert!(o3.select_out && !o3.mode_out);

        // Expires cleanly at +50ms; no timers remain.
        let o4 = f.update("builtin", &CanonicalState::default(), false, t1 + TAP_PULSE_DURATION);
        assert_eq!(o4, DeviceFilterOutput::default());
        assert_eq!(f.next_deadline(), None);
        assert_eq!(f.poll_timeout_ms(500, t1 + TAP_PULSE_DURATION), 500);
    }

    #[test]
    fn hold_select_alone_engages_mode_until_release_with_60ms_floor() {
        let mut f = SelectHoldFilter::default();
        let t0 = Instant::now();

        assert_eq!(f.update("builtin", &sel_only(), false, t0), DeviceFilterOutput::default());
        // Not due yet at 1499ms.
        assert!(!f.has_due_deadline(t0 + Duration::from_millis(1499)));
        assert_eq!(f.update("builtin", &sel_only(), false, t0 + Duration::from_millis(1499)), DeviceFilterOutput::default());

        // Fires at 1500ms with zero SELECT leak.
        let t_fire = t0 + HOLD_THRESHOLD;
        assert!(f.has_due_deadline(t_fire));
        let fired = f.update("builtin", &sel_only(), false, t_fire);
        assert_eq!(fired, DeviceFilterOutput { select_out: false, mode_out: true, pre_sync: SelectPreSync::None });
        assert_eq!(f.next_deadline(), None, "held Fired state needs no timer");

        // Pressing D-pad while still holding SELECT keeps mode held and never leaks SELECT.
        let with_dpad = CanonicalState { select: true, hat_y: 1, ..CanonicalState::default() };
        let nav = f.update("builtin", &with_dpad, false, t_fire + Duration::from_millis(10));
        assert_eq!(nav, DeviceFilterOutput { select_out: false, mode_out: true, pre_sync: SelectPreSync::None });

        // Releasing SELECT only 15ms after firing enters 60ms ModePulse floor (EVIOCGRAB 40ms probe safety).
        let t_rel = t_fire + Duration::from_millis(15);
        let floor = f.update("builtin", &CanonicalState::default(), false, t_rel);
        assert_eq!(floor, DeviceFilterOutput { select_out: false, mode_out: true, pre_sync: SelectPreSync::None });
        assert_eq!(f.next_deadline(), Some(t_fire + MIN_MODE_PULSE_DURATION));

        // Releases cleanly once 60ms floor elapses.
        let done = f.update("builtin", &CanonicalState::default(), false, t_fire + MIN_MODE_PULSE_DURATION);
        assert_eq!(done, DeviceFilterOutput::default());
        assert_eq!(f.next_deadline(), None);
    }

    #[test]
    fn hold_select_released_after_60ms_drops_mode_immediately() {
        let mut f = SelectHoldFilter::default();
        let t0 = Instant::now();
        let _ = f.update("builtin", &sel_only(), false, t0);
        let t_fire = t0 + HOLD_THRESHOLD;
        assert!(f.update("builtin", &sel_only(), false, t_fire).mode_out);

        let t_rel = t_fire + Duration::from_millis(120);
        let done = f.update("builtin", &CanonicalState::default(), false, t_rel);
        assert_eq!(done, DeviceFilterOutput::default());
        assert_eq!(f.next_deadline(), None);
    }

    #[test]
    fn chord_during_pending_flushes_select_first_for_retroarch_and_start_combos() {
        let mut f = SelectHoldFilter::default();
        let t0 = Instant::now();

        // Press SELECT alone, then press X (RetroArch menu) 150ms later.
        assert_eq!(f.update("builtin", &sel_only(), false, t0), DeviceFilterOutput::default());
        let chord = CanonicalState { select: true, west: true, ..CanonicalState::default() };
        let o = f.update("builtin", &chord, false, t0 + Duration::from_millis(150));
        assert_eq!(
            o,
            DeviceFilterOutput { select_out: true, mode_out: false, pre_sync: SelectPreSync::PressSelectFirst }
        );
        assert_eq!(f.next_deadline(), None);

        // Holding SELECT+START past 1500ms never fires virtual FN.
        let start_chord = CanonicalState { select: true, start: true, ..CanonicalState::default() };
        let o2 = f.update("builtin", &start_chord, false, t0 + Duration::from_secs(2));
        assert_eq!(o2, DeviceFilterOutput { select_out: true, mode_out: false, pre_sync: SelectPreSync::None });

        // Releasing SELECT returns to Idle cleanly.
        let o3 = f.update("builtin", &CanonicalState { start: true, ..CanonicalState::default() }, false, t0 + Duration::from_secs(2) + Duration::from_millis(50));
        assert_eq!(o3, DeviceFilterOutput::default());
    }

    #[test]
    fn other_button_held_before_select_passes_select_through_immediately() {
        let mut f = SelectHoldFilter::default();
        let t0 = Instant::now();
        let walking_select = CanonicalState { select: true, hat_x: 1, ..CanonicalState::default() };
        let o = f.update("builtin", &walking_select, false, t0);
        assert_eq!(o, DeviceFilterOutput { select_out: true, mode_out: false, pre_sync: SelectPreSync::None });
        assert_eq!(f.next_deadline(), None);
    }

    #[test]
    fn follow_up_button_during_tap_pulse_releases_select_before_button_and_double_tap_works() {
        let mut f = SelectHoldFilter::default();
        let t0 = Instant::now();
        let _ = f.update("builtin", &sel_only(), false, t0);
        let t_rel = t0 + Duration::from_millis(60);
        assert!(f.update("builtin", &CanonicalState::default(), false, t_rel).select_out);

        // 10ms after releasing SELECT, user presses X: must end TapPulse BEFORE X goes down
        // so RetroArch does not interpret sequential SELECT then X as SELECT+X!
        let x_down = CanonicalState { west: true, ..CanonicalState::default() };
        let o = f.update("builtin", &x_down, false, t_rel + Duration::from_millis(10));
        assert_eq!(
            o,
            DeviceFilterOutput { select_out: false, mode_out: false, pre_sync: SelectPreSync::ReleaseSelectFirst }
        );
        assert_eq!(f.next_deadline(), None);

        // Rapid double-tap with second tap chorded: emits ReleaseSelectFirst before re-pressing.
        let t2 = t0 + Duration::from_secs(1);
        let _ = f.update("builtin", &sel_only(), false, t2);
        assert!(f.update("builtin", &CanonicalState::default(), false, t2 + Duration::from_millis(40)).select_out);
        let o_dt = f.update(
            "builtin",
            &CanonicalState { select: true, south: true, ..CanonicalState::default() },
            false,
            t2 + Duration::from_millis(55),
        );
        assert_eq!(
            o_dt,
            DeviceFilterOutput { select_out: true, mode_out: false, pre_sync: SelectPreSync::ReleaseSelectFirst }
        );
    }

    #[test]
    fn seeded_boot_select_and_bypass_pass_through_without_firing_mode() {
        let mut f = SelectHoldFilter::default();
        let t0 = Instant::now();
        f.seed_state("builtin", true);
        let o = f.update("builtin", &sel_only(), false, t0);
        assert_eq!(o, DeviceFilterOutput { select_out: true, mode_out: false, pre_sync: SelectPreSync::None });
        let o_late = f.update("builtin", &sel_only(), false, t0 + Duration::from_secs(3));
        assert_eq!(o_late, DeviceFilterOutput { select_out: true, mode_out: false, pre_sync: SelectPreSync::None });
        assert_eq!(f.next_deadline(), None);

        // Release resets so next press works normally.
        assert_eq!(f.update("builtin", &CanonicalState::default(), false, t0 + Duration::from_secs(4)), DeviceFilterOutput::default());

        // Bypass (ButtonTest / screen_off) passes SELECT straight through immediately.
        let o_bt = f.update("builtin", &sel_only(), true, t0 + Duration::from_secs(5));
        assert_eq!(o_bt, DeviceFilterOutput { select_out: true, mode_out: false, pre_sync: SelectPreSync::None });
        // Leaving ButtonTest while still holding SELECT stays PassedThrough until released.
        let o_after = f.update("builtin", &sel_only(), false, t0 + Duration::from_secs(7));
        assert_eq!(o_after, DeviceFilterOutput { select_out: true, mode_out: false, pre_sync: SelectPreSync::None });
    }

    #[test]
    fn analog_trigger_noise_below_threshold_and_deadzone_stick_jitter_do_not_cancel_hold() {
        let mut router = SlotRouter::default();
        let mut pad = mk_pad("builtin", Transport::Builtin, BUS_HOST);
        pad.apply_event(EV_KEY, BTN_SELECT, 1);
        // Tiny stick jitter inside 15% deadzone (~500 / 32767 = 1.5%).
        pad.apply_event(EV_ABS, ABS_X, 500);
        pad.apply_event(EV_ABS, ABS_Y, -400);
        router.upsert_device(pad);

        let cfg = InputdConfig::default();
        let mut filter = SelectHoldFilter::default();
        let t0 = Instant::now();

        let (slots0, pre0) = router.compute_slots_filtered(&cfg, &mut filter, false, t0);
        assert_eq!(pre0, SelectPreSync::None);
        assert!(!slots0[&0].select && !slots0[&0].mode);

        // Small analog trigger resting noise (< 32) also ignored.
        assert!(!other_inputs_active(&CanonicalState { lt: 5, rt: 12, ..CanonicalState::default() }));
        assert!(other_inputs_active(&CanonicalState { lt: 255, ..CanonicalState::default() }));

        let (slots1, _) = router.compute_slots_filtered(&cfg, &mut filter, false, t0 + HOLD_THRESHOLD);
        assert!(!slots1[&0].select && slots1[&0].mode);
    }

    #[test]
    fn slot_router_filters_only_slot0_and_keeps_2p_and_physical_mode_unaffected() {
        let mut router = SlotRouter::default();
        let mut p1 = mk_pad("builtin", Transport::Builtin, BUS_HOST);
        p1.apply_event(EV_KEY, BTN_MODE, 1);
        let mut p2 = mk_pad("bt:AA:BB:CC:DD:EE:FF", Transport::Bluetooth, BUS_BLUETOOTH);
        p2.apply_event(EV_KEY, BTN_SELECT, 1);
        router.upsert_device(p1);
        router.upsert_device(p2);

        let mut cfg = InputdConfig::default();
        cfg.upsert_profile(DeviceProfile {
            id: "bt:AA:BB:CC:DD:EE:FF".into(),
            slot_mode: SlotMode::Slot(1),
            ..DeviceProfile::default()
        });

        let mut filter = SelectHoldFilter::default();
        let t0 = Instant::now();
        let (slots, _) = router.compute_slots_filtered(&cfg, &mut filter, false, t0);
        // Physical BTN_MODE on P1 passes straight through.
        assert!(slots[&0].mode);
        // P2 (slot 1) passes SELECT straight through and never arms virtual FN.
        assert!(slots[&1].select && !slots[&1].mode);
        assert_eq!(filter.next_deadline(), None);

        // Holding P2 SELECT past 1500ms never fires mode on slot 1 or slot 0.
        let (slots_late, _) = router.compute_slots_filtered(&cfg, &mut filter, false, t0 + Duration::from_secs(2));
        assert!(slots_late[&1].select && !slots_late[&1].mode);
    }

    #[test]
    fn mirror_p1_two_pads_suppresses_spurious_release_when_other_pad_holds_select() {
        let mut router = SlotRouter::default();
        let mut builtin = mk_pad("builtin", Transport::Builtin, BUS_HOST);
        let mut bt = mk_pad("bt:11:22:33:44:55:66", Transport::Bluetooth, BUS_BLUETOOTH);
        // Both default to MirrorP1 (slot 0).
        bt.apply_event(EV_KEY, BTN_SELECT, 1);
        router.upsert_device(builtin.clone());
        router.upsert_device(bt);

        let cfg = InputdConfig::default();
        let mut filter = SelectHoldFilter::default();
        let t0 = Instant::now();

        // BT starts Pending, then releases into TapPulse.
        let _ = router.compute_slots_filtered(&cfg, &mut filter, false, t0);
        router.device_mut("bt:11:22:33:44:55:66").unwrap().apply_event(EV_KEY, BTN_SELECT, 0);
        let (s_tap, _) = router.compute_slots_filtered(&cfg, &mut filter, false, t0 + Duration::from_millis(50));
        assert!(s_tap[&0].select);

        // Meanwhile builtin holds START+SELECT (PassedThrough) while BT gets a follow-up button.
        let b = router.device_mut("builtin").unwrap();
        b.apply_event(EV_KEY, BTN_START, 1);
        b.apply_event(EV_KEY, BTN_SELECT, 1);
        let bt_dev = router.device_mut("bt:11:22:33:44:55:66").unwrap();
        bt_dev.apply_event(EV_KEY, BTN_NORTH, 1);

        let (s_both, pre) = router.compute_slots_filtered(&cfg, &mut filter, false, t0 + Duration::from_millis(60));
        assert!(s_both[&0].select);
        assert_eq!(pre, SelectPreSync::None, "must not drop SELECT while builtin holds it");

        // Suppress unused warning on clone
        builtin.apply_event(EV_KEY, BTN_SOUTH, 0);
    }

    #[test]
    fn select_release_with_companion_press_in_same_report_avoids_unintended_chord() {
        let mut router = SlotRouter::default();
        let mut pad = mk_pad("builtin", Transport::Builtin, BUS_HOST);
        pad.apply_event(EV_KEY, BTN_SELECT, 1);
        router.upsert_device(pad);

        let cfg = InputdConfig::default();
        let mut filter = SelectHoldFilter::default();
        let t0 = Instant::now();

        let (s0, pre0) = router.compute_slots_filtered(&cfg, &mut filter, false, t0);
        assert!(!s0[&0].select && !s0[&0].mode && pre0 == SelectPreSync::None);

        // Same SYN_REPORT releases SELECT and presses X (BTN_WEST in canonical compass).
        let dev = router.device_mut("builtin").unwrap();
        dev.apply_event(EV_KEY, BTN_SELECT, 0);
        dev.apply_event(EV_KEY, BTN_WEST, 1);

        let (s1, pre1) = router.compute_slots_filtered(&cfg, &mut filter, false, t0 + Duration::from_millis(90));
        assert_eq!(pre1, SelectPreSync::TapSelectFirst, "must complete SELECT tap strictly before X");
        assert!(!s1[&0].select, "virtual SELECT must not stay held alongside X");
        assert!(s1[&0].west, "companion X press must still forward");
        assert!(!s1[&0].mode);
        assert_eq!(filter.next_deadline(), None);
    }

    #[test]
    fn key_back_alias_seeds_passed_through_without_firing_virtual_fn() {
        let mut router = SlotRouter::default();
        let mut pad = mk_pad("bt:AA:BB:CC:DD:EE:FF", Transport::Bluetooth, BUS_BLUETOOTH);
        pad.seed_keys(&[KEY_BACK]);
        assert!(pad.select_held(), "KEY_BACK alias must populate PhysicalDeviceState::select_held()");
        let seeded_select = pad.select_held();
        router.upsert_device(pad);

        let cfg = InputdConfig::default();
        let mut filter = SelectHoldFilter::default();
        filter.seed_state("bt:AA:BB:CC:DD:EE:FF", seeded_select);

        let t0 = Instant::now();
        let (s0, _) = router.compute_slots_filtered(&cfg, &mut filter, false, t0);
        assert!(s0[&0].select && !s0[&0].mode);
        let (s1, _) = router.compute_slots_filtered(&cfg, &mut filter, false, t0 + Duration::from_secs(2));
        assert!(s1[&0].select && !s1[&0].mode, "seeded KEY_BACK must stay PassedThrough and never fire FN");
        assert_eq!(filter.next_deadline(), None);
    }

    #[test]
    fn device_with_has_mode_passes_select_through_at_zero_latency_and_keeps_fn_tap_active() {
        let mut router = SlotRouter::default();
        let mut pad = mk_pad_with_mode("builtin", Transport::Builtin, BUS_HOST, true);
        pad.apply_event(EV_KEY, BTN_SELECT, 1);
        router.upsert_device(pad);

        let cfg = InputdConfig::default();
        let mut sel_filter = SelectHoldFilter::default();
        let mut fn_filter = FnTapFilter::default();
        let t0 = Instant::now();

        // SELECT passes through at t=0 with zero timers and no pre-sync.
        let (s0, pre0, fn0) =
            router.compute_slots_with_filters_and_profile(&cfg, None, &mut sel_filter, &mut fn_filter, false, t0);
        assert!(s0[&0].select && !s0[&0].mode);
        assert_eq!(pre0, SelectPreSync::None);
        assert!(!fn0.pre_capture && !fn0.commit_screenshot);
        assert_eq!(sel_filter.next_deadline(), None);

        // Holding SELECT past 2s never synthesizes BTN_MODE.
        let (s1, _, _) = router.compute_slots_with_filters_and_profile(
            &cfg,
            None,
            &mut sel_filter,
            &mut fn_filter,
            false,
            t0 + Duration::from_secs(2),
        );
        assert!(s1[&0].select && !s1[&0].mode);
        assert_eq!(sel_filter.next_deadline(), None);

        // Releasing SELECT drops immediately without a 50ms TapPulse.
        router.device_mut("builtin").unwrap().apply_event(EV_KEY, BTN_SELECT, 0);
        let (s2, _, _) = router.compute_slots_with_filters_and_profile(
            &cfg,
            None,
            &mut sel_filter,
            &mut fn_filter,
            false,
            t0 + Duration::from_secs(2) + Duration::from_millis(10),
        );
        assert!(!s2[&0].select && !s2[&0].mode);
        assert_eq!(sel_filter.next_deadline(), None);

        // Physical BTN_MODE still goes through FnTapFilter (pre-capture on Tap #1, mode pulse after window).
        let t_fn = t0 + Duration::from_secs(3);
        router.device_mut("builtin").unwrap().apply_event(EV_KEY, BTN_MODE, 1);
        let (sf1, _, fn_act1) =
            router.compute_slots_with_filters_and_profile(&cfg, None, &mut sel_filter, &mut fn_filter, false, t_fn);
        assert!(fn_act1.pre_capture && !sf1[&0].mode);
        router.device_mut("builtin").unwrap().apply_event(EV_KEY, BTN_MODE, 0);
        let _ = router.compute_slots_with_filters_and_profile(
            &cfg,
            None,
            &mut sel_filter,
            &mut fn_filter,
            false,
            t_fn + Duration::from_millis(50),
        );
        let (sf2, _, _) = router.compute_slots_with_filters_and_profile(
            &cfg,
            None,
            &mut sel_filter,
            &mut fn_filter,
            false,
            t_fn + Duration::from_millis(50) + DOUBLE_TAP_WINDOW,
        );
        assert!(sf2[&0].mode, "single physical FN tap must still emit BTN_MODE");
    }

    #[test]
    fn mixed_mirror_p1_builtin_with_fn_and_external_retro_without_fn_gate_independently() {
        let mut router = SlotRouter::default();
        let builtin = mk_pad_with_mode("builtin", Transport::Builtin, BUS_HOST, true);
        let retro = mk_pad_with_mode("bt:00:11:22:33:44:55", Transport::Bluetooth, BUS_BLUETOOTH, false);
        router.upsert_device(builtin);
        router.upsert_device(retro);

        let cfg = InputdConfig::default();
        let mut filter = SelectHoldFilter::default();
        let t0 = Instant::now();

        // 1) Builtin SELECT passes through at 0ms and never fires virtual FN.
        router.device_mut("builtin").unwrap().apply_event(EV_KEY, BTN_SELECT, 1);
        let (s0, _) = router.compute_slots_filtered(&cfg, &mut filter, false, t0);
        assert!(s0[&0].select && !s0[&0].mode);
        let (s1, _) = router.compute_slots_filtered(&cfg, &mut filter, false, t0 + Duration::from_secs(2));
        assert!(s1[&0].select && !s1[&0].mode);
        router.device_mut("builtin").unwrap().apply_event(EV_KEY, BTN_SELECT, 0);
        let _ = router.compute_slots_filtered(&cfg, &mut filter, false, t0 + Duration::from_secs(2) + Duration::from_millis(20));

        // 2) Retro external pad without BTN_MODE still arms 1500ms Hold-SELECT virtual FN.
        let t1 = t0 + Duration::from_secs(3);
        router.device_mut("bt:00:11:22:33:44:55").unwrap().apply_event(EV_KEY, BTN_SELECT, 1);
        let (r0, _) = router.compute_slots_filtered(&cfg, &mut filter, false, t1);
        assert!(!r0[&0].select && !r0[&0].mode);
        let (r_pre, _) = router.compute_slots_filtered(&cfg, &mut filter, false, t1 + Duration::from_millis(1499));
        assert!(!r_pre[&0].select && !r_pre[&0].mode);
        let (r_fire, _) = router.compute_slots_filtered(&cfg, &mut filter, false, t1 + HOLD_THRESHOLD);
        assert!(!r_fire[&0].select && r_fire[&0].mode);
    }

    #[test]
    fn sibling_hotplug_has_mode_flip_cancels_pending_and_preserves_held_passthrough() {
        let mut router = SlotRouter::default();
        let mut pad = mk_pad_with_mode("bt:AA:BB:CC:DD:EE:FF", Transport::Bluetooth, BUS_BLUETOOTH, false);
        pad.apply_event(EV_KEY, BTN_SELECT, 1);
        router.upsert_device(pad);

        let cfg = InputdConfig::default();
        let mut filter = SelectHoldFilter::default();
        let t0 = Instant::now();

        // Starts Pending before Consumer Control sibling arrives.
        let (s0, _) = router.compute_slots_filtered(&cfg, &mut filter, false, t0);
        assert!(!s0[&0].select && !s0[&0].mode);
        assert_eq!(filter.next_deadline(), Some(t0 + HOLD_THRESHOLD));

        // Sibling KEY_HOMEPAGE attaches -> has_mode flips true: cancels timer and passes SELECT through.
        router.device_mut("bt:AA:BB:CC:DD:EE:FF").unwrap().info.has_mode = true;
        let (s1, _) = router.compute_slots_filtered(&cfg, &mut filter, false, t0 + Duration::from_millis(200));
        assert!(s1[&0].select && !s1[&0].mode);
        assert_eq!(filter.next_deadline(), None);

        // Sibling detaches while SELECT is STILL held -> stays PassedThrough, never fires mid-hold.
        router.device_mut("bt:AA:BB:CC:DD:EE:FF").unwrap().info.has_mode = false;
        let (s2, _) = router.compute_slots_filtered(&cfg, &mut filter, false, t0 + Duration::from_secs(3));
        assert!(s2[&0].select && !s2[&0].mode);
        assert_eq!(filter.next_deadline(), None);

        // Releasing and pressing again now arms the 1500ms virtual FN timer cleanly.
        let t_rel = t0 + Duration::from_secs(4);
        router.device_mut("bt:AA:BB:CC:DD:EE:FF").unwrap().apply_event(EV_KEY, BTN_SELECT, 0);
        let _ = router.compute_slots_filtered(&cfg, &mut filter, false, t_rel);
        let t_next = t_rel + Duration::from_millis(100);
        router.device_mut("bt:AA:BB:CC:DD:EE:FF").unwrap().apply_event(EV_KEY, BTN_SELECT, 1);
        let (s3, _) = router.compute_slots_filtered(&cfg, &mut filter, false, t_next);
        assert!(!s3[&0].select && !s3[&0].mode);
        assert_eq!(filter.next_deadline(), Some(t_next + HOLD_THRESHOLD));
        let (s4, _) = router.compute_slots_filtered(&cfg, &mut filter, false, t_next + HOLD_THRESHOLD);
        assert!(!s4[&0].select && s4[&0].mode);
    }
}
