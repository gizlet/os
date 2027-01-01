//! Post-release debounce cooldown for the system FN / Home key (`BTN_MODE` /
//! gamepad `KEY_HOMEPAGE`).
//!
//! Tactile microswitches, thumbstick clicks, and SARADC resistor ladders can
//! chatter (`DOWN -> UP -> DOWN`) on press or release, turning one deliberate
//! tap into two rising edges that immediately open and close the FN system
//! menu or the Launcher's Quick Settings drawer. Suppressing new rising edges
//! for a brief quiet window after each release adds zero latency to the first
//! press while filtering contact bounce across both single-read bursts and
//! separate polls.

use std::time::{Duration, Instant};

/// Quiet window required after an FN release before the next press triggers.
///
/// 60 ms suppresses 5–50 ms tactile microswitch / SARADC release chatter (extending
/// on trailing bounces) while allowing deliberate human double-taps (≥ 80 ms gap).
pub const FN_RELEASE_COOLDOWN: Duration = Duration::from_millis(60);

/// Discrete FN key edge observed in arrival order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FnEdge {
    Press,
    Release,
}

/// Post-release cooldown filter shared by FN toggle consumers.
#[derive(Clone, Debug)]
pub struct FnDebounce {
    cooldown: Duration,
    cooldown_until: Option<Instant>,
}

impl Default for FnDebounce {
    fn default() -> Self {
        Self::new(FN_RELEASE_COOLDOWN)
    }
}

impl FnDebounce {
    pub const fn new(cooldown: Duration) -> Self {
        Self { cooldown, cooldown_until: None }
    }

    /// Evaluates a rising edge at `now`. Returns `true` when outside the
    /// post-release cooldown window and the toggle should fire.
    pub fn on_press(&mut self, now: Instant) -> bool {
        if self.cooldown_until.is_some_and(|until| now < until) {
            return false;
        }
        self.cooldown_until = None;
        true
    }

    /// Records a falling edge at `now`, starting or extending the post-release
    /// quiet window so a multi-bounce train stays suppressed until settled.
    pub fn on_release(&mut self, now: Instant) {
        self.cooldown_until = Some(now + self.cooldown);
    }

    /// Processes an ordered batch of FN edges at `now` and returns whether at
    /// least one rising edge passed the cooldown.
    pub fn apply(&mut self, edges: &[FnEdge], now: Instant) -> bool {
        let mut triggered = false;
        for &edge in edges {
            match edge {
                FnEdge::Press => triggered |= self.on_press(now),
                FnEdge::Release => self.on_release(now),
            }
        }
        triggered
    }

    /// Clears any pending cooldown (for example across screen-off / suspend).
    pub fn reset(&mut self) {
        self.cooldown_until = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn first_press_fires_immediately_and_release_bounce_is_suppressed() {
        let t0 = Instant::now();
        let mut deb = FnDebounce::default();

        assert!(deb.on_press(t0));
        deb.on_release(t0 + ms(80));

        // Contact chatter within 60 ms of release is suppressed.
        assert!(!deb.on_press(t0 + ms(95)));
        deb.on_release(t0 + ms(110));

        // Each trailing bounce extends the quiet window from its own release.
        assert!(!deb.on_press(t0 + ms(169)));
        assert!(deb.on_press(t0 + ms(170)));
    }

    #[test]
    fn long_hold_followed_by_saradc_release_chatter_is_suppressed() {
        let t0 = Instant::now();
        let mut deb = FnDebounce::default();

        assert!(deb.on_press(t0));
        // Held for 600 ms (well past 60 ms from press), then chatters on release.
        deb.on_release(t0 + ms(600));
        assert!(!deb.on_press(t0 + ms(615)));
        deb.on_release(t0 + ms(625));
        assert!(!deb.on_press(t0 + ms(638)));
        deb.on_release(t0 + ms(648));

        assert!(!deb.on_press(t0 + ms(707)));
        assert!(deb.on_press(t0 + ms(708)));
    }

    #[test]
    fn ordered_same_batch_edges_handle_pulse_mode_and_post_render_bounce() {
        let t0 = Instant::now();

        // Single-batch [Press, Release] (e.g. Brick Pro pulse_mode) fires once and arms cooldown.
        let mut pulse = FnDebounce::default();
        assert!(pulse.apply(&[FnEdge::Press, FnEdge::Release], t0));
        assert!(!pulse.apply(&[FnEdge::Press, FnEdge::Release], t0 + ms(20)));
        assert!(pulse.apply(&[FnEdge::Press, FnEdge::Release], t0 + ms(80)));

        // Single-batch [Press, Release, Press, Release] fires once and arms cooldown.
        let mut burst = FnDebounce::default();
        assert!(burst.apply(
            &[FnEdge::Press, FnEdge::Release, FnEdge::Press, FnEdge::Release],
            t0,
        ));
        assert!(!burst.on_press(t0 + ms(59)));

        // Poll #1 opened the menu; Poll #2 arrives after render with [Release, Press, Release].
        let mut slow_render = FnDebounce::default();
        assert!(slow_render.apply(&[FnEdge::Press], t0));
        assert!(!slow_render.apply(
            &[FnEdge::Release, FnEdge::Press, FnEdge::Release],
            t0 + ms(25),
        ));
        assert!(!slow_render.on_press(t0 + ms(84)));
        assert!(slow_render.on_press(t0 + ms(85)));
    }

    #[test]
    fn virtual_fn_60ms_pulse_and_reset_behave_cleanly() {
        let t0 = Instant::now();
        let mut deb = FnDebounce::default();

        // Hold-SELECT virtual FN emits a clean 60 ms pulse.
        assert!(deb.on_press(t0));
        deb.on_release(t0 + ms(60));
        // Deliberate double-tap 90 ms after release passes cleanly.
        assert!(deb.on_press(t0 + ms(150)));
        deb.on_release(t0 + ms(200));

        // Screen-off reset clears any active cooldown before suspend/wake.
        assert!(!deb.on_press(t0 + ms(220)));
        deb.reset();
        assert!(deb.on_press(t0 + ms(220)));
    }
}
