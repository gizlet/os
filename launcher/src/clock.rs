//! Local time for the status bar, from the C library or Windows.

#[derive(Clone, Copy, Debug, Default)]
pub struct Now {
    pub month: u32,
    pub day: u32,
    /// 0 is Monday.
    pub weekday: u32,
    pub hour: u32,
    pub minute: u32,
}

#[cfg(unix)]
extern "C" {
    fn tzset();
}

#[cfg(unix)]
mod unix_cache {
    use super::{tzset, Now};
    use std::ffi::OsString;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Mutex, OnceLock};
    use std::time::SystemTime;

    #[derive(PartialEq, Eq)]
    struct TzStamp {
        tz_env: Option<OsString>,
        link_target: Option<PathBuf>,
        meta: Option<(SystemTime, u64)>,
    }

    impl TzStamp {
        fn read() -> Self {
            let tz_env = std::env::var_os("TZ");
            // Follow two symlink hops so `/etc/localtime -> /run/gizlet-localtime -> /usr/share/zoneinfo/...`
            // detects zone changes even when two zoneinfo files share identical size and mtime.
            let link_target = fs::read_link("/etc/localtime")
                .map(|p| fs::read_link(&p).unwrap_or(p))
                .ok();
            let meta = fs::metadata("/etc/localtime")
                .ok()
                .and_then(|m| Some((m.modified().ok()?, m.len())));
            Self { tz_env, link_target, meta }
        }
    }

    struct Cached {
        sec: i64,
        now: Now,
        tz_gen: u64,
        tz_stamp: Option<TzStamp>,
    }

    static TZ_GEN: AtomicU64 = AtomicU64::new(1);
    static CACHE: OnceLock<Mutex<Cached>> = OnceLock::new();

    pub fn invalidate_tz() {
        TZ_GEN.fetch_add(1, Ordering::AcqRel);
    }

    pub fn now() -> Now {
        let t = unsafe { libc::time(std::ptr::null_mut()) } as i64;
        let gen = TZ_GEN.load(Ordering::Acquire);
        let lock = CACHE.get_or_init(|| {
            Mutex::new(Cached {
                sec: i64::MIN,
                now: Now::default(),
                tz_gen: 0,
                tz_stamp: None,
            })
        });
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        if guard.sec == t && guard.tz_gen == gen && guard.tz_stamp.is_some() {
            return guard.now;
        }
        // Check /etc/localtime & TZ at most once per unix second (or immediately
        // after invalidate_tz()) and invoke tzset() only when the zone changed.
        let stamp = TzStamp::read();
        let need_tzset = guard.tz_gen != gen || guard.tz_stamp.as_ref() != Some(&stamp);
        if need_tzset {
            unsafe { tzset() };
            guard.tz_stamp = Some(stamp);
            guard.tz_gen = gen;
        }
        let now = unsafe {
            let time_t = t as libc::time_t;
            let mut tm: libc::tm = std::mem::zeroed();
            if libc::localtime_r(&time_t, &mut tm).is_null() {
                Now::default()
            } else {
                Now {
                    month: tm.tm_mon as u32 + 1,
                    day: tm.tm_mday as u32,
                    weekday: (tm.tm_wday as u32 + 6) % 7,
                    hour: tm.tm_hour as u32,
                    minute: tm.tm_min as u32,
                }
            }
        };
        guard.sec = t;
        guard.now = now;
        now
    }
}

/// Invalidates the cached time zone so the next [`now`] call refreshes `tzset()`.
pub fn invalidate_tz() {
    #[cfg(unix)]
    unix_cache::invalidate_tz();
}

#[cfg(unix)]
pub fn now() -> Now {
    unix_cache::now()
}

#[cfg(windows)]
#[repr(C)]
#[derive(Default)]
struct SystemTime {
    year: u16,
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    milliseconds: u16,
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn GetLocalTime(time: *mut SystemTime);
}

#[cfg(windows)]
pub fn now() -> Now {
    let mut t = SystemTime::default();
    unsafe { GetLocalTime(&mut t) };
    Now {
        month: t.month as u32,
        day: t.day as u32,
        weekday: (t.day_of_week as u32 + 6) % 7,
        hour: t.hour as u32,
        minute: t.minute as u32,
    }
}

const WEEKDAYS_EN: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const WEEKDAYS_ZH: [&str; 7] = ["一", "二", "三", "四", "五", "六", "日"];
const MONTHS_EN: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

impl Now {
    pub fn date(self, chinese: bool) -> String {
        let wd = self.weekday.min(6) as usize;
        if chinese {
            format!("{}月{}日 星期{}", self.month, self.day, WEEKDAYS_ZH[wd])
        } else {
            let month = MONTHS_EN[(self.month.clamp(1, 12) - 1) as usize];
            format!("{}, {} {}", WEEKDAYS_EN[wd], month, self.day)
        }
    }

    pub fn time(self, h24: bool) -> String {
        if h24 {
            format!("{:02}:{:02}", self.hour, self.minute)
        } else {
            let h = match self.hour % 12 {
                0 => 12,
                h => h,
            };
            format!("{}:{:02} {}", h, self.minute, if self.hour < 12 { "AM" } else { "PM" })
        }
    }
}
