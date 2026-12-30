//! Opt-in ZRAM swap configuration persisted on `/data/device/settings/zram.ini`
//! and applied at boot by `gizlet-zram.service` (`/usr/lib/gizlet/gizlet-zram`).
//!
//! ZRAM is disabled by default so devices retain predictable CPU frame times
//! and memory budgets unless the user explicitly enables it in
//! **Settings → Performance**. Changes take effect on the next restart.

use std::fs;
use std::path::{Path, PathBuf};

/// Path relative to the Gizlet data prefix (`/data` on Gizlet OS).
pub const ZRAM_CONFIG_REL: &str = "device/settings/zram.ini";

/// Kernel block device configured by `/usr/lib/gizlet/gizlet-zram`.
pub const ZRAM_DEV: &str = "/dev/zram0";

/// Boot helper installed by `rootfs.sqfs` for `gizlet-zram.service`.
pub const ZRAM_HELPER_PATH: &str = "/usr/lib/gizlet/gizlet-zram";

/// `MemTotal` threshold (kB) separating the 512 MB tier from 1 GB+ devices.
pub const LOW_MEM_THRESHOLD_KB: u64 = 655_360;

/// Conservative ZRAM limits matching `/usr/lib/gizlet/gizlet-zram`.
pub const LOW_MEM_DISKSIZE: &str = "256M";
pub const LOW_MEM_LIMIT: &str = "128M";
pub const HIGH_MEM_DISKSIZE: &str = "512M";
pub const HIGH_MEM_LIMIT: &str = "256M";

/// Logical disk size and physical RAM cap chosen from `/proc/meminfo`'s `MemTotal`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZramParams {
    pub disksize: &'static str,
    pub mem_limit: &'static str,
}

/// Configured vs boot-time active state for opt-in ZRAM compression.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ZramState {
    /// Whether the installed base system (`rootfs.sqfs`) includes `gizlet-zram.service`.
    pub supported: bool,
    /// Persisted preference in `device/settings/zram.ini`.
    pub configured: bool,
    /// Whether `/dev/zram0` is active as swap for the current boot.
    pub active: bool,
}

impl ZramState {
    pub fn needs_reboot(self) -> bool {
        self.supported && self.configured != self.active
    }
}

/// Detects whether the base system ships `/usr/lib/gizlet/gizlet-zram`.
/// Existing cards updated only via Launcher/Runtime OTA lack this helper until reflashed.
#[cfg(all(target_os = "linux", feature = "gizlet-os"))]
pub fn detect_supported() -> bool {
    if std::env::var("GIZLET_FAKE_DEVICES").is_ok_and(|v| v == "1") {
        return true;
    }
    Path::new(ZRAM_HELPER_PATH).is_file()
}

#[cfg(not(all(target_os = "linux", feature = "gizlet-os")))]
pub fn detect_supported() -> bool {
    true
}

/// Full path to `zram.ini` under `prefix`.
pub fn config_path(prefix: &Path) -> PathBuf {
    prefix.join(ZRAM_CONFIG_REL)
}

/// Parses `device/settings/zram.ini`, defaulting to `false` on absent or invalid input.
/// Matches `/usr/lib/gizlet/gizlet-zram`: last `enabled=...` line wins, and only `true`
/// (case-insensitive) enables ZRAM.
pub fn parse_config(text: &str) -> bool {
    let trimmed = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut enabled = false;
    for line in trimmed.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case("enabled") {
            enabled = v.trim().eq_ignore_ascii_case("true");
        }
    }
    enabled
}

/// Renders `device/settings/zram.ini` contents.
pub fn render_config(enabled: bool) -> String {
    format!(
        "# Opt-in ZRAM memory compression, read at boot by gizlet-zram.service.\nenabled = {}\n",
        if enabled { "true" } else { "false" }
    )
}

/// Loads the persisted ZRAM toggle from `prefix/device/settings/zram.ini`.
pub fn load(prefix: &Path) -> bool {
    fs::read_to_string(config_path(prefix))
        .map(|raw| parse_config(&raw))
        .unwrap_or(false)
}

/// Returns `true` when `/proc/swaps`-formatted text shows `/dev/zram0` active.
pub fn is_active_in_swaps(swaps: &str) -> bool {
    swaps
        .lines()
        .skip(1)
        .any(|line| line.split_ascii_whitespace().next() == Some(ZRAM_DEV))
}

/// Detects whether `/dev/zram0` swap is active on the current boot.
#[cfg(all(target_os = "linux", unix))]
pub fn detect_active() -> bool {
    if std::env::var("GIZLET_FAKE_DEVICES").is_ok_and(|v| v == "1") {
        return false;
    }
    fs::read_to_string("/proc/swaps")
        .map(|raw| is_active_in_swaps(&raw))
        .unwrap_or(false)
}

#[cfg(not(all(target_os = "linux", unix)))]
pub fn detect_active() -> bool {
    false
}

/// Parses `MemTotal:` in kB from `/proc/meminfo`-formatted text.
pub fn parse_mem_total_kb(meminfo: &str) -> Option<u64> {
    for line in meminfo.lines() {
        let mut parts = line.split_ascii_whitespace();
        if parts.next() == Some("MemTotal:") {
            let kb: u64 = parts.next()?.parse().ok()?;
            if parts.next() != Some("kB") || kb == 0 {
                return None;
            }
            return Some(kb);
        }
    }
    None
}

/// Picks conservative `disksize` and `mem_limit` bounds from `MemTotal` in kB.
pub fn params_for_mem_total_kb(mem_total_kb: u64) -> Option<ZramParams> {
    if mem_total_kb == 0 {
        return None;
    }
    if mem_total_kb <= LOW_MEM_THRESHOLD_KB {
        Some(ZramParams {
            disksize: LOW_MEM_DISKSIZE,
            mem_limit: LOW_MEM_LIMIT,
        })
    } else {
        Some(ZramParams {
            disksize: HIGH_MEM_DISKSIZE,
            mem_limit: HIGH_MEM_LIMIT,
        })
    }
}

/// Chooses `lz4` if listed in `/sys/block/zram0/comp_algorithm`, otherwise falls back to `lzo-rle`.
pub fn select_comp_algorithm(available: &str) -> Option<&'static str> {
    let mut fallback = None;
    for raw in available.split_ascii_whitespace() {
        let alg = raw.trim_start_matches('[').trim_end_matches(']');
        if alg == "lz4" {
            return Some("lz4");
        }
        if alg == "lzo-rle" {
            fallback = Some("lzo-rle");
        }
    }
    fallback
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_prefix(label: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("gizlet-zram-{label}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parses_renders_and_loads_zram_config_safely() {
        assert!(!parse_config(""));
        assert!(!parse_config("# enabled = true\n"));
        assert!(!parse_config("enabled = false\n"));
        assert!(!parse_config("enabled = yes\n"));
        assert!(!parse_config("enabled = 1\n"));
        assert!(!parse_config("enabled = true\ngarbage\nenabled = false\n"));
        assert!(!parse_config("enabled = true\nenabled = invalid\n"));
        assert!(parse_config("enabled = true\n"));
        assert!(parse_config("\u{feff}enabled=true\r\n"));
        assert!(parse_config("# comment\nENABLED = TRUE \n"));
        assert!(parse_config("enabled = false\nenabled = true\n"));

        assert!(parse_config(&render_config(true)));
        assert!(!parse_config(&render_config(false)));

        let prefix = temp_prefix("cfg");
        assert!(!load(&prefix), "missing zram.ini defaults to disabled");
        gizlet_base::write_atomic(&config_path(&prefix), render_config(true).as_bytes()).unwrap();
        assert!(load(&prefix));
        gizlet_base::write_atomic(&config_path(&prefix), render_config(false).as_bytes()).unwrap();
        assert!(!load(&prefix));
        let _ = fs::remove_dir_all(prefix);
    }

    #[test]
    fn detects_active_zram0_in_swaps() {
        let header_only = "Filename\t\t\t\tType\t\tSize\t\tUsed\t\tPriority\n";
        assert!(!is_active_in_swaps(header_only));
        assert!(!is_active_in_swaps(
            "Filename Type Size Used Priority\n/dev/zram1 partition 262140 0 100\n"
        ));
        assert!(!is_active_in_swaps(
            "Filename Type Size Used Priority\n/dev/zram01 partition 262140 0 100\n"
        ));
        assert!(is_active_in_swaps(
            "Filename\t\t\t\tType\t\tSize\t\tUsed\t\tPriority\n/dev/zram0                              partition\t262140\t\t0\t\t100\n"
        ));
        assert!(!ZramState { supported: true, configured: false, active: false }.needs_reboot());
        assert!(ZramState { supported: true, configured: true, active: false }.needs_reboot());
        assert!(ZramState { supported: true, configured: false, active: true }.needs_reboot());
        assert!(!ZramState { supported: true, configured: true, active: true }.needs_reboot());
        assert!(!ZramState { supported: false, configured: true, active: false }.needs_reboot());
    }

    #[test]
    fn selects_memory_tier_and_comp_algorithm() {
        assert_eq!(parse_mem_total_kb(""), None);
        assert_eq!(parse_mem_total_kb("MemTotal: 0 kB\n"), None);
        assert_eq!(parse_mem_total_kb("MemTotal: 512 MB\n"), None);
        assert_eq!(
            parse_mem_total_kb("MemTotal:         496532 kB\nMemFree: 1000 kB\n"),
            Some(496_532)
        );

        assert_eq!(params_for_mem_total_kb(0), None);
        assert_eq!(
            params_for_mem_total_kb(496_532),
            Some(ZramParams { disksize: "256M", mem_limit: "128M" })
        );
        assert_eq!(
            params_for_mem_total_kb(655_360),
            Some(ZramParams { disksize: "256M", mem_limit: "128M" })
        );
        assert_eq!(
            params_for_mem_total_kb(655_361),
            Some(ZramParams { disksize: "512M", mem_limit: "256M" })
        );
        assert_eq!(
            params_for_mem_total_kb(1_012_400),
            Some(ZramParams { disksize: "512M", mem_limit: "256M" })
        );

        assert_eq!(select_comp_algorithm("[lzo-rle] lzo lz4 lz4hc zstd"), Some("lz4"));
        assert_eq!(select_comp_algorithm("lzo [lz4] zstd"), Some("lz4"));
        assert_eq!(select_comp_algorithm("[lzo-rle] lzo lz4hc zstd"), Some("lzo-rle"));
        assert_eq!(select_comp_algorithm("lzo [lzo-rle]"), Some("lzo-rle"));
        assert_eq!(select_comp_algorithm("[zstd] lzo"), None);
        assert_eq!(select_comp_algorithm(""), None);
    }

    #[cfg(unix)]
    #[test]
    fn shell_script_helpers_match_rust_policy() {
        use std::process::Command;

        let script = std::env::var_os("GIZLET_ZRAM_SCRIPT")
            .map(PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../rootfs/usr/lib/gizlet/gizlet-zram"));
        let text = fs::read_to_string(&script).expect("read gizlet-zram script");
        let start = text.find("# GIZLET_ZRAM_HELPERS_BEGIN").expect("helpers begin");
        let end = text.find("# GIZLET_ZRAM_HELPERS_END").expect("helpers end");
        let helpers = &text[start..end];

        let dir = temp_prefix("sh");
        fs::write(dir.join("on.ini"), "\u{feff}# comment\nENABLED = TRUE\r\n").unwrap();
        fs::write(dir.join("off.ini"), "enabled = true\nenabled = false\n").unwrap();
        fs::write(dir.join("bad.ini"), "enabled = true\nenabled = yes\n").unwrap();
        fs::write(dir.join("mem512"), "MemTotal:         496532 kB\nMemFree: 1000 kB\n").unwrap();
        fs::write(dir.join("mem_edge"), "MemTotal: 655360 kB\n").unwrap();
        fs::write(dir.join("mem1g"), "MemTotal: 655361 kB\n").unwrap();
        fs::write(dir.join("mem_bad"), "MemTotal: 512 MB\n").unwrap();
        fs::write(
            dir.join("swaps_on"),
            "Filename\tType\tSize\tUsed\tPriority\n/dev/zram0\tpartition\t262140\t0\t100\n",
        )
        .unwrap();
        fs::write(
            dir.join("swaps_off"),
            "Filename\tType\tSize\tUsed\tPriority\n/dev/zram01\tpartition\t262140\t0\t100\n",
        )
        .unwrap();

        let harness = format!(
            "set -eu\n{helpers}\n\
             zram_enabled \"$1/on.ini\"\n\
             ! zram_enabled \"$1/off.ini\"\n\
             ! zram_enabled \"$1/bad.ini\"\n\
             ! zram_enabled \"$1/missing.ini\"\n\
             zram_is_active \"$1/swaps_on\"\n\
             ! zram_is_active \"$1/swaps_off\"\n\
             [ \"$(zram_select_comp '[lzo-rle] lzo lz4 lz4hc zstd')\" = lz4 ]\n\
             [ \"$(zram_select_comp 'lzo [lz4] zstd')\" = lz4 ]\n\
             [ \"$(zram_select_comp '[lzo-rle] lzo lz4hc zstd')\" = lzo-rle ]\n\
             [ -z \"$(zram_select_comp '[zstd] lzo')\" ]\n\
             [ \"$(zram_mem_total_kb \"$1/mem512\")\" = 496532 ]\n\
             ! zram_mem_total_kb \"$1/mem_bad\"\n\
             [ \"$(zram_params_for_kb \"$(zram_mem_total_kb \"$1/mem512\")\")\" = '256M 128M' ]\n\
             [ \"$(zram_params_for_kb \"$(zram_mem_total_kb \"$1/mem_edge\")\")\" = '256M 128M' ]\n\
             [ \"$(zram_params_for_kb \"$(zram_mem_total_kb \"$1/mem1g\")\")\" = '512M 256M' ]\n\
             ! zram_params_for_kb 0\n\
             ! zram_params_for_kb abc\n"
        );
        let status = Command::new("sh")
            .arg("-c")
            .arg(harness)
            .arg("sh")
            .arg(&dir)
            .status()
            .expect("run sh helper tests");
        let _ = fs::remove_dir_all(dir);
        assert!(status.success(), "gizlet-zram shell helper tests failed: {status}");
    }
}
