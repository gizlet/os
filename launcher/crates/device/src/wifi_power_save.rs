//! Unified Wi-Fi power-save preference and cross-process low-latency arbiter.
//!
//! Persists the user's preferred state in `<prefix>/device/settings/wifi-power-save.ini`
//! (defaulting to `true`, matching the kernel/driver default and prior Cast teardown
//! behavior) and arbitrates active low-latency overrides (`Cast` and `Lan`) across
//! `gizlet-launcher`, `gizlet-castd`, and `gizlet-cli` via an `flock`-serialized
//! lease file in `run_dir(prefix)` (`/run/gizlet/wifi-power-save-leases.json` on
//! Gizlet OS).
//!
//! Arbitration rules:
//! - While any lease (`Cast` or `Lan`) is active, Wi-Fi power save is forced `off`.
//! - When no lease is active, Wi-Fi power save follows the saved user preference
//!   (if the user disabled it, it stays `off` after Cast/LAN exit).
//! - `Cast` leases store the owning `gizlet-castd` PID so crashed daemons are
//!   pruned automatically on the next operation.
//! - `Lan` leases have no PID because `gizlet-lan.service` outlives Launcher <->
//!   game handoffs; they carry a monotonic sequence number so stale-lease probing
//!   outside the lock can never clobber a concurrent reconnect.
//! - On Linux, power save is controlled directly through Generic Netlink (`nl80211`
//!   `NL80211_CMD_SET_POWER_SAVE`), requiring no external `iw` binary on older
//!   OTA-updated read-only rootfs cards.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

/// Relative path under the Gizlet data prefix (`/data` on Gizlet OS).
pub const CONFIG_REL: &str = "device/settings/wifi-power-save.ini";
/// Cross-process lock file inside `run_dir(prefix)`.
pub const LOCK_FILE: &str = "wifi-power-save.lock";
/// Cross-process active lease file inside `run_dir(prefix)`.
pub const LEASES_FILE: &str = "wifi-power-save-leases.json";
/// Preserves the prior default behavior (kernel power save enabled unless overridden).
pub const DEFAULT_ENABLED: bool = true;

/// Reason Wi-Fi power save is currently forced off.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseReason {
    Cast,
    Lan,
}

/// Outcome of applying a power-save mode to wireless interfaces.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApplyOutcome {
    Applied,
    NoInterface,
    Unsupported,
    Simulated,
    Failed(String),
}

/// Snapshot of user preference, active overrides, and effective power-save mode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    pub preference: bool,
    pub effective: bool,
    pub active_reasons: Vec<LeaseReason>,
    pub apply: Option<ApplyOutcome>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            preference: DEFAULT_ENABLED,
            effective: DEFAULT_ENABLED,
            active_reasons: Vec::new(),
            apply: None,
        }
    }
}

impl State {
    pub fn cast_active(&self) -> bool {
        self.active_reasons.contains(&LeaseReason::Cast)
    }

    pub fn lan_active(&self) -> bool {
        self.active_reasons.contains(&LeaseReason::Lan)
    }

    pub fn is_forced_off(&self) -> bool {
        !self.active_reasons.is_empty()
    }
}

/// Hardware application backend (abstracted for deterministic unit tests).
pub trait Backend: Send + Sync {
    fn apply(&self, enabled: bool) -> ApplyOutcome;
}

/// Default production backend using `nl80211` on Linux (simulated with `GIZLET_FAKE_DEVICES=1`).
pub struct SystemBackend;

impl Backend for SystemBackend {
    fn apply(&self, enabled: bool) -> ApplyOutcome {
        if std::env::var_os("GIZLET_FAKE_DEVICES").is_some_and(|v| v == "1") {
            return ApplyOutcome::Simulated;
        }
        apply_system(enabled)
    }
}

pub fn config_path(prefix: &Path) -> PathBuf {
    prefix.join(CONFIG_REL)
}

pub fn default_run_dir(prefix: &Path) -> PathBuf {
    gizlet_base::paths::run_dir(prefix)
}

pub fn lock_path(run_dir: &Path) -> PathBuf {
    run_dir.join(LOCK_FILE)
}

pub fn leases_path(run_dir: &Path) -> PathBuf {
    run_dir.join(LEASES_FILE)
}

/// Parses `device/settings/wifi-power-save.ini`, defaulting to `true`.
/// Last valid `enabled = true|false` line wins (case-insensitive); invalid values
/// and comments are ignored so a partially corrupt file keeps a safe value.
pub fn parse_config(text: &str) -> bool {
    let trimmed = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut enabled = DEFAULT_ENABLED;
    for line in trimmed.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case("enabled") {
            let v = v.trim();
            if v.eq_ignore_ascii_case("true") {
                enabled = true;
            } else if v.eq_ignore_ascii_case("false") {
                enabled = false;
            }
        }
    }
    enabled
}

pub fn render_config(enabled: bool) -> String {
    format!(
        "# Device Wi-Fi power-save preference (true/false).\n\
         # Cast and Virtual LAN temporarily force power save off while active.\n\
         enabled = {}\n",
        if enabled { "true" } else { "false" }
    )
}

pub fn load(prefix: &Path) -> bool {
    fs::read_to_string(config_path(prefix))
        .map(|raw| parse_config(&raw))
        .unwrap_or(DEFAULT_ENABLED)
}

pub fn save(prefix: &Path, enabled: bool) -> io::Result<()> {
    gizlet_base::write_atomic(&config_path(prefix), render_config(enabled).as_bytes())
}

/// Validates a Linux network interface name before passing it to C APIs.
pub fn is_valid_iface_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() < 16
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Lists sorted wireless interface names under `net_dir` (usually `/sys/class/net`).
pub fn list_wifi_interfaces_in(net_dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(net_dir) else {
        return Vec::new();
    };
    let mut ifaces = BTreeSet::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !is_valid_iface_name(&name) {
            continue;
        }
        let path = entry.path();
        if path.join("wireless").is_dir() || path.join("phy80211").is_dir() {
            ifaces.insert(name);
        }
    }
    ifaces.into_iter().collect()
}

#[cfg(target_os = "linux")]
pub fn wifi_interfaces() -> Vec<String> {
    list_wifi_interfaces_in(Path::new("/sys/class/net"))
}

#[cfg(not(target_os = "linux"))]
pub fn wifi_interfaces() -> Vec<String> {
    Vec::new()
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct PidLease {
    pid: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct LanLease {
    seq: u64,
    #[serde(default)]
    connecting_pid: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct LeaseFile {
    #[serde(default)]
    cast: Option<PidLease>,
    #[serde(default)]
    lan: Option<LanLease>,
    #[serde(default)]
    next_lan_seq: u64,
}

impl LeaseFile {
    fn reasons(&self) -> Vec<LeaseReason> {
        let mut out = Vec::new();
        if self.cast.is_some() {
            out.push(LeaseReason::Cast);
        }
        if self.lan.is_some() {
            out.push(LeaseReason::Lan);
        }
        out
    }

    fn is_empty(&self) -> bool {
        self.cast.is_none() && self.lan.is_none()
    }

    fn effective(&self, preference: bool) -> bool {
        if self.is_empty() {
            preference
        } else {
            false
        }
    }

    fn prune_dead(&mut self, is_alive: impl Fn(u32) -> bool) -> bool {
        let mut pruned = false;
        if let Some(entry) = &self.cast {
            if !is_alive(entry.pid) {
                self.cast = None;
                pruned = true;
            }
        }
        if let Some(lan) = &mut self.lan {
            if lan.connecting_pid.is_some_and(|pid| !is_alive(pid)) {
                lan.connecting_pid = None;
                pruned = true;
            }
        }
        pruned
    }

    fn acquire(&mut self, reason: LeaseReason, pid: Option<u32>) {
        match reason {
            LeaseReason::Cast => {
                self.cast = Some(PidLease {
                    pid: pid.unwrap_or_else(std::process::id),
                });
            }
            LeaseReason::Lan => {
                self.next_lan_seq = self.next_lan_seq.wrapping_add(1).max(1);
                self.lan = Some(LanLease {
                    seq: self.next_lan_seq,
                    connecting_pid: pid,
                });
            }
        }
    }

    fn release(&mut self, reason: LeaseReason) -> bool {
        match reason {
            LeaseReason::Cast => self.cast.take().is_some(),
            LeaseReason::Lan => self.lan.take().is_some(),
        }
    }
}

fn read_leases(run_dir: &Path) -> LeaseFile {
    let Ok(bytes) = fs::read(leases_path(run_dir)) else {
        return LeaseFile::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

fn write_leases(run_dir: &Path, leases: &LeaseFile) -> io::Result<()> {
    let bytes = serde_json::to_vec(leases)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    gizlet_base::write_atomic(&leases_path(run_dir), &bytes)
}

fn process_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        if pid == 0 {
            return false;
        }
        unsafe {
            libc::kill(pid as libc::pid_t, 0) == 0
                || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
        }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

struct LockGuard {
    _file: File,
}

fn acquire_lock(run_dir: &Path) -> io::Result<LockGuard> {
    fs::create_dir_all(run_dir)?;
    let path = lock_path(run_dir);
    let mut opts = OpenOptions::new();
    opts.create(true).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        let fd = file.as_raw_fd();
        loop {
            let rc = unsafe { libc::flock(fd, libc::LOCK_EX) };
            if rc == 0 {
                break;
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        }
    }
    Ok(LockGuard { _file: file })
}

#[cfg(unix)]
impl Drop for LockGuard {
    fn drop(&mut self) {
        use std::os::unix::io::AsRawFd;
        unsafe {
            libc::flock(self._file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

fn build_state(preference: bool, leases: &LeaseFile, apply: Option<ApplyOutcome>) -> State {
    State {
        preference,
        effective: leases.effective(preference),
        active_reasons: leases.reasons(),
        apply,
    }
}

fn with_alive_leases<R>(
    run_dir: &Path,
    is_alive: impl Fn(u32) -> bool,
    f: impl FnOnce(&mut LeaseFile, bool, Result<(), io::Error>) -> R,
) -> R {
    match acquire_lock(run_dir) {
        Ok(_lock) => {
            let mut leases = read_leases(run_dir);
            let pruned = leases.prune_dead(is_alive);
            f(&mut leases, pruned, Ok(()))
        }
        Err(err) => {
            let mut leases = read_leases(run_dir);
            let pruned = leases.prune_dead(is_alive);
            f(&mut leases, pruned, Err(err))
        }
    }
}

pub fn state_at(prefix: &Path, run_dir: &Path) -> State {
    state_at_with(prefix, run_dir, process_alive)
}

pub fn state_at_with(prefix: &Path, run_dir: &Path, is_alive: impl Fn(u32) -> bool) -> State {
    let preference = load(prefix);
    let mut leases = read_leases(run_dir);
    leases.prune_dead(is_alive);
    build_state(preference, &leases, None)
}

pub fn state(prefix: &Path) -> State {
    state_at(prefix, &default_run_dir(prefix))
}

pub fn is_reason_active_at(prefix: &Path, run_dir: &Path, reason: LeaseReason) -> bool {
    state_at(prefix, run_dir).active_reasons.contains(&reason)
}

pub fn is_reason_active(prefix: &Path, reason: LeaseReason) -> bool {
    is_reason_active_at(prefix, &default_run_dir(prefix), reason)
}

pub fn acquire_at(
    prefix: &Path,
    run_dir: &Path,
    reason: LeaseReason,
    pid: Option<u32>,
    backend: &dyn Backend,
) -> State {
    acquire_at_with(prefix, run_dir, reason, pid, process_alive, backend)
}

pub fn acquire_at_with(
    prefix: &Path,
    run_dir: &Path,
    reason: LeaseReason,
    pid: Option<u32>,
    is_alive: impl Fn(u32) -> bool,
    backend: &dyn Backend,
) -> State {
    acquire_if_at_with(prefix, run_dir, reason, pid, is_alive, || true, backend).unwrap()
}

/// Acquires `reason` only if `should_apply()` still holds once the shared lock
/// is acquired, preventing delayed workers from overwriting a newer operation.
pub fn acquire_if_at(
    prefix: &Path,
    run_dir: &Path,
    reason: LeaseReason,
    pid: Option<u32>,
    should_apply: impl FnOnce() -> bool,
    backend: &dyn Backend,
) -> Option<State> {
    acquire_if_at_with(prefix, run_dir, reason, pid, process_alive, should_apply, backend)
}

pub fn acquire_if_at_with(
    prefix: &Path,
    run_dir: &Path,
    reason: LeaseReason,
    pid: Option<u32>,
    is_alive: impl Fn(u32) -> bool,
    should_apply: impl FnOnce() -> bool,
    backend: &dyn Backend,
) -> Option<State> {
    with_alive_leases(run_dir, is_alive, |leases, _pruned, lock_res| {
        if !should_apply() {
            return None;
        }
        let preference = load(prefix);
        leases.acquire(reason, pid);
        let save_err = lock_res.and_then(|()| write_leases(run_dir, leases));
        let apply = match save_err {
            Ok(()) => backend.apply(false),
            Err(e) => {
                // Still attempt to disable Wi-Fi power save for the caller's session.
                let _ = backend.apply(false);
                ApplyOutcome::Failed(e.to_string())
            }
        };
        Some(build_state(preference, leases, Some(apply)))
    })
}

pub fn acquire(prefix: &Path, reason: LeaseReason, pid: Option<u32>) -> State {
    acquire_at(prefix, &default_run_dir(prefix), reason, pid, &SystemBackend)
}

pub fn release_at(
    prefix: &Path,
    run_dir: &Path,
    reason: LeaseReason,
    backend: &dyn Backend,
) -> State {
    release_at_with(prefix, run_dir, reason, process_alive, backend)
}

pub fn release_at_with(
    prefix: &Path,
    run_dir: &Path,
    reason: LeaseReason,
    is_alive: impl Fn(u32) -> bool,
    backend: &dyn Backend,
) -> State {
    release_if_at_with(prefix, run_dir, reason, is_alive, || true, backend).unwrap()
}

/// Releases `reason` only if `should_apply()` still holds once the shared lock
/// is acquired, preventing delayed workers from undoing a newer operation.
pub fn release_if_at(
    prefix: &Path,
    run_dir: &Path,
    reason: LeaseReason,
    should_apply: impl FnOnce() -> bool,
    backend: &dyn Backend,
) -> Option<State> {
    release_if_at_with(prefix, run_dir, reason, process_alive, should_apply, backend)
}

pub fn release_if_at_with(
    prefix: &Path,
    run_dir: &Path,
    reason: LeaseReason,
    is_alive: impl Fn(u32) -> bool,
    should_apply: impl FnOnce() -> bool,
    backend: &dyn Backend,
) -> Option<State> {
    with_alive_leases(run_dir, is_alive, |leases, pruned, lock_res| {
        if !should_apply() {
            return None;
        }
        let preference = load(prefix);
        let removed = leases.release(reason);
        let save_err = if removed || pruned {
            lock_res.and_then(|()| write_leases(run_dir, leases))
        } else {
            lock_res
        };
        let effective = leases.effective(preference);
        let apply = match save_err {
            Ok(()) => backend.apply(effective),
            Err(e) => ApplyOutcome::Failed(e.to_string()),
        };
        Some(build_state(preference, leases, Some(apply)))
    })
}

pub fn release(prefix: &Path, reason: LeaseReason) -> State {
    release_at(prefix, &default_run_dir(prefix), reason, &SystemBackend)
}

/// Releases `reason` (typically `LeaseReason::Cast`) and, if a settled `Lan`
/// lease (not actively starting under a live `connecting_pid`) is recorded,
/// probes `lan_is_idle()` outside the flock before applying the resulting mode.
/// If `lan_is_idle()` returns `true` and the `Lan` lease sequence number did
/// not change during the probe, the stale `Lan` lease is pruned atomically so
/// power save can restore even after Launcher exited.
pub fn release_with_lan_probe_at(
    prefix: &Path,
    run_dir: &Path,
    reason: LeaseReason,
    lan_is_idle: impl FnOnce() -> bool,
    backend: &dyn Backend,
) -> State {
    release_with_lan_probe_at_with(prefix, run_dir, reason, process_alive, lan_is_idle, backend)
}

pub fn release_with_lan_probe_at_with(
    prefix: &Path,
    run_dir: &Path,
    reason: LeaseReason,
    is_alive: impl Fn(u32) -> bool,
    lan_is_idle: impl FnOnce() -> bool,
    backend: &dyn Backend,
) -> State {
    enum Step {
        Done(State),
        Probe(u64),
    }
    let step = with_alive_leases(run_dir, &is_alive, |leases, pruned, lock_res| {
        let preference = load(prefix);
        let removed = leases.release(reason);
        let save_err = if removed || pruned {
            lock_res.and_then(|()| write_leases(run_dir, leases))
        } else {
            lock_res
        };
        if let Some(lan) = leases.lan.as_ref() {
            if lan.connecting_pid.is_none() {
                return Step::Probe(lan.seq);
            }
        }
        let effective = leases.effective(preference);
        let apply = match save_err {
            Ok(()) => backend.apply(effective),
            Err(e) => ApplyOutcome::Failed(e.to_string()),
        };
        Step::Done(build_state(preference, leases, Some(apply)))
    });

    let expected = match step {
        Step::Done(state) => return state,
        Step::Probe(seq) => seq,
    };

    let stale_lan = lan_is_idle();
    with_alive_leases(run_dir, is_alive, |leases, pruned, lock_res| {
        let preference = load(prefix);
        let mut dirty = pruned;
        if stale_lan
            && leases
                .lan
                .as_ref()
                .is_some_and(|l| l.seq == expected && l.connecting_pid.is_none())
        {
            leases.lan = None;
            dirty = true;
        }
        let save_err = if dirty {
            lock_res.and_then(|()| write_leases(run_dir, leases))
        } else {
            lock_res
        };
        let effective = leases.effective(preference);
        let apply = match save_err {
            Ok(()) => backend.apply(effective),
            Err(e) => ApplyOutcome::Failed(e.to_string()),
        };
        build_state(preference, leases, Some(apply))
    })
}

/// Atomically persists the user's preference and reconciles hardware against
/// any active `Cast`/`Lan` leases under the same cross-process lock. On save
/// failure, neither the lease state nor the wireless interface is modified.
pub fn set_user_preference_at(
    prefix: &Path,
    run_dir: &Path,
    enabled: bool,
    backend: &dyn Backend,
) -> io::Result<State> {
    set_user_preference_at_with(prefix, run_dir, enabled, process_alive, backend)
}

pub fn set_user_preference_at_with(
    prefix: &Path,
    run_dir: &Path,
    enabled: bool,
    is_alive: impl Fn(u32) -> bool,
    backend: &dyn Backend,
) -> io::Result<State> {
    with_alive_leases(run_dir, is_alive, |leases, pruned, lock_res| {
        save(prefix, enabled)?;
        let save_err = if pruned {
            lock_res.and_then(|()| write_leases(run_dir, leases))
        } else {
            lock_res
        };
        let effective = leases.effective(enabled);
        let apply = match save_err {
            Ok(()) => backend.apply(effective),
            Err(e) => ApplyOutcome::Failed(e.to_string()),
        };
        Ok(build_state(enabled, leases, Some(apply)))
    })
}

pub fn set_user_preference(prefix: &Path, enabled: bool) -> io::Result<State> {
    set_user_preference_at(prefix, &default_run_dir(prefix), enabled, &SystemBackend)
}

/// Prunes dead-PID leases and unconditionally applies the resulting effective mode.
pub fn reconcile_at(prefix: &Path, run_dir: &Path, backend: &dyn Backend) -> State {
    reconcile_at_with(prefix, run_dir, process_alive, backend)
}

pub fn reconcile_at_with(
    prefix: &Path,
    run_dir: &Path,
    is_alive: impl Fn(u32) -> bool,
    backend: &dyn Backend,
) -> State {
    with_alive_leases(run_dir, is_alive, |leases, pruned, lock_res| {
        let preference = load(prefix);
        let save_err = if pruned {
            lock_res.and_then(|()| write_leases(run_dir, leases))
        } else {
            lock_res
        };
        let effective = leases.effective(preference);
        let apply = match save_err {
            Ok(()) => backend.apply(effective),
            Err(e) => ApplyOutcome::Failed(e.to_string()),
        };
        build_state(preference, leases, Some(apply))
    })
}

pub fn reconcile(prefix: &Path) -> State {
    reconcile_at(prefix, &default_run_dir(prefix), &SystemBackend)
}

/// Refreshes lease state and prunes dead-PID leases; only touches hardware if a
/// dead-PID lease was actually cleaned up.
pub fn refresh_state_at(prefix: &Path, run_dir: &Path, backend: &dyn Backend) -> State {
    refresh_state_at_with(prefix, run_dir, process_alive, backend)
}

pub fn refresh_state_at_with(
    prefix: &Path,
    run_dir: &Path,
    is_alive: impl Fn(u32) -> bool,
    backend: &dyn Backend,
) -> State {
    with_alive_leases(run_dir, is_alive, |leases, pruned, lock_res| {
        let preference = load(prefix);
        if !pruned {
            return build_state(preference, leases, None);
        }
        let save_err = lock_res.and_then(|()| write_leases(run_dir, leases));
        let effective = leases.effective(preference);
        let apply = match save_err {
            Ok(()) => backend.apply(effective),
            Err(e) => ApplyOutcome::Failed(e.to_string()),
        };
        build_state(preference, leases, Some(apply))
    })
}

pub fn refresh_state(prefix: &Path) -> State {
    refresh_state_at(prefix, &default_run_dir(prefix), &SystemBackend)
}

// --- Pure Generic Netlink (nl80211) framing & parsing helpers ---
// Verified against Linux include/uapi/linux/nl80211.h and genetlink.h.

#[cfg(any(target_os = "linux", test))]
const NLMSG_HDRLEN: usize = 16;
#[cfg(any(target_os = "linux", test))]
const GENL_HDRLEN: usize = 4;
#[cfg(any(target_os = "linux", test))]
const NLA_HDRLEN: usize = 4;
#[cfg(any(target_os = "linux", test))]
const NLMSG_ERROR: u16 = 2;
#[cfg(any(target_os = "linux", test))]
const NLM_F_REQUEST: u16 = 1;
#[cfg(any(target_os = "linux", test))]
const NLM_F_ACK: u16 = 4;
#[cfg(any(target_os = "linux", test))]
const GENL_ID_CTRL: u16 = 0x10;
#[cfg(any(target_os = "linux", test))]
const CTRL_CMD_GETFAMILY: u8 = 3;
#[cfg(any(target_os = "linux", test))]
const CTRL_ATTR_FAMILY_ID: u16 = 1;
#[cfg(any(target_os = "linux", test))]
const CTRL_ATTR_FAMILY_NAME: u16 = 2;
#[cfg(any(target_os = "linux", test))]
const NL80211_CMD_SET_POWER_SAVE: u8 = 61;
#[cfg(any(target_os = "linux", test))]
const NL80211_ATTR_IFINDEX: u16 = 3;
#[cfg(any(target_os = "linux", test))]
const NL80211_ATTR_PS_STATE: u16 = 93;
#[cfg(any(target_os = "linux", test))]
const NL80211_PS_DISABLED: u32 = 0;
#[cfg(any(target_os = "linux", test))]
const NL80211_PS_ENABLED: u32 = 1;
#[cfg(target_os = "linux")]
const NETLINK_GENERIC: libc::c_int = 16;

#[cfg(any(target_os = "linux", test))]
fn align4(n: usize) -> usize {
    (n + 3) & !3
}

#[cfg(any(target_os = "linux", test))]
fn push_attr(buf: &mut Vec<u8>, attr_type: u16, payload: &[u8]) {
    let nla_len = (NLA_HDRLEN + payload.len()) as u16;
    buf.extend_from_slice(&nla_len.to_ne_bytes());
    buf.extend_from_slice(&attr_type.to_ne_bytes());
    buf.extend_from_slice(payload);
    let pad = align4(payload.len()) - payload.len();
    buf.resize(buf.len() + pad, 0);
}

#[cfg(any(target_os = "linux", test))]
fn build_genl_msg(msg_type: u16, flags: u16, seq: u32, cmd: u8, version: u8, attrs: &[u8]) -> Vec<u8> {
    let total = NLMSG_HDRLEN + GENL_HDRLEN + attrs.len();
    let mut buf = Vec::with_capacity(total);
    buf.extend_from_slice(&(total as u32).to_ne_bytes());
    buf.extend_from_slice(&msg_type.to_ne_bytes());
    buf.extend_from_slice(&flags.to_ne_bytes());
    buf.extend_from_slice(&seq.to_ne_bytes());
    buf.extend_from_slice(&0u32.to_ne_bytes()); // nlmsg_pid
    buf.push(cmd);
    buf.push(version);
    buf.extend_from_slice(&0u16.to_ne_bytes()); // reserved
    buf.extend_from_slice(attrs);
    buf
}

#[cfg(any(target_os = "linux", test))]
fn build_getfamily_msg(seq: u32, family_name: &[u8]) -> Vec<u8> {
    let mut attrs = Vec::new();
    let mut name = family_name.to_vec();
    if name.last() != Some(&0) {
        name.push(0);
    }
    push_attr(&mut attrs, CTRL_ATTR_FAMILY_NAME, &name);
    build_genl_msg(GENL_ID_CTRL, NLM_F_REQUEST, seq, CTRL_CMD_GETFAMILY, 1, &attrs)
}

#[cfg(any(target_os = "linux", test))]
fn build_set_ps_msg(family_id: u16, seq: u32, ifindex: u32, enabled: bool) -> Vec<u8> {
    let mut attrs = Vec::new();
    let ps = if enabled {
        NL80211_PS_ENABLED
    } else {
        NL80211_PS_DISABLED
    };
    push_attr(&mut attrs, NL80211_ATTR_IFINDEX, &ifindex.to_ne_bytes());
    push_attr(&mut attrs, NL80211_ATTR_PS_STATE, &ps.to_ne_bytes());
    build_genl_msg(
        family_id,
        NLM_F_REQUEST | NLM_F_ACK,
        seq,
        NL80211_CMD_SET_POWER_SAVE,
        0,
        &attrs,
    )
}

#[cfg(any(target_os = "linux", test))]
fn parse_nlmsg_error(msg: &[u8]) -> Option<i32> {
    if msg.len() < NLMSG_HDRLEN + 4 {
        return None;
    }
    let msg_type = u16::from_ne_bytes([msg[4], msg[5]]);
    if msg_type != NLMSG_ERROR {
        return None;
    }
    Some(i32::from_ne_bytes([
        msg[NLMSG_HDRLEN],
        msg[NLMSG_HDRLEN + 1],
        msg[NLMSG_HDRLEN + 2],
        msg[NLMSG_HDRLEN + 3],
    ]))
}

#[cfg(any(target_os = "linux", test))]
fn parse_family_id(msg: &[u8]) -> Option<u16> {
    if msg.len() < NLMSG_HDRLEN + GENL_HDRLEN {
        return None;
    }
    let msg_len = u32::from_ne_bytes([msg[0], msg[1], msg[2], msg[3]]) as usize;
    let end = msg_len.min(msg.len());
    let mut offset = NLMSG_HDRLEN + GENL_HDRLEN;
    while offset + NLA_HDRLEN <= end {
        let nla_len = u16::from_ne_bytes([msg[offset], msg[offset + 1]]) as usize;
        let nla_type = u16::from_ne_bytes([msg[offset + 2], msg[offset + 3]]) & 0x3fff;
        if nla_len < NLA_HDRLEN || offset + nla_len > end {
            break;
        }
        let payload = &msg[offset + NLA_HDRLEN..offset + nla_len];
        if nla_type == CTRL_ATTR_FAMILY_ID && payload.len() >= 2 {
            return Some(u16::from_ne_bytes([payload[0], payload[1]]));
        }
        offset += align4(nla_len);
    }
    None
}

#[cfg(any(target_os = "linux", test))]
fn classify_errno(errno: i32) -> ApplyOutcome {
    let e = errno.abs();
    if e == 0 {
        return ApplyOutcome::Applied;
    }
    #[cfg(unix)]
    {
        if matches!(e, libc::EOPNOTSUPP | libc::ENOTSUP | libc::ENOSYS) {
            return ApplyOutcome::Unsupported;
        }
        if matches!(e, libc::ENODEV | libc::ENOENT) {
            return ApplyOutcome::NoInterface;
        }
    }
    #[cfg(not(unix))]
    {
        if e == 95 || e == 38 {
            return ApplyOutcome::Unsupported;
        }
        if e == 19 || e == 2 {
            return ApplyOutcome::NoInterface;
        }
    }
    ApplyOutcome::Failed(io::Error::from_raw_os_error(e).to_string())
}

#[cfg(target_os = "linux")]
struct NlSocket {
    fd: libc::c_int,
}

#[cfg(target_os = "linux")]
impl NlSocket {
    fn open() -> Result<Self, ApplyOutcome> {
        let fd = unsafe {
            libc::socket(
                libc::AF_NETLINK,
                libc::SOCK_RAW | libc::SOCK_CLOEXEC,
                NETLINK_GENERIC,
            )
        };
        if fd < 0 {
            return Err(classify_errno(
                io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO),
            ));
        }
        let sock = Self { fd };
        let tv = libc::timeval {
            tv_sec: 1,
            tv_usec: 0,
        };
        unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_RCVTIMEO,
                &tv as *const _ as *const libc::c_void,
                std::mem::size_of::<libc::timeval>() as libc::socklen_t,
            );
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_SNDTIMEO,
                &tv as *const _ as *const libc::c_void,
                std::mem::size_of::<libc::timeval>() as libc::socklen_t,
            );
            let mut addr: libc::sockaddr_nl = std::mem::zeroed();
            addr.nl_family = libc::AF_NETLINK as u16;
            if libc::bind(
                fd,
                &addr as *const _ as *const libc::sockaddr,
                std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
            ) < 0
            {
                return Err(classify_errno(
                    io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO),
                ));
            }
        }
        Ok(sock)
    }

    fn send_and_recv(&self, req: &[u8], expected_seq: u32) -> Result<Vec<u8>, ApplyOutcome> {
        let mut dest: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        dest.nl_family = libc::AF_NETLINK as u16;
        loop {
            let sent = unsafe {
                libc::sendto(
                    self.fd,
                    req.as_ptr() as *const libc::c_void,
                    req.len(),
                    0,
                    &dest as *const _ as *const libc::sockaddr,
                    std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
                )
            };
            if sent >= 0 {
                break;
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(classify_errno(err.raw_os_error().unwrap_or(libc::EIO)));
            }
        }
        let mut buf = vec![0u8; 4096];
        for _ in 0..8 {
            let n = unsafe {
                libc::recv(
                    self.fd,
                    buf.as_mut_ptr() as *mut libc::c_void,
                    buf.len(),
                    0,
                )
            };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(classify_errno(err.raw_os_error().unwrap_or(libc::EIO)));
            }
            let n = n as usize;
            let mut off = 0usize;
            while off + NLMSG_HDRLEN <= n {
                let len = u32::from_ne_bytes([
                    buf[off],
                    buf[off + 1],
                    buf[off + 2],
                    buf[off + 3],
                ]) as usize;
                let seq = u32::from_ne_bytes([
                    buf[off + 8],
                    buf[off + 9],
                    buf[off + 10],
                    buf[off + 11],
                ]);
                if len < NLMSG_HDRLEN || off + len > n {
                    break;
                }
                if seq == expected_seq {
                    return Ok(buf[off..off + len].to_vec());
                }
                off += align4(len);
            }
        }
        Err(ApplyOutcome::Failed("timed out waiting for nl80211 reply".into()))
    }
}

#[cfg(target_os = "linux")]
impl Drop for NlSocket {
    fn drop(&mut self) {
        unsafe {
            libc::close(self.fd);
        }
    }
}

#[cfg(target_os = "linux")]
fn apply_system(enabled: bool) -> ApplyOutcome {
    let ifaces = wifi_interfaces();
    if ifaces.is_empty() {
        return ApplyOutcome::NoInterface;
    }
    let sock = match NlSocket::open() {
        Ok(s) => s,
        Err(outcome) => return outcome,
    };
    let family_req = build_getfamily_msg(1, b"nl80211");
    let family_reply = match sock.send_and_recv(&family_req, 1) {
        Ok(msg) => msg,
        Err(outcome) => return outcome,
    };
    if let Some(err) = parse_nlmsg_error(&family_reply) {
        if err != 0 {
            return if err.abs() == libc::ENOENT {
                ApplyOutcome::Unsupported
            } else {
                classify_errno(err)
            };
        }
    }
    let Some(family_id) = parse_family_id(&family_reply) else {
        return ApplyOutcome::Unsupported;
    };

    let mut applied = false;
    let mut unsupported = false;
    let mut last_err = None;
    for (idx, iface) in ifaces.iter().enumerate() {
        let Ok(cname) = std::ffi::CString::new(iface.as_str()) else {
            continue;
        };
        let ifindex = unsafe { libc::if_nametoindex(cname.as_ptr()) };
        if ifindex == 0 {
            continue;
        }
        let seq = 2 + idx as u32;
        let req = build_set_ps_msg(family_id, seq, ifindex, enabled);
        match sock.send_and_recv(&req, seq) {
            Ok(reply) => match parse_nlmsg_error(&reply) {
                Some(0) => applied = true,
                Some(err) => match classify_errno(err) {
                    ApplyOutcome::Unsupported => unsupported = true,
                    ApplyOutcome::NoInterface => {}
                    ApplyOutcome::Failed(msg) => last_err = Some(msg),
                    ApplyOutcome::Applied | ApplyOutcome::Simulated => applied = true,
                },
                None => {
                    last_err = Some("unexpected nl80211 response".into());
                }
            },
            Err(ApplyOutcome::Unsupported) => unsupported = true,
            Err(ApplyOutcome::NoInterface) => {}
            Err(ApplyOutcome::Failed(msg)) => last_err = Some(msg),
            Err(ApplyOutcome::Applied | ApplyOutcome::Simulated) => applied = true,
        }
    }

    if applied {
        ApplyOutcome::Applied
    } else if let Some(msg) = last_err {
        ApplyOutcome::Failed(msg)
    } else if unsupported {
        ApplyOutcome::Unsupported
    } else {
        ApplyOutcome::NoInterface
    }
}

#[cfg(not(target_os = "linux"))]
fn apply_system(_enabled: bool) -> ApplyOutcome {
    ApplyOutcome::Unsupported
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dirs(label: &str) -> (PathBuf, PathBuf) {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "gizlet-wifi-ps-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let prefix = root.join("prefix");
        let run_dir = root.join("run");
        fs::create_dir_all(&prefix).unwrap();
        fs::create_dir_all(&run_dir).unwrap();
        (prefix, run_dir)
    }

    #[derive(Clone, Default)]
    struct MockBackend {
        calls: Arc<Mutex<Vec<bool>>>,
        outcome: Arc<Mutex<Option<ApplyOutcome>>>,
    }

    impl MockBackend {
        fn calls(&self) -> Vec<bool> {
            self.calls.lock().unwrap().clone()
        }

        fn set_outcome(&self, outcome: ApplyOutcome) {
            *self.outcome.lock().unwrap() = Some(outcome);
        }
    }

    impl Backend for MockBackend {
        fn apply(&self, enabled: bool) -> ApplyOutcome {
            self.calls.lock().unwrap().push(enabled);
            self.outcome
                .lock()
                .unwrap()
                .clone()
                .unwrap_or(ApplyOutcome::Applied)
        }
    }

    #[test]
    fn config_parses_renders_and_defaults_to_enabled() {
        assert!(parse_config(""));
        assert!(parse_config("# enabled = false\n"));
        assert!(parse_config("enabled = true\n"));
        assert!(parse_config("enabled = garbage\n"));
        assert!(!parse_config("enabled = false\n"));
        assert!(!parse_config("\u{feff}# note\r\nENABLED = FALSE \r\n"));
        assert!(!parse_config("enabled = true\nenabled = false\n"));
        assert!(!parse_config("enabled = false\nenabled = invalid\n"));
        assert!(parse_config("enabled = false\nenabled = true\n"));

        assert!(parse_config(&render_config(true)));
        assert!(!parse_config(&render_config(false)));

        let (prefix, _run) = temp_dirs("cfg");
        assert!(load(&prefix), "missing config preserves default-on behavior");
        save(&prefix, false).unwrap();
        assert!(!load(&prefix));
        save(&prefix, true).unwrap();
        assert!(load(&prefix));
        let _ = fs::remove_dir_all(prefix.parent().unwrap());
    }

    #[test]
    fn lists_and_validates_wifi_interfaces() {
        let (root, _run) = temp_dirs("ifaces");
        fs::create_dir_all(root.join("eth0")).unwrap();
        fs::create_dir_all(root.join("lo")).unwrap();
        fs::create_dir_all(root.join("wlan1/phy80211")).unwrap();
        fs::create_dir_all(root.join("wlan0/wireless")).unwrap();
        fs::create_dir_all(root.join("bad;name/wireless")).unwrap();
        assert_eq!(list_wifi_interfaces_in(&root), vec!["wlan0", "wlan1"]);
        assert!(is_valid_iface_name("wlan0"));
        assert!(is_valid_iface_name("wlx00112233445"));
        assert!(!is_valid_iface_name(""));
        assert!(!is_valid_iface_name("wlan0;reboot"));
        assert!(!is_valid_iface_name("abcdefghijklmnop"));
        let _ = fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn netlink_messages_and_parsers_round_trip() {
        let gf = build_getfamily_msg(1, b"nl80211");
        assert_eq!(u16::from_ne_bytes([gf[4], gf[5]]), GENL_ID_CTRL);
        assert_eq!(u16::from_ne_bytes([gf[6], gf[7]]), NLM_F_REQUEST);
        assert_eq!(u32::from_ne_bytes([gf[8], gf[9], gf[10], gf[11]]), 1);
        assert_eq!(gf[NLMSG_HDRLEN], CTRL_CMD_GETFAMILY);
        assert_eq!(&gf[NLMSG_HDRLEN + GENL_HDRLEN + NLA_HDRLEN..NLMSG_HDRLEN + GENL_HDRLEN + NLA_HDRLEN + 8], b"nl80211\0");

        let mut family_attrs = Vec::new();
        push_attr(&mut family_attrs, CTRL_ATTR_FAMILY_NAME, b"nl80211\0");
        push_attr(&mut family_attrs, CTRL_ATTR_FAMILY_ID, &0x001bu16.to_ne_bytes());
        let reply = build_genl_msg(GENL_ID_CTRL, 0, 1, 1, 2, &family_attrs);
        assert_eq!(parse_family_id(&reply), Some(0x001b));

        let ps_off = build_set_ps_msg(0x001b, 2, 7, false);
        assert_eq!(u16::from_ne_bytes([ps_off[4], ps_off[5]]), 0x001b);
        assert_eq!(u16::from_ne_bytes([ps_off[6], ps_off[7]]), NLM_F_REQUEST | NLM_F_ACK);
        assert_eq!(ps_off[NLMSG_HDRLEN], NL80211_CMD_SET_POWER_SAVE);
        let a1_off = NLMSG_HDRLEN + GENL_HDRLEN;
        assert_eq!(u16::from_ne_bytes([ps_off[a1_off + 2], ps_off[a1_off + 3]]), NL80211_ATTR_IFINDEX);
        assert_eq!(u32::from_ne_bytes(ps_off[a1_off + 4..a1_off + 8].try_into().unwrap()), 7);
        let a2_off = a1_off + 8;
        assert_eq!(u16::from_ne_bytes([ps_off[a2_off + 2], ps_off[a2_off + 3]]), NL80211_ATTR_PS_STATE);
        assert_eq!(u32::from_ne_bytes(ps_off[a2_off + 4..a2_off + 8].try_into().unwrap()), NL80211_PS_DISABLED);

        let ps_on = build_set_ps_msg(0x001b, 3, 7, true);
        assert_eq!(u32::from_ne_bytes(ps_on[a2_off + 4..a2_off + 8].try_into().unwrap()), NL80211_PS_ENABLED);

        let mut ack = vec![0u8; NLMSG_HDRLEN + 4];
        ack[0..4].copy_from_slice(&((NLMSG_HDRLEN + 4) as u32).to_ne_bytes());
        ack[4..6].copy_from_slice(&NLMSG_ERROR.to_ne_bytes());
        ack[NLMSG_HDRLEN..NLMSG_HDRLEN + 4].copy_from_slice(&0i32.to_ne_bytes());
        assert_eq!(parse_nlmsg_error(&ack), Some(0));

        #[cfg(unix)]
        {
            assert_eq!(classify_errno(0), ApplyOutcome::Applied);
            assert_eq!(classify_errno(-libc::EOPNOTSUPP), ApplyOutcome::Unsupported);
            assert_eq!(classify_errno(-libc::ENODEV), ApplyOutcome::NoInterface);
        }
    }

    #[test]
    fn arbitrates_cast_and_lan_in_both_release_orders() {
        let (prefix, run_dir) = temp_dirs("orders");
        let backend = MockBackend::default();

        // Cast first, LAN second, Cast exits first -> stays off until LAN exits -> restores true.
        let s = acquire_at(&prefix, &run_dir, LeaseReason::Cast, Some(std::process::id()), &backend);
        assert!(!s.effective);
        assert!(s.cast_active());
        assert!(!s.lan_active());

        let s = acquire_at(&prefix, &run_dir, LeaseReason::Lan, None, &backend);
        assert!(!s.effective);
        assert_eq!(s.active_reasons, vec![LeaseReason::Cast, LeaseReason::Lan]);

        let s = release_at(&prefix, &run_dir, LeaseReason::Cast, &backend);
        assert!(!s.effective, "LAN still holds low-latency override");
        assert_eq!(s.active_reasons, vec![LeaseReason::Lan]);

        let s = release_at(&prefix, &run_dir, LeaseReason::Lan, &backend);
        assert!(s.effective, "both released -> restore default preference true");
        assert!(s.active_reasons.is_empty());
        assert_eq!(backend.calls(), vec![false, false, false, true]);

        // LAN acquired twice is idempotent; Cast exits second.
        let backend2 = MockBackend::default();
        acquire_at(&prefix, &run_dir, LeaseReason::Lan, None, &backend2);
        acquire_at(&prefix, &run_dir, LeaseReason::Lan, None, &backend2);
        acquire_at(&prefix, &run_dir, LeaseReason::Cast, Some(std::process::id()), &backend2);
        let s = release_at(&prefix, &run_dir, LeaseReason::Lan, &backend2);
        assert!(!s.effective, "single LAN release clears LAN, Cast still active");
        assert_eq!(s.active_reasons, vec![LeaseReason::Cast]);
        let s = release_at(&prefix, &run_dir, LeaseReason::Cast, &backend2);
        assert!(s.effective);
        assert!(s.active_reasons.is_empty());
        assert_eq!(backend2.calls(), vec![false, false, false, false, true]);

        let _ = fs::remove_dir_all(prefix.parent().unwrap());
    }

    #[test]
    fn preserves_user_preference_off_and_handles_live_toggle_during_leases() {
        let (prefix, run_dir) = temp_dirs("pref-off");
        let backend = MockBackend::default();

        // User turns Wi-Fi power save off immediately with no active lease.
        let s = set_user_preference_at(&prefix, &run_dir, false, &backend).unwrap();
        assert!(!s.preference);
        assert!(!s.effective);
        assert_eq!(backend.calls(), vec![false]);

        // Cast + LAN run and exit: MUST stay off (never unconditionally restore true).
        acquire_at(&prefix, &run_dir, LeaseReason::Cast, Some(std::process::id()), &backend);
        acquire_at(&prefix, &run_dir, LeaseReason::Lan, None, &backend);
        let s = release_at(&prefix, &run_dir, LeaseReason::Cast, &backend);
        assert!(!s.effective);
        let s = release_at(&prefix, &run_dir, LeaseReason::Lan, &backend);
        assert!(!s.preference);
        assert!(!s.effective);
        assert_eq!(backend.calls(), vec![false, false, false, false, false]);

        // User toggles off -> on while LAN is active: saved as true, effective stays off until LAN exits.
        acquire_at(&prefix, &run_dir, LeaseReason::Lan, None, &backend);
        let s = set_user_preference_at(&prefix, &run_dir, true, &backend).unwrap();
        assert!(s.preference);
        assert!(!s.effective, "must stay off while LAN is active");
        assert!(load(&prefix));
        let s = release_at(&prefix, &run_dir, LeaseReason::Lan, &backend);
        assert!(s.effective, "restores newly saved preference true");

        // User toggles on -> off while Cast is active: saved as false, stays off after Cast exits.
        acquire_at(&prefix, &run_dir, LeaseReason::Cast, Some(std::process::id()), &backend);
        let s = set_user_preference_at(&prefix, &run_dir, false, &backend).unwrap();
        assert!(!s.preference);
        assert!(!s.effective);
        let s = release_at(&prefix, &run_dir, LeaseReason::Cast, &backend);
        assert!(!s.preference);
        assert!(!s.effective);

        let _ = fs::remove_dir_all(prefix.parent().unwrap());
    }

    #[test]
    fn save_failure_does_not_change_effective_state_or_call_backend() {
        let (prefix, run_dir) = temp_dirs("save-fail");
        let backend = MockBackend::default();
        // Make config path a directory so atomic write fails.
        fs::create_dir_all(config_path(&prefix)).unwrap();
        assert!(set_user_preference_at(&prefix, &run_dir, false, &backend).is_err());
        assert!(backend.calls().is_empty());
        assert!(state_at(&prefix, &run_dir).preference);
        let _ = fs::remove_dir_all(prefix.parent().unwrap());
    }

    #[test]
    fn prunes_dead_cast_pid_keeps_pidless_lan_and_recovers_corrupt_file() {
        let (prefix, run_dir) = temp_dirs("prune");
        let backend = MockBackend::default();

        acquire_at_with(&prefix, &run_dir, LeaseReason::Cast, Some(4242), |_| true, &backend);
        acquire_at_with(&prefix, &run_dir, LeaseReason::Lan, None, |_| true, &backend);

        // Dead Cast PID is pruned on refresh, while PID-less LAN keeps power save off.
        let s = refresh_state_at_with(&prefix, &run_dir, |pid| pid != 4242, &backend);
        assert_eq!(s.active_reasons, vec![LeaseReason::Lan]);
        assert!(!s.effective);
        assert_eq!(s.apply, Some(ApplyOutcome::Applied));

        // Corrupt lease file falls back to empty leases -> user preference applies.
        fs::write(leases_path(&run_dir), b"{not-json").unwrap();
        let s = reconcile_at(&prefix, &run_dir, &backend);
        assert!(s.active_reasons.is_empty());
        assert!(s.effective);

        // Dead Cast PID with no LAN restores user preference on refresh.
        acquire_at_with(&prefix, &run_dir, LeaseReason::Cast, Some(9999), |_| true, &backend);
        let s = refresh_state_at_with(&prefix, &run_dir, |_| false, &backend);
        assert!(s.active_reasons.is_empty());
        assert!(s.effective);
        assert_eq!(s.apply, Some(ApplyOutcome::Applied));

        let _ = fs::remove_dir_all(prefix.parent().unwrap());
    }

    #[test]
    fn release_with_lan_probe_guards_against_concurrent_reconnect() {
        let (prefix, run_dir) = temp_dirs("probe");
        let backend = MockBackend::default();

        acquire_at(&prefix, &run_dir, LeaseReason::Cast, Some(std::process::id()), &backend);
        acquire_at(&prefix, &run_dir, LeaseReason::Lan, None, &backend);

        // LAN stopped externally -> idle probe prunes stale LAN lease and restores true.
        let s = release_with_lan_probe_at(&prefix, &run_dir, LeaseReason::Cast, || true, &backend);
        assert!(s.active_reasons.is_empty());
        assert!(s.effective);

        // Concurrent reconnect during probe bumps lan seq -> probe does NOT prune the new lease.
        acquire_at(&prefix, &run_dir, LeaseReason::Cast, Some(std::process::id()), &backend);
        acquire_at(&prefix, &run_dir, LeaseReason::Lan, None, &backend);
        let p2 = prefix.clone();
        let r2 = run_dir.clone();
        let b2 = backend.clone();
        let s = release_with_lan_probe_at(
            &prefix,
            &run_dir,
            LeaseReason::Cast,
            move || {
                // Reconnect bumps sequence while probe is in flight.
                acquire_at(&p2, &r2, LeaseReason::Lan, None, &b2);
                true
            },
            &backend,
        );
        assert_eq!(s.active_reasons, vec![LeaseReason::Lan]);
        assert!(!s.effective);

        // Pending LAN connection (connecting_pid alive) is protected from idle pruning.
        release_at(&prefix, &run_dir, LeaseReason::Lan, &backend);
        acquire_at_with(&prefix, &run_dir, LeaseReason::Cast, Some(std::process::id()), |_| true, &backend);
        acquire_at_with(&prefix, &run_dir, LeaseReason::Lan, Some(5151), |_| true, &backend);
        let probed = Arc::new(Mutex::new(false));
        let probed_c = probed.clone();
        let s = release_with_lan_probe_at_with(
            &prefix,
            &run_dir,
            LeaseReason::Cast,
            |pid| pid == 5151 || pid == std::process::id(),
            move || {
                *probed_c.lock().unwrap() = true;
                true
            },
            &backend,
        );
        assert!(!*probed.lock().unwrap(), "must skip idle probe while LAN is still connecting");
        assert_eq!(s.active_reasons, vec![LeaseReason::Lan]);
        assert!(!s.effective);

        // If connecting_pid died before completing, Cast teardown clears it and may prune idle LAN.
        acquire_at_with(&prefix, &run_dir, LeaseReason::Cast, Some(std::process::id()), |_| true, &backend);
        let s = release_with_lan_probe_at_with(
            &prefix,
            &run_dir,
            LeaseReason::Cast,
            |pid| pid != 5151,
            || true,
            &backend,
        );
        assert!(s.active_reasons.is_empty());
        assert!(s.effective);

        let _ = fs::remove_dir_all(prefix.parent().unwrap());
    }

    #[test]
    fn preference_toggle_serializes_with_lease_release() {
        let (prefix, run_dir) = temp_dirs("pref-race");
        save(&prefix, true).unwrap();
        let noop = MockBackend::default();
        acquire_at(&prefix, &run_dir, LeaseReason::Cast, Some(std::process::id()), &noop);

        struct BlockingBackend {
            calls: Mutex<Vec<bool>>,
            entered_tx: Mutex<Option<std::sync::mpsc::Sender<()>>>,
            prefix: PathBuf,
            saw_stale_pref: Mutex<bool>,
        }
        impl Backend for BlockingBackend {
            fn apply(&self, enabled: bool) -> ApplyOutcome {
                self.calls.lock().unwrap().push(enabled);
                if enabled {
                    if let Some(tx) = self.entered_tx.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    // While release_at holds the lock during hardware apply(true),
                    // set_user_preference_at(false) must wait and not overwrite the file yet.
                    std::thread::sleep(std::time::Duration::from_millis(60));
                    if !load(&self.prefix) {
                        *self.saw_stale_pref.lock().unwrap() = true;
                    }
                }
                ApplyOutcome::Applied
            }
        }

        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let backend = Arc::new(BlockingBackend {
            calls: Mutex::new(Vec::new()),
            entered_tx: Mutex::new(Some(entered_tx)),
            prefix: prefix.clone(),
            saw_stale_pref: Mutex::new(false),
        });

        let p1 = prefix.clone();
        let r1 = run_dir.clone();
        let b1 = backend.clone();
        let release_thread = std::thread::spawn(move || {
            release_at(&p1, &r1, LeaseReason::Cast, b1.as_ref());
        });

        entered_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("release entered backend.apply");
        let p2 = prefix.clone();
        let r2 = run_dir.clone();
        let b2 = backend.clone();
        let toggle_thread = std::thread::spawn(move || {
            set_user_preference_at(&p2, &r2, false, b2.as_ref()).unwrap();
        });

        release_thread.join().unwrap();
        toggle_thread.join().unwrap();

        assert!(
            !*backend.saw_stale_pref.lock().unwrap(),
            "preference changed while release_at held the lock"
        );
        assert!(!load(&prefix));
        assert_eq!(
            backend.calls.lock().unwrap().as_slice(),
            &[true, false],
            "final hardware state must match the saved preference false"
        );
        let _ = fs::remove_dir_all(prefix.parent().unwrap());
    }

    #[test]
    fn conditional_lease_mutation_skips_stale_worker_under_lock() {
        let (prefix, run_dir) = temp_dirs("stale-gen");
        let noop = MockBackend::default();
        let gen = Arc::new(std::sync::atomic::AtomicU64::new(1));

        // Newer connect holds the lock while setting the lease and bumping gen to 2.
        struct HoldBackend {
            entered_tx: Mutex<Option<std::sync::mpsc::Sender<()>>>,
            gen: Arc<std::sync::atomic::AtomicU64>,
            calls: Mutex<Vec<bool>>,
        }
        impl Backend for HoldBackend {
            fn apply(&self, enabled: bool) -> ApplyOutcome {
                self.calls.lock().unwrap().push(enabled);
                if let Some(tx) = self.entered_tx.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                std::thread::sleep(std::time::Duration::from_millis(60));
                self.gen.store(2, std::sync::atomic::Ordering::Release);
                ApplyOutcome::Applied
            }
        }

        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let hold = Arc::new(HoldBackend {
            entered_tx: Mutex::new(Some(entered_tx)),
            gen: gen.clone(),
            calls: Mutex::new(Vec::new()),
        });

        let p1 = prefix.clone();
        let r1 = run_dir.clone();
        let h1 = hold.clone();
        let newer = std::thread::spawn(move || {
            acquire_at(&p1, &r1, LeaseReason::Lan, None, h1.as_ref());
        });

        entered_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("newer acquire holds lock");

        // Stale release worker with expected gen=1 waits on flock, then sees gen=2 and skips.
        let p2 = prefix.clone();
        let r2 = run_dir.clone();
        let g2 = gen.clone();
        let n2 = noop.clone();
        let stale = std::thread::spawn(move || {
            release_if_at(
                &p2,
                &r2,
                LeaseReason::Lan,
                || g2.load(std::sync::atomic::Ordering::Acquire) == 1,
                &n2,
            )
        });

        newer.join().unwrap();
        assert_eq!(stale.join().unwrap(), None, "stale release must be skipped under lock");
        assert!(noop.calls().is_empty(), "stale worker must not invoke hardware apply");
        let st = state_at(&prefix, &run_dir);
        assert!(st.lan_active(), "newer LAN lease must remain intact");
        assert!(!st.effective);

        // Same guard protects acquire_if_at against overwriting a newer disconnect.
        let res = acquire_if_at(
            &prefix,
            &run_dir,
            LeaseReason::Cast,
            Some(std::process::id()),
            || gen.load(std::sync::atomic::Ordering::Acquire) == 1,
            &noop,
        );
        assert_eq!(res, None);
        assert!(!state_at(&prefix, &run_dir).cast_active());
        assert!(noop.calls().is_empty());

        let _ = fs::remove_dir_all(prefix.parent().unwrap());
    }

    #[test]
    fn unsupported_driver_and_concurrent_threads_are_safe() {
        let (prefix, run_dir) = temp_dirs("conc");
        let backend = MockBackend::default();
        backend.set_outcome(ApplyOutcome::Unsupported);

        let s = acquire_at(&prefix, &run_dir, LeaseReason::Cast, Some(std::process::id()), &backend);
        assert_eq!(s.apply, Some(ApplyOutcome::Unsupported));
        assert!(s.cast_active());
        let s = release_at(&prefix, &run_dir, LeaseReason::Cast, &backend);
        assert_eq!(s.apply, Some(ApplyOutcome::Unsupported));
        assert!(!s.cast_active());

        let mut handles = Vec::new();
        for i in 0..8 {
            let p = prefix.clone();
            let r = run_dir.clone();
            let b = backend.clone();
            handles.push(std::thread::spawn(move || {
                let reason = if i % 2 == 0 {
                    LeaseReason::Cast
                } else {
                    LeaseReason::Lan
                };
                for _ in 0..20 {
                    acquire_at(&p, &r, reason, Some(std::process::id()), &b);
                    release_at(&p, &r, reason, &b);
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let final_state = state_at(&prefix, &run_dir);
        assert!(final_state.active_reasons.is_empty());
        assert!(final_state.effective);
        let _ = fs::remove_dir_all(prefix.parent().unwrap());
    }
}
