//! Offline manual date & time calendar math, persistence, boot restore, and
//! Linux clock / RTC / `systemd-timesyncd` control shared by `gizlet-launcher`
//! and `gizlet-cli`.

use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Lowest year selectable in the manual clock editor (matches RK808/RK817 and PCF8563 RTCs).
pub const MIN_YEAR: i32 = 2000;
/// Highest year selectable in the manual clock editor.
pub const MAX_YEAR: i32 = 2099;
/// Starting year shown in the editor when the current kernel clock is outside `MIN_YEAR..=MAX_YEAR`
/// (for example `1970-01-01` after losing battery power on a device without an RTC cell).
pub const DEFAULT_FALLBACK_YEAR: i32 = 2026;

/// `2000-01-01T00:00:00Z`
pub const MIN_UNIX_EPOCH: i64 = 946_684_800;
/// `2100-01-01T00:00:00Z` (exclusive upper bound)
pub const MAX_UNIX_EPOCH: i64 = 4_102_444_800;

/// Per-boot stamp in `/run` (tmpfs) ensuring offline clock restore runs at most once per boot
/// and never overwrites runtime adjustments when the Launcher restarts after an app exits.
pub const CLOCK_RESTORED_STAMP: &str = "/run/gizlet-clock.restored";

const WEEKDAYS_EN: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const WEEKDAYS_ZH: [&str; 7] = ["一", "二", "三", "四", "五", "六", "日"];
const MONTHS_EN: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

fn default_true() -> bool {
    true
}

/// Persisted device clock preferences under `<prefix>/device/settings/clock.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClockConfig {
    /// Whether automatic network time sync (`systemd-timesyncd`) is enabled.
    /// Defaults to `true` when absent so fresh cards keep existing NTP behavior.
    #[serde(default = "default_true")]
    pub auto_sync: bool,
    /// Last manually applied or cleanly saved Unix timestamp (UTC seconds),
    /// restored on boot when the hardware clock is absent, lost power, or was
    /// overridden by systemd's built-in epoch or early NTP.
    #[serde(default)]
    pub saved_epoch: Option<i64>,
    /// True when a hardware RTC was confirmed synchronized to `saved_epoch`
    /// so boot restore can trust an advancing RTC over systemd's built-in epoch.
    #[serde(default)]
    pub rtc_synced: bool,
}

impl Default for ClockConfig {
    fn default() -> Self {
        Self { auto_sync: true, saved_epoch: None, rtc_synced: false }
    }
}

/// Editable fields in the manual date & time UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Year,
    Month,
    Day,
    Hour,
    Minute,
}

impl Field {
    pub const ALL: [Field; 5] = [Field::Year, Field::Month, Field::Day, Field::Hour, Field::Minute];

    /// Coarse step used by `L` / `R` shoulder buttons.
    pub const fn fast_step(self) -> i32 {
        match self {
            Field::Year => 10,
            Field::Month => 3,
            Field::Day => 5,
            Field::Hour => 6,
            Field::Minute => 10,
        }
    }

    pub const fn next(self) -> Option<Field> {
        match self {
            Field::Year => Some(Field::Month),
            Field::Month => Some(Field::Day),
            Field::Day => Some(Field::Hour),
            Field::Hour => Some(Field::Minute),
            Field::Minute => None,
        }
    }
}

/// Gregorian leap year check.
pub const fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

/// Number of days in `month` (`1..=12`, clamped defensively) for `year`.
pub const fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        m if m < 1 => 31,
        _ => 31,
    }
}

/// Days since `1970-01-01` using Howard Hinnant's civil-from-date formula.
fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let y = i64::from(year) - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400; // [0, 399]
    let m = i64::from(month);
    let d = i64::from(day);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146_097 + doe - 719_468
}

/// Weekday index (`0 = Monday .. 6 = Sunday`) for a valid Gregorian date.
pub fn weekday(year: i32, month: u32, day: u32) -> u32 {
    let clamped_month = month.clamp(1, 12);
    let clamped_day = day.clamp(1, days_in_month(year, clamped_month));
    // 1970-01-01 was Thursday (index 3 when Monday = 0).
    (days_from_civil(year, clamped_month, clamped_day) + 3).rem_euclid(7) as u32
}

/// A local wall-clock date and time down to the minute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalDateTime {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
}

impl LocalDateTime {
    /// Clamps every field into a valid calendar date and clock time inside `MIN_YEAR..=MAX_YEAR`.
    pub const fn clamped(self) -> Self {
        let year = if self.year < MIN_YEAR {
            MIN_YEAR
        } else if self.year > MAX_YEAR {
            MAX_YEAR
        } else {
            self.year
        };
        let month = if self.month < 1 {
            1
        } else if self.month > 12 {
            12
        } else {
            self.month
        };
        let max_day = days_in_month(year, month);
        let day = if self.day < 1 {
            1
        } else if self.day > max_day {
            max_day
        } else {
            self.day
        };
        let hour = if self.hour > 23 { 23 } else { self.hour };
        let minute = if self.minute > 59 { 59 } else { self.minute };
        Self { year, month, day, hour, minute }
    }

    /// Initializes the editor from the current clock, defaulting to `DEFAULT_FALLBACK_YEAR`
    /// when the system year falls outside `MIN_YEAR..=MAX_YEAR`.
    pub const fn from_clock(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> Self {
        let initial_year = if year < MIN_YEAR || year > MAX_YEAR {
            DEFAULT_FALLBACK_YEAR
        } else {
            year
        };
        Self { year: initial_year, month, day, hour, minute }.clamped()
    }

    /// Adjusts `field` by `delta`.
    /// - `Year` clamps to `MIN_YEAR..=MAX_YEAR`.
    /// - `Month`, `Day`, `Hour`, and `Minute` wrap around cleanly.
    /// - Changing `Year` or `Month` clamps `Day` to the new month's maximum day count
    ///   (e.g. `2024-02-29` → `2025-02-28`, `2026-01-31` → `2026-02-28`).
    pub fn step(self, field: Field, delta: i32) -> Self {
        let mut next = self.clamped();
        match field {
            Field::Year => {
                next.year = next.year.saturating_add(delta).clamp(MIN_YEAR, MAX_YEAR);
                next.day = next.day.min(days_in_month(next.year, next.month));
            }
            Field::Month => {
                let idx = (next.month as i32 - 1 + delta).rem_euclid(12);
                next.month = idx as u32 + 1;
                next.day = next.day.min(days_in_month(next.year, next.month));
            }
            Field::Day => {
                let max_day = days_in_month(next.year, next.month) as i32;
                let idx = (next.day as i32 - 1 + delta).rem_euclid(max_day);
                next.day = idx as u32 + 1;
            }
            Field::Hour => {
                next.hour = (next.hour as i32 + delta).rem_euclid(24) as u32;
            }
            Field::Minute => {
                next.minute = (next.minute as i32 + delta).rem_euclid(60) as u32;
            }
        }
        next
    }

    pub fn weekday(self) -> u32 {
        weekday(self.year, self.month, self.day)
    }

    pub fn format_date(self, chinese: bool) -> String {
        let dt = self.clamped();
        let wd = dt.weekday().min(6) as usize;
        if chinese {
            format!("{}年{}月{}日 星期{}", dt.year, dt.month, dt.day, WEEKDAYS_ZH[wd])
        } else {
            let month = MONTHS_EN[(dt.month - 1) as usize];
            format!("{}, {} {}, {}", WEEKDAYS_EN[wd], month, dt.day, dt.year)
        }
    }

    pub fn format_time(self, h24: bool) -> String {
        let dt = self.clamped();
        if h24 {
            format!("{:02}:{:02}", dt.hour, dt.minute)
        } else {
            let h = match dt.hour % 12 {
                0 => 12,
                h => h,
            };
            format!("{}:{:02} {}", h, dt.minute, if dt.hour < 12 { "AM" } else { "PM" })
        }
    }

    pub fn format_hour(self, h24: bool) -> String {
        let dt = self.clamped();
        if h24 {
            format!("{:02}", dt.hour)
        } else {
            let h = match dt.hour % 12 {
                0 => 12,
                h => h,
            };
            format!("{} {}", h, if dt.hour < 12 { "AM" } else { "PM" })
        }
    }

    /// Converts this local date & time (seconds = 0) to Unix epoch seconds (UTC)
    /// using the active system time zone.
    #[cfg(unix)]
    pub fn to_unix_seconds(self) -> Result<i64, String> {
        extern "C" {
            fn tzset();
        }
        let dt = self.clamped();
        unsafe { tzset() };
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        tm.tm_year = dt.year - 1900;
        tm.tm_mon = dt.month as libc::c_int - 1;
        tm.tm_mday = dt.day as libc::c_int;
        tm.tm_hour = dt.hour as libc::c_int;
        tm.tm_min = dt.minute as libc::c_int;
        tm.tm_sec = 0;
        tm.tm_isdst = -1;
        // Clear errno before mktime so a -1 return can be checked unambiguously.
        #[cfg(target_os = "linux")]
        unsafe {
            *libc::__errno_location() = 0;
        }
        #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
        unsafe {
            *libc::__error() = 0;
        }
        let t = unsafe { libc::mktime(&mut tm) };
        if t == -1 {
            let err = io::Error::last_os_error();
            if err.raw_os_error().unwrap_or(0) != 0 {
                return Err(format!("invalid local date/time: {err}"));
            }
        }
        let epoch = t as i64;
        if !(MIN_UNIX_EPOCH..MAX_UNIX_EPOCH).contains(&epoch) {
            return Err(format!("timestamp out of supported range: {epoch}"));
        }
        Ok(epoch)
    }

    #[cfg(not(unix))]
    pub fn to_unix_seconds(self) -> Result<i64, String> {
        let dt = self.clamped();
        let days = days_from_civil(dt.year, dt.month, dt.day);
        let epoch = days * 86_400 + i64::from(dt.hour) * 3_600 + i64::from(dt.minute) * 60;
        if !(MIN_UNIX_EPOCH..MAX_UNIX_EPOCH).contains(&epoch) {
            return Err(format!("timestamp out of supported range: {epoch}"));
        }
        Ok(epoch)
    }
}

pub fn clock_config_path(prefix: &Path) -> PathBuf {
    prefix.join("device/settings/clock.json")
}

/// Marker checked by `systemd-timesyncd.service.d/gizlet.conf` via
/// `ConditionPathExists=!/var/lib/gizlet/device/settings/time-manual` so NTP
/// cannot start before userspace boot restoration when manual mode is persisted.
pub fn manual_marker_path(prefix: &Path) -> PathBuf {
    prefix.join("device/settings/time-manual")
}

fn sync_manual_marker(prefix: &Path, auto_sync: bool) -> io::Result<()> {
    let marker = manual_marker_path(prefix);
    if auto_sync {
        match fs::remove_file(&marker) {
            Ok(()) => crate::sync_parent_dir(&marker),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    } else {
        crate::write_atomic(&marker, b"1\n")
    }
}

/// Per-boot stamp path: `/run/gizlet-clock.restored` on real Gizlet OS (`/data`),
/// and `<prefix>/device/settings/.clock.restored` for isolated `GIZLET_PREFIX` test runs.
pub fn clock_stamp_path(prefix: &Path) -> PathBuf {
    if cfg!(feature = "gizlet-os") && crate::storage_v2::is_system_data_root(prefix) {
        PathBuf::from(CLOCK_RESTORED_STAMP)
    } else {
        prefix.join("device/settings/.clock.restored")
    }
}

pub fn load_config(prefix: &Path) -> ClockConfig {
    let Ok(bytes) = fs::read(clock_config_path(prefix)) else {
        return ClockConfig::default();
    };
    let mut cfg: ClockConfig = serde_json::from_slice(&bytes).unwrap_or_default();
    if cfg.saved_epoch.is_some_and(|e| !(MIN_UNIX_EPOCH..MAX_UNIX_EPOCH).contains(&e)) {
        cfg.saved_epoch = None;
    }
    cfg
}

pub fn save_config(prefix: &Path, config: &ClockConfig) -> io::Result<()> {
    let path = clock_config_path(prefix);
    let mut clean = config.clone();
    if clean.saved_epoch.is_some_and(|e| !(MIN_UNIX_EPOCH..MAX_UNIX_EPOCH).contains(&e)) {
        clean.saved_epoch = None;
    }
    let bytes = serde_json::to_vec_pretty(&clean)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    crate::write_atomic(&path, &bytes)?;
    sync_manual_marker(prefix, clean.auto_sync)
}

pub fn mark_restored(stamp: &Path) {
    if stamp.exists() {
        return;
    }
    if let Some(dir) = stamp.parent() {
        if !dir.as_os_str().is_empty() && !dir.is_dir() {
            let _ = fs::create_dir_all(dir);
        }
    }
    let _ = fs::write(stamp, b"1\n");
}

pub fn current_unix_epoch() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn is_valid_epoch(epoch: i64) -> bool {
    (MIN_UNIX_EPOCH..MAX_UNIX_EPOCH).contains(&epoch)
}

/// Persists the current kernel wall time when the device is in manual clock mode
/// so devices without a battery-backed RTC preserve elapsed time across clean reboots.
pub fn save_current_if_manual(prefix: &Path) {
    let path = clock_config_path(prefix);
    if !path.is_file() {
        return;
    }
    let mut cfg = load_config(prefix);
    if cfg.auto_sync {
        return;
    }
    let now = current_unix_epoch();
    if !is_valid_epoch(now) {
        return;
    }
    cfg.saved_epoch = Some(now);
    if let Err(err) = save_config(prefix, &cfg) {
        eprintln!("gizlet: cannot save manual clock timestamp: {err}");
    }
}

/// Starts or stops `systemd-timesyncd.service` on Linux when running as root.
/// Stopping treats a missing/unloaded unit as success so manual clock mode works
/// even in stripped environments.
#[cfg(target_os = "linux")]
pub fn set_timesyncd_active(on: bool) -> Result<(), String> {
    if unsafe { libc::geteuid() } != 0 {
        return Ok(());
    }
    let action = if on { "start" } else { "stop" };
    let mut cmd = std::process::Command::new("systemctl");
    cmd.args([action, "systemd-timesyncd.service"]);
    crate::process::isolate_fds(&mut cmd);
    match cmd.output() {
        Ok(out) if out.status.success() => Ok(()),
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let msg = stderr.trim();
            if !on
                && (out.status.code() == Some(5)
                    || msg.contains("not loaded")
                    || msg.contains("does not exist"))
            {
                Ok(())
            } else if msg.is_empty() {
                Err(format!("systemctl {action} systemd-timesyncd.service failed ({})", out.status))
            } else {
                Err(msg.to_string())
            }
        }
        Err(err) if !on && err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!("cannot run systemctl {action} systemd-timesyncd.service: {err}")),
    }
}

#[cfg(not(target_os = "linux"))]
pub fn set_timesyncd_active(_on: bool) -> Result<(), String> {
    Ok(())
}

/// Mirrors Linux's `struct rtc_time` (`<linux/rtc.h>`).
#[cfg(target_os = "linux")]
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RtcTime {
    tm_sec: libc::c_int,
    tm_min: libc::c_int,
    tm_hour: libc::c_int,
    tm_mday: libc::c_int,
    tm_mon: libc::c_int,
    tm_year: libc::c_int,
    tm_wday: libc::c_int,
    tm_yday: libc::c_int,
    tm_isdst: libc::c_int,
}

/// `_IOR('p', 0x09, struct rtc_time)` on Linux (36-byte payload).
#[cfg(target_os = "linux")]
const RTC_RD_TIME: u64 = 0x8024_7009;
/// `_IOW('p', 0x0a, struct rtc_time)` on Linux (36-byte payload).
#[cfg(target_os = "linux")]
const RTC_SET_TIME: u64 = 0x4024_700a;

#[cfg(target_os = "linux")]
fn rtc_device_path() -> Option<&'static Path> {
    ["/dev/rtc0", "/dev/rtc"]
        .into_iter()
        .map(Path::new)
        .find(|path| path.exists())
}

/// Converts a UTC `RtcTime` into Unix epoch seconds without depending on local timezone.
#[cfg(target_os = "linux")]
fn rtc_time_to_epoch(rtc: &RtcTime) -> Option<i64> {
    let year = rtc.tm_year.checked_add(1900)?;
    if !(MIN_YEAR..=MAX_YEAR).contains(&year) {
        return None;
    }
    let month = u32::try_from(rtc.tm_mon.checked_add(1)?).ok()?;
    let day = u32::try_from(rtc.tm_mday).ok()?;
    let hour = u32::try_from(rtc.tm_hour).ok()?;
    let minute = u32::try_from(rtc.tm_min).ok()?;
    let second = u32::try_from(rtc.tm_sec).ok()?;
    if !(1..=12).contains(&month)
        || !(1..=days_in_month(year, month)).contains(&day)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    let epoch = days_from_civil(year, month, day) * 86_400
        + i64::from(hour) * 3_600
        + i64::from(minute) * 60
        + i64::from(second);
    is_valid_epoch(epoch).then_some(epoch)
}

/// Reads the current hardware RTC time (UTC) as Unix epoch seconds, if present and valid.
#[cfg(target_os = "linux")]
pub fn read_rtc_utc() -> Option<i64> {
    use std::os::unix::io::AsRawFd;

    let rtc_path = rtc_device_path()?;
    let file = fs::File::open(rtc_path).ok()?;
    let mut rtc = RtcTime::default();
    let rc = unsafe { libc::ioctl(file.as_raw_fd(), RTC_RD_TIME as libc::Ioctl, &mut rtc) };
    if rc < 0 {
        return None;
    }
    rtc_time_to_epoch(&rtc)
}

#[cfg(not(target_os = "linux"))]
pub fn read_rtc_utc() -> Option<i64> {
    None
}

/// Writes `epoch_secs` (UTC) to the first available hardware RTC (`/dev/rtc0` or `/dev/rtc`).
/// Returns `Ok(true)` if written, `Ok(false)` if no RTC device node exists, or `Err` if the
/// device exists but `RTC_SET_TIME` failed.
#[cfg(target_os = "linux")]
fn sync_rtc_utc(epoch_secs: i64) -> Result<bool, String> {
    use std::os::unix::io::AsRawFd;

    let Some(rtc_path) = rtc_device_path() else {
        return Ok(false);
    };
    let time_t = epoch_secs as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::gmtime_r(&time_t, &mut tm) }.is_null() {
        return Err("gmtime_r failed for RTC timestamp".into());
    }
    let rtc = RtcTime {
        tm_sec: tm.tm_sec,
        tm_min: tm.tm_min,
        tm_hour: tm.tm_hour,
        tm_mday: tm.tm_mday,
        tm_mon: tm.tm_mon,
        tm_year: tm.tm_year,
        tm_wday: tm.tm_wday,
        tm_yday: tm.tm_yday,
        tm_isdst: 0,
    };
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(rtc_path)
        .map_err(|e| format!("open {}: {e}", rtc_path.display()))?;
    let rc = unsafe { libc::ioctl(file.as_raw_fd(), RTC_SET_TIME as libc::Ioctl, &rtc) };
    if rc < 0 {
        return Err(format!("RTC_SET_TIME {}: {}", rtc_path.display(), io::Error::last_os_error()));
    }
    Ok(true)
}

/// Sets `CLOCK_REALTIME` without writing the hardware RTC (used when the RTC
/// already holds an advancing valid time that disagrees with `CLOCK_REALTIME`).
#[cfg(target_os = "linux")]
fn set_kernel_clock_only(epoch_secs: i64) -> Result<(), String> {
    if !is_valid_epoch(epoch_secs) {
        return Err(format!("timestamp out of supported range: {epoch_secs}"));
    }
    if unsafe { libc::geteuid() } != 0 {
        return Err("setting the system clock requires root".into());
    }
    let ts = libc::timespec { tv_sec: epoch_secs as libc::time_t, tv_nsec: 0 };
    let rc = unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &ts) };
    if rc < 0 {
        return Err(format!("clock_settime failed: {}", io::Error::last_os_error()));
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn set_kernel_clock_only(_epoch_secs: i64) -> Result<(), String> {
    Err("setting the system clock is only supported on Linux".into())
}

/// Applies `epoch_secs` (UTC) to the Linux kernel wall clock (`CLOCK_REALTIME`) and
/// best-effort writes `/dev/rtc0` (or `/dev/rtc`) in UTC. Returns `Ok(rtc_synced)`.
#[cfg(target_os = "linux")]
pub fn apply_system_time(epoch_secs: i64) -> Result<bool, String> {
    set_kernel_clock_only(epoch_secs)?;
    match sync_rtc_utc(epoch_secs) {
        Ok(synced) => Ok(synced),
        Err(err) => {
            eprintln!("gizlet: system clock set, but RTC update failed: {err}");
            Ok(false)
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub fn apply_system_time(_epoch_secs: i64) -> Result<bool, String> {
    Err("setting the system clock is only supported on Linux".into())
}

/// Maximum drift between kernel clock and a valid advancing RTC before boot restore
/// resets `CLOCK_REALTIME` back to the RTC (catches systemd built-in epoch bumps and
/// early NTP jumps on older OTA-only images).
const MAX_RTC_DRIFT_SECS: i64 = 60;

/// Once per boot: if manual clock mode is persisted (`auto_sync == false`), stops
/// `systemd-timesyncd`, ensures `time-manual` exists, and restores the saved manual
/// clock (or a valid advancing RTC when `rtc_synced` is true) so systemd's built-in
/// epoch or early NTP cannot override the user's chosen date.
pub fn restore_once(prefix: &Path) {
    let stamp = clock_stamp_path(prefix);
    restore_once_with(
        prefix,
        &stamp,
        current_unix_epoch,
        read_rtc_utc,
        set_timesyncd_active,
        set_kernel_clock_only,
        apply_system_time,
    );
}

fn restore_once_with(
    prefix: &Path,
    stamp: &Path,
    now_epoch: impl FnOnce() -> i64,
    rtc_epoch: impl FnOnce() -> Option<i64>,
    set_ntp: impl FnOnce(bool) -> Result<(), String>,
    set_kernel_only: impl FnOnce(i64) -> Result<(), String>,
    apply_time: impl FnOnce(i64) -> Result<bool, String>,
) {
    if stamp.exists() {
        return;
    }
    let cfg = load_config(prefix);
    if cfg.auto_sync {
        let _ = sync_manual_marker(prefix, true);
        mark_restored(stamp);
        return;
    }
    let _ = sync_manual_marker(prefix, false);
    if let Err(err) = set_ntp(false) {
        eprintln!("gizlet: cannot stop systemd-timesyncd for manual clock mode: {err}");
    }
    if let Some(saved) = cfg.saved_epoch.filter(|&e| is_valid_epoch(e)) {
        if cfg.rtc_synced {
            if let Some(rtc) = rtc_epoch().filter(|&e| is_valid_epoch(e) && e >= saved) {
                if (now_epoch() - rtc).abs() > MAX_RTC_DRIFT_SECS {
                    if let Err(err) = set_kernel_only(rtc) {
                        eprintln!("gizlet: cannot align kernel clock with RTC: {err}");
                    }
                }
                mark_restored(stamp);
                return;
            }
        }
        // Without a verified advancing RTC >= saved_epoch, always restore saved_epoch
        // even when CLOCK_REALTIME looks newer (e.g. systemd's built-in epoch or early NTP).
        match apply_time(saved) {
            Ok(rtc_synced) => {
                if rtc_synced != cfg.rtc_synced {
                    let updated = ClockConfig {
                        auto_sync: false,
                        saved_epoch: Some(saved),
                        rtc_synced,
                    };
                    if let Err(err) = save_config(prefix, &updated) {
                        eprintln!("gizlet: cannot persist RTC sync state: {err}");
                    }
                }
            }
            Err(err) => {
                eprintln!("gizlet: cannot restore saved manual clock timestamp: {err}");
            }
        }
    }
    mark_restored(stamp);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn temp_prefix(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "gizlet-manual-time-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn leap_year_and_month_day_rules() {
        assert!(is_leap_year(2000));
        assert!(is_leap_year(2024));
        assert!(!is_leap_year(2025));
        assert!(!is_leap_year(2026));
        assert!(!is_leap_year(2100));
        assert!(!is_leap_year(1900));

        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(2025, 2), 28);
        assert_eq!(days_in_month(2026, 4), 30);
        assert_eq!(days_in_month(2026, 1), 31);
        assert_eq!(days_in_month(2026, 12), 31);
    }

    #[test]
    fn stepping_clamps_short_months_and_leap_days_and_wraps_fields() {
        let leap = LocalDateTime { year: 2024, month: 2, day: 29, hour: 23, minute: 59 };
        assert_eq!(leap.step(Field::Year, 1), LocalDateTime { year: 2025, month: 2, day: 28, hour: 23, minute: 59 });
        assert_eq!(leap.step(Field::Year, -100).year, MIN_YEAR);
        assert_eq!(leap.step(Field::Year, 200).year, MAX_YEAR);

        let jan31 = LocalDateTime { year: 2026, month: 1, day: 31, hour: 0, minute: 0 };
        assert_eq!(jan31.step(Field::Month, 1).day, 28);
        assert_eq!(jan31.step(Field::Month, 3).day, 30);
        assert_eq!(jan31.step(Field::Month, -1), LocalDateTime { year: 2026, month: 12, day: 31, hour: 0, minute: 0 });

        let feb29_wrap = LocalDateTime { year: 2024, month: 2, day: 29, hour: 0, minute: 0 };
        assert_eq!(feb29_wrap.step(Field::Day, 1).day, 1);
        assert_eq!(feb29_wrap.step(Field::Day, -29).day, 29);
        assert_eq!(LocalDateTime { year: 2024, month: 2, day: 1, hour: 0, minute: 0 }.step(Field::Day, -1).day, 29);

        assert_eq!(leap.step(Field::Hour, 1).hour, 0);
        assert_eq!(LocalDateTime { year: 2026, month: 1, day: 1, hour: 0, minute: 0 }.step(Field::Hour, -1).hour, 23);
        assert_eq!(leap.step(Field::Minute, 1).minute, 0);
        assert_eq!(LocalDateTime { year: 2026, month: 1, day: 1, hour: 0, minute: 0 }.step(Field::Minute, -1).minute, 59);
    }

    #[test]
    fn from_clock_replaces_out_of_range_year_with_fallback() {
        let dt = LocalDateTime::from_clock(1970, 1, 1, 8, 30);
        assert_eq!(dt, LocalDateTime { year: DEFAULT_FALLBACK_YEAR, month: 1, day: 1, hour: 8, minute: 30 });
        let dt2 = LocalDateTime::from_clock(2024, 2, 29, 12, 0);
        assert_eq!(dt2, LocalDateTime { year: 2024, month: 2, day: 29, hour: 12, minute: 0 });
    }

    #[test]
    fn weekday_and_formatting_match_24h_and_12h_modes() {
        // 2026-12-24 is Thursday (index 3 with Monday = 0).
        let dt = LocalDateTime { year: 2026, month: 12, day: 24, hour: 19, minute: 5 };
        assert_eq!(dt.weekday(), 3);
        assert_eq!(dt.format_date(true), "2026年12月24日 星期四");
        assert_eq!(dt.format_date(false), "Thu, Dec 24, 2026");
        assert_eq!(dt.format_time(true), "19:05");
        assert_eq!(dt.format_time(false), "7:05 PM");
        assert_eq!(dt.format_hour(true), "19");
        assert_eq!(dt.format_hour(false), "7 PM");

        let midnight = LocalDateTime { year: 2026, month: 1, day: 1, hour: 0, minute: 0 };
        assert_eq!(midnight.format_hour(true), "00");
        assert_eq!(midnight.format_hour(false), "12 AM");
        let noon = LocalDateTime { year: 2026, month: 1, day: 1, hour: 12, minute: 0 };
        assert_eq!(noon.format_hour(false), "12 PM");
    }

    #[test]
    fn config_round_trip_defaults_and_corruption_handling() {
        let prefix = temp_prefix("cfg");
        assert_eq!(load_config(&prefix), ClockConfig { auto_sync: true, saved_epoch: None, rtc_synced: false });

        let cfg = ClockConfig { auto_sync: false, saved_epoch: Some(1_798_092_000), rtc_synced: true };
        save_config(&prefix, &cfg).unwrap();
        assert_eq!(load_config(&prefix), cfg);
        assert!(manual_marker_path(&prefix).is_file(), "manual mode creates time-manual marker");

        save_config(&prefix, &ClockConfig { auto_sync: true, saved_epoch: None, rtc_synced: false }).unwrap();
        assert!(!manual_marker_path(&prefix).exists(), "auto mode removes time-manual marker");

        fs::write(clock_config_path(&prefix), b"{not valid json").unwrap();
        assert_eq!(load_config(&prefix), ClockConfig::default());

        let bad_epoch = ClockConfig { auto_sync: false, saved_epoch: Some(42), rtc_synced: false };
        save_config(&prefix, &bad_epoch).unwrap();
        assert_eq!(load_config(&prefix), ClockConfig { auto_sync: false, saved_epoch: None, rtc_synced: false });
        assert!(manual_marker_path(&prefix).is_file());

        // save_current_if_manual updates saved_epoch only when auto_sync is false.
        let before = current_unix_epoch();
        save_current_if_manual(&prefix);
        let updated = load_config(&prefix);
        assert!(!updated.auto_sync);
        if is_valid_epoch(before) {
            assert!(updated.saved_epoch.is_some_and(|e| e >= before));
        }

        save_config(&prefix, &ClockConfig { auto_sync: true, saved_epoch: None, rtc_synced: false }).unwrap();
        save_current_if_manual(&prefix);
        assert_eq!(load_config(&prefix), ClockConfig { auto_sync: true, saved_epoch: None, rtc_synced: false });

        let _ = fs::remove_dir_all(prefix);
    }

    #[test]
    fn restore_once_is_idempotent_and_handles_built_in_epoch_and_rtc() {
        let prefix = temp_prefix("restore");
        let stamp = prefix.join("device/settings/.clock.restored");
        let saved = 1_651_363_200; // 2022-05-01T00:00:00Z (older than typical systemd built-in epoch)
        let built_in_epoch = 1_798_092_000; // 2026-12-24
        save_config(&prefix, &ClockConfig { auto_sync: false, saved_epoch: Some(saved), rtc_synced: false }).unwrap();

        let ntp_calls = Cell::new(0);
        let apply_calls = Cell::new(None);
        // RTC-less device where systemd bumped CLOCK_REALTIME ahead of saved_epoch:
        // must still restore saved_epoch and backfill time-manual marker.
        fs::remove_file(manual_marker_path(&prefix)).unwrap();
        restore_once_with(
            &prefix,
            &stamp,
            || built_in_epoch,
            || None,
            |on| {
                assert!(!on);
                ntp_calls.set(ntp_calls.get() + 1);
                Ok(())
            },
            |_| panic!("should use apply_time when rtc_synced is false"),
            |epoch| {
                apply_calls.set(Some(epoch));
                Ok(false)
            },
        );
        assert_eq!(ntp_calls.get(), 1);
        assert_eq!(apply_calls.get(), Some(saved));
        assert!(manual_marker_path(&prefix).is_file(), "restore_once backfills missing time-manual marker");
        assert!(stamp.exists());

        // Second call in the same boot must be a no-op.
        restore_once_with(
            &prefix,
            &stamp,
            || saved - 7200,
            || None,
            |_| panic!("must not run twice in the same boot"),
            |_| panic!("must not run twice in the same boot"),
            |_| panic!("must not run twice in the same boot"),
        );

        // RTC-backed device where RTC advanced past saved_epoch and kernel clock matches RTC: keep it.
        fs::remove_file(&stamp).unwrap();
        save_config(&prefix, &ClockConfig { auto_sync: false, saved_epoch: Some(saved), rtc_synced: true }).unwrap();
        restore_once_with(
            &prefix,
            &stamp,
            || saved + 605,
            || Some(saved + 600),
            |on| {
                assert!(!on);
                Ok(())
            },
            |_| panic!("matching advancing RTC must not reset clock"),
            |_| panic!("matching advancing RTC must not overwrite clock"),
        );

        // RTC-backed device where systemd/early NTP jumped CLOCK_REALTIME far ahead of the valid RTC:
        // realign kernel clock back to the advancing RTC without overwriting it.
        fs::remove_file(&stamp).unwrap();
        let aligned = Cell::new(None);
        restore_once_with(
            &prefix,
            &stamp,
            || built_in_epoch,
            || Some(saved + 600),
            |on| {
                assert!(!on);
                Ok(())
            },
            |epoch| {
                aligned.set(Some(epoch));
                Ok(())
            },
            |_| panic!("must preserve advancing RTC instead of rolling back to saved_epoch"),
        );
        assert_eq!(aligned.get(), Some(saved + 600));

        // RTC-backed device whose battery died and reset RTC behind saved_epoch: restore saved_epoch.
        fs::remove_file(&stamp).unwrap();
        let restored_saved = Cell::new(None);
        restore_once_with(
            &prefix,
            &stamp,
            || built_in_epoch,
            || Some(MIN_UNIX_EPOCH + 10),
            |on| {
                assert!(!on);
                Ok(())
            },
            |_| panic!("reset RTC must not be trusted"),
            |epoch| {
                restored_saved.set(Some(epoch));
                Ok(true)
            },
        );
        assert_eq!(restored_saved.get(), Some(saved));

        // Default auto_sync=true leaves NTP and clock untouched.
        fs::remove_file(&stamp).unwrap();
        save_config(&prefix, &ClockConfig { auto_sync: true, saved_epoch: None, rtc_synced: false }).unwrap();
        restore_once_with(
            &prefix,
            &stamp,
            || 100,
            || None,
            |_| panic!("auto_sync=true must not touch NTP"),
            |_| panic!("auto_sync=true must not touch clock"),
            |_| panic!("auto_sync=true must not touch clock"),
        );
        assert!(stamp.exists());

        // Consecutive boots: if boot 1 had rtc_synced=false and apply_time succeeded with Ok(true),
        // persist rtc_synced=true so boot 2 trusts the advancing hardware RTC.
        fs::remove_file(&stamp).unwrap();
        save_config(&prefix, &ClockConfig { auto_sync: false, saved_epoch: Some(saved), rtc_synced: false }).unwrap();
        restore_once_with(
            &prefix,
            &stamp,
            || built_in_epoch,
            || None,
            |on| {
                assert!(!on);
                Ok(())
            },
            |_| panic!("boot 1 should use apply_time"),
            |epoch| {
                assert_eq!(epoch, saved);
                Ok(true)
            },
        );
        assert!(load_config(&prefix).rtc_synced, "boot 1 must persist rtc_synced=true");
        fs::remove_file(&stamp).unwrap();
        restore_once_with(
            &prefix,
            &stamp,
            || saved + 3600,
            || Some(saved + 3600),
            |on| {
                assert!(!on);
                Ok(())
            },
            |_| panic!("boot 2 must trust matching advancing RTC"),
            |_| panic!("boot 2 must not roll back advancing RTC to saved_epoch"),
        );

        let _ = fs::remove_dir_all(prefix);
    }

    #[cfg(unix)]
    #[test]
    fn to_unix_seconds_round_trips_in_active_timezone() {
        // Test via pure UTC comparison when converting back with gmtime_r/localtime_r.
        let dt = LocalDateTime { year: 2026, month: 6, day: 15, hour: 14, minute: 35 };
        let epoch = dt.to_unix_seconds().unwrap();
        assert!(is_valid_epoch(epoch));
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        let tt = epoch as libc::time_t;
        assert!(!unsafe { libc::localtime_r(&tt, &mut tm) }.is_null());
        assert_eq!(tm.tm_year + 1900, dt.year);
        assert_eq!(tm.tm_mon + 1, dt.month as i32);
        assert_eq!(tm.tm_mday, dt.day as i32);
        assert_eq!(tm.tm_hour, dt.hour as i32);
        assert_eq!(tm.tm_min, dt.minute as i32);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn rtc_time_layout_matches_linux_ioctl_payload() {
        assert_eq!(std::mem::size_of::<RtcTime>(), 36);
        assert_eq!(RTC_RD_TIME, (2u64 << 30) | (36u64 << 16) | (u64::from(b'p') << 8) | 0x09);
        assert_eq!(RTC_SET_TIME, (1u64 << 30) | (36u64 << 16) | (u64::from(b'p') << 8) | 0x0a);
        let rtc = RtcTime {
            tm_sec: 0,
            tm_min: 0,
            tm_hour: 0,
            tm_mday: 1,
            tm_mon: 4,
            tm_year: 122,
            ..RtcTime::default()
        };
        assert_eq!(rtc_time_to_epoch(&rtc), Some(1_651_363_200));
    }
}
