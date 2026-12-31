//! Policy for a guarded Linux desktop session. Keep this free of OS calls so
//! that a trace from a handheld can be reproduced in a host test without
//! loading it.

use std::collections::BTreeMap;
use std::time::Duration;

pub const MIB: u64 = 1024 * 1024;
pub const TASKS: u64 = 384;
pub const RESERVE: u64 = 128 * MIB;
const MIN_BUDGET: u64 = 384 * MIB;
/// How long an essential display component may be absent while the app entry is
/// still alive before the supervisor treats it as a hung display failure. A
/// clean logout or startup teardown exits well within this window.
pub const CRITICAL_GRACE: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    pub high: u64,
    pub max: u64,
    pub swap: u64,
}

impl Budget {
    pub fn new(available: u64, swap_total: u64) -> Option<Self> {
        // Charge the entire swap allowance against physical headroom, even
        // for incompressible zram data. Never bring up swap on the player's OS.
        // Cap swap below `headroom - MIN_BUDGET` so 1 GiB / ~700 MiB handhelds
        // with zram enabled still receive MIN_BUDGET instead of failing launch.
        let headroom = available.saturating_sub(RESERVE);
        let max_swap = headroom.saturating_sub(MIN_BUDGET);
        let swap = (swap_total / MIB).min(64).min(max_swap / MIB) * MIB;
        let max = (headroom.saturating_sub(swap) / MIB).min(750) * MIB;
        (max >= MIN_BUDGET).then_some(Self {
            high: (max / MIB * 4 / 5) * MIB,
            max,
            swap,
        })
    }

    pub fn verify(self, key: &str, leaf: &str, parent: &str) -> bool {
        let Some((_, value)) = self.limits().into_iter().find(|&(name, _)| name == key) else {
            return false;
        };
        leaf.trim().parse::<u64>() == Ok(value)
            && (parent.trim() == "max" || parent.trim().parse::<u64>().is_ok_and(|n| n >= value))
    }

    pub fn limits(self) -> [(&'static str, u64); 4] {
        [
            ("memory.high", self.high),
            ("memory.max", self.max),
            ("memory.swap.max", self.swap),
            ("pids.max", TASKS),
        ]
    }
}

/// Tracks disappearance of a confirmed essential display component so normal
/// teardown (clean logout or fast error exit) is never misclassified as
/// [`crate::handoff::DesktopNotice::Critical`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DisplayLoss {
    since: Option<Duration>,
}

impl DisplayLoss {
    /// Returns `true` only once display loss has persisted for at least
    /// [`CRITICAL_GRACE`] while the app entry remains alive.
    pub fn observe(&mut self, now: Duration, alive: bool) -> bool {
        if alive {
            self.since = None;
            false
        } else {
            let since = *self.since.get_or_insert(now);
            now.saturating_sub(since) >= CRITICAL_GRACE
        }
    }
}

/// Exact keys matter for e.g. `oom` vs `oom_kill` and `oom_group_kill`.
pub fn field(text: &str, key: &str) -> Option<u64> {
    text.lines().find_map(|line| {
        let mut parts = line.split_ascii_whitespace();
        if parts.next()? != key {
            return None;
        }
        parts.next()?.parse().ok()
    })
}

pub fn meminfo(text: &str) -> Option<(u64, u64)> {
    let bytes = |key| {
        let mut parts = text
            .lines()
            .find_map(|line| line.strip_prefix(key))?
            .split_ascii_whitespace();
        let kb: u64 = parts.next()?.parse().ok()?;
        if parts.next()? != "kB" {
            return None;
        }
        kb.checked_mul(1024)
    };
    Some((bytes("MemAvailable:")?, bytes("SwapTotal:")?))
}

pub fn controllers_available(controllers: &str) -> bool {
    ["memory", "pids"]
        .iter()
        .all(|expected| controllers.split_ascii_whitespace().any(|c| c == *expected))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Events {
    pub high: u64,
    pub max: u64,
    pub oom: u64,
    pub killed: u64,
}

impl Events {
    pub fn parse(text: &str) -> Option<Self> {
        Some(Self {
            high: field(text, "high")?,
            max: field(text, "max")?,
            oom: field(text, "oom")?,
            killed: field(text, "oom_kill")?,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Normal,
    Warn,
    Reclaim,
    Reclaimed,
    Exit,
}

#[derive(Default)]
pub struct Pressure {
    previous: Events,
    high_since: Option<Duration>,
    reclaimed_at: Option<Duration>,
}

const EMERGENCY_GRACE: Duration = Duration::from_millis(400);

impl Pressure {
    pub fn may_reclaim(&self, now: Duration) -> bool {
        self.high_since
            .is_some_and(|t| now.saturating_sub(t) >= EMERGENCY_GRACE)
    }

    /// The moving window starts at the warning. A recovery resets the timer,
    /// and a single reclaim gets time to take effect before another decision.
    pub fn sample(
        &mut self,
        now: Duration,
        budget: Budget,
        current: u64,
        available: u64,
        events: Events,
        has_work: bool,
    ) -> Action {
        let old = std::mem::replace(&mut self.previous, events);
        let emergency = available < 64 * MIB;
        let high = current >= budget.high
            || available < 96 * MIB
            || events.high > old.high
            || events.max > old.max
            || events.oom > old.oom;
        if events.killed > old.killed {
            self.reclaimed_at = Some(now);
        }
        if !high {
            self.high_since = None;
        } else {
            let elapsed = now.saturating_sub(*self.high_since.get_or_insert(now));
            // Repeated kernel kills or a succession of tiny victims must
            // never reset the host's emergency deadline indefinitely.
            if (emergency && elapsed >= Duration::from_secs(2)) || elapsed >= Duration::from_secs(8) {
                return Action::Exit;
            }
            let grace = if emergency {
                EMERGENCY_GRACE
            } else {
                Duration::from_secs(2)
            };
            if elapsed >= grace && self.reclaimed_at.is_none_or(|t| now.saturating_sub(t) >= grace) {
                if has_work {
                    self.reclaimed_at = Some(now);
                    return Action::Reclaim;
                }
                // Do not log out just for a harmless crossing of memory.high.
                // Exit if host headroom is endangered, the hard cap is near,
                // or reclaim/throttling has failed for a prolonged interval.
                if available < 96 * MIB || current >= budget.max - 16 * MIB || events.oom > old.oom {
                    return Action::Exit;
                }
            }
        }
        if self
            .reclaimed_at
            .is_some_and(|t| now.saturating_sub(t) < Duration::from_secs(2))
        {
            Action::Reclaimed
        } else if high {
            Action::Warn
        } else {
            Action::Normal
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// A long-lived display component. Follow its PID once confirmed.
    Essential,
    /// Other members of the desktop and its session services.
    Desktop,
    /// Processes that can launch unrelated applications, including via D-Bus.
    Launcher,
    Work,
    Other,
}

/// Runtime 1 can invoke ld-linux directly. Read its actual image argument,
/// without matching unrelated later arguments (documents, -c strings, URLs).
pub fn image<'a>(comm: &'a str, cmdline: &'a [u8]) -> &'a str {
    fn basename(bytes: &[u8]) -> Option<&str> {
        std::str::from_utf8(bytes)
            .ok()?
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
    }
    let mut args = cmdline.split(|c| *c == 0);
    let first = args.next().and_then(basename).unwrap_or(comm);
    if !(first.starts_with("ld-linux") || first.starts_with("ld-musl") || first == "gizlet-run") {
        return if comm.starts_with("ld-linux") || comm.starts_with("ld-musl") {
            first
        } else {
            comm
        };
    }
    while let Some(arg) = args.next() {
        if matches!(
            arg,
            b"--library-path"
                | b"--preload"
                | b"--audit"
                | b"--inhibit-rpath"
                | b"--glibc-hwcaps-mask"
                | b"--glibc-hwcaps-prepend"
                | b"--argv0"
        ) {
            args.next();
        } else if !arg.starts_with(b"-") {
            return basename(arg).unwrap_or(comm);
        }
    }
    comm
}

pub fn role(name: &str) -> Role {
    let name = name.to_ascii_lowercase();
    match name.as_str() {
        "weston" | "xwayland" | "xfwm4" | "labwc" | "sway" | "wayfire" | "cage" | "kwin_wayland"
        | "openbox" | "icewm" | "fluxbox" | "mutter" => Role::Essential,
        "xfce4-panel" | "xfdesktop" | "thunar" | "xfce4-session" | "xfce4-appfinder" | "lxpanel"
        | "pcmanfm" | "waybar" | "rofi" | "wofi" | "dbus-daemon" | "dbus-broker" => Role::Launcher,
        "gzl-work" | "netsurf" | "netsurf-gtk" | "firefox" | "firefox-esr" | "chromium"
        | "chromium-browse" | "chromium-browser" | "chrome" | "google-chrome" | "epiphany"
        | "midori" | "xterm" | "uxterm" | "xfce4-terminal" | "gnome-terminal-" | "konsole"
        | "lxterminal" | "qterminal" | "foot" | "alacritty" | "kitty" => Role::Work,
        n if [
            "weston-",
            "labwc-",
            "swaybg",
            "swayidle",
            "xfce",
            "xfconf",
            "xfsettings",
            "xfdesktop",
            "xfwm",
            "xfsm",
            "gizlet",
            "gzl-",
            "dbus-",
            "ibus",
            "fcitx",
            "gvfs",
            "at-spi",
            "gpg-agent",
            "pipewire",
            "pulseaudio",
            "wireplumber",
            "xdg-",
            "tumbler",
            "wrapper-",
            "polkit-",
            "light-locker",
        ]
        .iter()
        .any(|prefix| n.starts_with(prefix)) =>
        {
            Role::Desktop
        }
        _ => Role::Other,
    }
}

#[derive(Debug)]
pub struct Task {
    pub parent: u32,
    pub started: u64,
    pub rss_pages: u64,
    pub role: Role,
}

/// Choose the outer application root, including children forked before its
/// first sample. Later children automatically inherit the work cgroup.
pub fn target(
    mut pid: u32,
    entry: u32,
    tree: &BTreeMap<u32, Task>,
    moved: &BTreeMap<u32, u32>,
    page_size: u64,
) -> Option<u32> {
    let mut root = None;
    for _ in 0..tree.len() {
        if pid == entry {
            break;
        }
        if let Some(&group) = moved.get(&pid) {
            return Some(group);
        }
        let Some(task) = tree.get(&pid) else { break };
        match task.role {
            Role::Essential | Role::Launcher | Role::Desktop => break,
            Role::Work => root = Some(pid),
            Role::Other => {
                if tree.get(&task.parent).is_some_and(|t| t.role == Role::Launcher)
                    || task.rss_pages.saturating_mul(page_size) >= 32 * MIB
                {
                    root = Some(pid);
                }
            }
        }
        pid = task.parent;
    }
    root
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserves_real_ram_for_recovery_and_even_uncompressed_swap() {
        assert_eq!(
            Budget::new(950 * MIB, 512 * MIB),
            Some(Budget {
                high: 600 * MIB,
                max: 750 * MIB,
                swap: 64 * MIB
            })
        );
        assert_eq!(
            Budget::new(768 * MIB, 0),
            Some(Budget {
                high: 512 * MIB,
                max: 640 * MIB,
                swap: 0
            })
        );
        assert_eq!(Budget::new(768 * MIB, 512 * MIB).unwrap().max, 576 * MIB);
        // Tight 1 GiB / 701 MiB handheld with zram: swap allowance shrinks to preserve MIN_BUDGET.
        assert_eq!(
            Budget::new(550 * MIB, 512 * MIB),
            Some(Budget {
                high: 307 * MIB,
                max: 384 * MIB,
                swap: 38 * MIB
            })
        );
        assert_eq!(
            Budget::new(512 * MIB, 512 * MIB),
            Some(Budget {
                high: 307 * MIB,
                max: 384 * MIB,
                swap: 0
            })
        );
        assert!(Budget::new(511 * MIB, 512 * MIB).is_none());
        assert!(Budget::new(511 * MIB, 0).is_none());
        assert!(Budget::new(0, 0).is_none());
    }

    #[test]
    fn display_loss_waits_for_grace_before_reporting_critical() {
        let mut loss = DisplayLoss::default();
        assert!(!loss.observe(Duration::from_millis(200), true));
        assert!(!loss.observe(Duration::from_millis(1000), false));
        assert!(!loss.observe(Duration::from_millis(2999), false));
        assert!(loss.observe(Duration::from_millis(3000), false));
        // Recovery resets the grace timer.
        assert!(!loss.observe(Duration::from_millis(3200), true));
        assert!(!loss.observe(Duration::from_millis(4000), false));
        assert!(!loss.observe(Duration::from_millis(5800), false));
        assert!(loss.observe(Duration::from_millis(6000), false));
    }

    #[test]
    fn missing_controllers_unlimited_or_mismatched_bounds_never_pass() {
        for text in ["", "pids cpu", "memory io", "memoryx pids"] {
            assert!(!controllers_available(text));
        }
        assert!(controllers_available("cpu memory pids io\n"));
        let b = Budget::new(950 * MIB, 512 * MIB).unwrap();
        for (key, n) in b.limits() {
            let expected = n.to_string();
            assert!(b.verify(key, &expected, "max\n"));
            assert!(b.verify(key, &expected, &expected));
            assert!(!b.verify(key, "max", "max"));
            assert!(!b.verify(key, "", "max"));
            assert!(!b.verify(key, &(n + 1).to_string(), "max"));
            assert!(!b.verify(key, &expected, &(n - 1).to_string()));
            assert!(!b.verify(key, &expected, "bad"));
        }
        assert!(Budget::new(950 * MIB, 0)
            .unwrap()
            .verify("memory.swap.max", "0\n", "max"));
    }

    #[test]
    fn uninterrupted_pressure_cannot_be_hidden_by_a_stream_of_oom_events() {
        let mut state = Pressure::default();
        let budget = Budget::new(950 * MIB, 0).unwrap();
        let mut last = Action::Normal;
        for tick in 0..=10 {
            let events = Events {
                killed: tick,
                ..Events::default()
            };
            last = state.sample(
                Duration::from_millis(tick * 200),
                budget,
                600 * MIB,
                40 * MIB,
                events,
                true,
            );
        }
        assert_eq!(last, Action::Exit);
    }

    #[test]
    fn refuses_ambiguous_or_incomplete_kernel_metrics() {
        assert_eq!(
            meminfo("MemAvailable:  819200 kB\nSwapTotal: 0 kB\n"),
            Some((800 * MIB, 0))
        );
        assert_eq!(meminfo("MemFree: 10 kB\nSwapTotal: 0 kB"), None);
        assert_eq!(meminfo("MemAvailable: 800 MB\nSwapTotal: 0 kB"), None);
        assert_eq!(
            Events::parse("low 1\nhigh 2\nmax 3\noom_group_kill 10\noom_kill 4\noom 5\n"),
            Some(Events {
                high: 2,
                max: 3,
                oom: 5,
                killed: 4
            })
        );
        assert_eq!(Events::parse("high 1\nmax 2\noom_kill 4\n"), None);
    }

    #[test]
    fn warns_before_reclaim_and_exits_when_the_host_remains_at_risk() {
        let budget = Budget::new(950 * MIB, 0).unwrap();
        let mut state = Pressure::default();
        let mut sample = |ms, used, free, work| {
            state.sample(
                Duration::from_millis(ms),
                budget,
                used * MIB,
                free * MIB,
                Events::default(),
                work,
            )
        };
        assert_eq!(sample(0, 330, 500, true), Action::Normal);
        assert_eq!(sample(100, 610, 200, true), Action::Warn);
        assert_eq!(sample(500, 450, 300, true), Action::Normal);
        assert_eq!(sample(2000, 620, 150, true), Action::Warn);
        assert_eq!(sample(3900, 650, 150, true), Action::Warn);
        assert_eq!(sample(4000, 650, 150, true), Action::Reclaim);
        assert_eq!(sample(4200, 680, 80, false), Action::Reclaimed);
        assert_eq!(sample(6000, 660, 80, false), Action::Exit);
    }

    #[test]
    fn no_panel_or_workload_is_required_for_emergency_exit() {
        let mut state = Pressure::default();
        let budget = Budget::new(950 * MIB, 0).unwrap();
        assert_eq!(
            state.sample(Duration::ZERO, budget, 300 * MIB, 50 * MIB, Events::default(), false),
            Action::Warn
        );
        assert_eq!(
            state.sample(
                Duration::from_millis(400),
                budget,
                300 * MIB,
                50 * MIB,
                Events::default(),
                false
            ),
            Action::Exit
        );
    }

    #[test]
    fn events_are_deltas_and_a_kernel_kill_gets_time_to_help() {
        let mut state = Pressure::default();
        let budget = Budget::new(950 * MIB, 0).unwrap();
        let mut ev = Events {
            high: 5,
            ..Events::default()
        };
        let mut sample =
            |s, events| state.sample(Duration::from_secs(s), budget, 310 * MIB, 500 * MIB, events, true);
        assert_eq!(sample(0, ev), Action::Warn);
        assert_eq!(sample(1, ev), Action::Normal);
        ev.killed += 1;
        assert_eq!(sample(2, ev), Action::Reclaimed);
        assert_eq!(sample(4, ev), Action::Normal);
    }

    #[test]
    fn separates_real_payloads_and_loader_arguments() {
        assert_eq!(
            role(image(
                "ld-linux-aarch6",
                b"/lib/ld-linux-aarch64.so.1\0--library-path\0/lib\0/usr/bin/weston\0"
            )),
            Role::Essential
        );
        assert_eq!(
            role(image("ld-linux-aarch6", b"/usr/bin/Xwayland\0:0\0")),
            Role::Essential
        );
        assert_eq!(role("labwc"), Role::Essential);
        assert_eq!(role("sway"), Role::Essential);
        assert_eq!(
            role(image("gizlet-run", b"/bin/gizlet-run\0/usr/lib/xfce4/xfwm4\0")),
            Role::Essential
        );
        assert_eq!(role(image("thunar", b"thunar\0/home/me/firefox\0")), Role::Launcher);
        for name in [
            "netSurf",
            "netsurf-gtk",
            "firefox-esr",
            "chromium",
            "xfce4-terminal",
            "foot",
            "gzl-work",
        ] {
            assert_eq!(role(name), Role::Work);
        }
        for name in ["weston-keyboard", "fcitx5", "xfce4-power-man", "ibus-daemon"] {
            assert_eq!(role(name), Role::Desktop);
        }
    }

    #[test]
    fn separate_browser_terminal_and_dbus_activations_preserve_the_desktop() {
        let mut tree = BTreeMap::new();
        for (pid, parent, name) in [
            (1, 0, "entry"),
            (2, 1, "weston"),
            (3, 1, "xfce4-panel"),
            (4, 3, "netsurf-gtk"),
            (5, 4, "content"),
            (6, 3, "xfce4-terminal"),
            (7, 6, "bash"),
            (8, 7, "background"),
            (9, 1, "dbus-daemon"),
            (10, 9, "editor"),
            (11, 9, "fcitx5"),
            (12, 20, "late"),
            (13, 1, "Xwayland"),
            (14, 3, "Thunar"),
            (15, 3, "xfwm4"),
        ] {
            tree.insert(
                pid,
                Task {
                    parent,
                    started: 1,
                    rss_pages: 0,
                    role: role(name),
                },
            );
        }
        let moved = BTreeMap::from([(20, 4)]);
        let dest = |pid| target(pid, 1, &tree, &moved, 4096);
        for pid in [1, 2, 3, 9, 11, 13, 14, 15] {
            assert_eq!(dest(pid), None, "pid {pid}");
        }
        for pid in [4, 5, 12] {
            assert_eq!(dest(pid), Some(4));
        }
        for pid in [6, 7, 8] {
            assert_eq!(dest(pid), Some(6));
        }
        assert_eq!(dest(10), Some(10));
    }
}
