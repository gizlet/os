//! Where the Launcher, its CLI and its services keep things: the data root and `/run/gizlet`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Where Gizlet OS mounts the system state partition (p3 ext4; `/data` symlinks here).
pub const DATA_ROOT: &str = "/var/lib/gizlet";
/// Legacy mountpoint on pre-storage-v2 Gizlet OS base images.
pub const LEGACY_DATA_ROOT: &str = "/data";

/// Returns true when `path` is either `/var/lib/gizlet` or the legacy `/data` root.
pub fn is_system_data_root(path: &Path) -> bool {
    path == Path::new(DATA_ROOT) || path == Path::new(LEGACY_DATA_ROOT)
}

/// Resolves the active Gizlet OS persistent state root (`/var/lib/gizlet` on storage-v2 bases,
/// falling back to `/data` when this Launcher runs via OTA on an older base image that still
/// mounts the persistent partition directly at `/data`).
pub fn system_data_root() -> &'static str {
    static ROOT: OnceLock<&'static str> = OnceLock::new();
    *ROOT.get_or_init(|| {
        let mountinfo = fs::read_to_string("/proc/self/mountinfo").ok();
        resolve_system_data_root(
            Path::new(DATA_ROOT),
            Path::new(LEGACY_DATA_ROOT),
            mountinfo.as_deref(),
        )
    })
}

/// Resolves `<system_data_root>/device/<rel>`.
pub fn system_device_path(rel: &str) -> PathBuf {
    Path::new(system_data_root()).join("device").join(rel)
}

/// Deterministic resolver for [`system_data_root`], factored out for unit tests.
pub(crate) fn resolve_system_data_root(
    new_root: &Path,
    legacy_root: &Path,
    mountinfo: Option<&str>,
) -> &'static str {
    // Storage-v2 rootfs always ships a static `/data -> /var/lib/gizlet` symlink.
    if fs::symlink_metadata(legacy_root).is_ok_and(|m| m.file_type().is_symlink()) {
        return DATA_ROOT;
    }
    if let Some(text) = mountinfo {
        let new_str = new_root.to_string_lossy();
        let legacy_str = legacy_root.to_string_lossy();
        let mut has_new = false;
        let mut has_legacy = false;
        for line in text.lines() {
            if let Some(mp) = line.split_whitespace().nth(4) {
                if mp == new_str {
                    has_new = true;
                } else if mp == legacy_str {
                    has_legacy = true;
                }
            }
        }
        if has_new {
            return DATA_ROOT;
        }
        if has_legacy {
            return LEGACY_DATA_ROOT;
        }
    }
    if new_root.join("device").exists() {
        return DATA_ROOT;
    }
    if legacy_root.join("device").exists() {
        return LEGACY_DATA_ROOT;
    }
    DATA_ROOT
}

/// The data root without `GIZLET_PREFIX`: the system state partition (`/var/lib/gizlet` on
/// storage-v2 Gizlet OS bases, or `/data` on older bases), or the platform's per-user folder.
pub fn data_dir() -> PathBuf {
    if cfg!(feature = "gizlet-os") {
        return PathBuf::from(system_data_root());
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Gizlet Launcher")
    } else if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or(home).join("Gizlet Launcher")
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"))
            .join("gizlet-launcher")
    }
}

/// The data root: `/data` on Gizlet OS, the launcher's data folder elsewhere, or `GIZLET_PREFIX`.
pub fn prefix() -> PathBuf {
    if let Some(dir) = std::env::var_os("GIZLET_PREFIX") {
        return PathBuf::from(dir);
    }
    data_dir()
}

/// Where services say how to reach them and how they are doing: `/run/gizlet` on
/// Gizlet OS, so nothing outlives a reboot; `<prefix>/run` on a computer.
pub fn run_dir(prefix: &Path) -> PathBuf {
    if cfg!(feature = "gizlet-os") { PathBuf::from("/run/gizlet") } else { prefix.join("run") }
}

/// The folder on TF1's user volume that holds each app's `shared/<id>/`.
pub const TF1_SHARED_DIR: &str = "shared";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_system_data_root_falls_back_to_legacy_data_mount() {
        let root = crate::testing::temp("sysroot-compat");
        let new_root = root.join("var-lib-gizlet");
        let legacy_root = root.join("data");
        fs::create_dir_all(legacy_root.join("device")).unwrap();
        fs::create_dir_all(&new_root).unwrap();

        // 1. Old base image: `/data` is mounted (not a symlink), `/var/lib/gizlet` is not.
        let legacy_mountinfo = format!(
            "30 1 179:3 / {} rw,noatime - ext4 /dev/mmcblk0p3 rw\n",
            legacy_root.display()
        );
        assert_eq!(
            resolve_system_data_root(&new_root, &legacy_root, Some(&legacy_mountinfo)),
            LEGACY_DATA_ROOT
        );
        // Also falls back by `device/` presence when mountinfo is absent.
        assert_eq!(resolve_system_data_root(&new_root, &legacy_root, None), LEGACY_DATA_ROOT);

        // 2. Storage-v2 base image: `/var/lib/gizlet` is mounted directly.
        let v2_mountinfo = format!(
            "30 1 179:3 / {} rw,noatime - ext4 /dev/mmcblk0p3 rw\n",
            new_root.display()
        );
        assert_eq!(
            resolve_system_data_root(&new_root, &legacy_root, Some(&v2_mountinfo)),
            DATA_ROOT
        );

        // 3. Storage-v2 base image with static `/data -> /var/lib/gizlet` symlink.
        #[cfg(unix)]
        {
            fs::remove_dir_all(&legacy_root).unwrap();
            std::os::unix::fs::symlink(&new_root, &legacy_root).unwrap();
            assert_eq!(
                resolve_system_data_root(&new_root, &legacy_root, Some(&legacy_mountinfo)),
                DATA_ROOT
            );
        }

        assert!(is_system_data_root(Path::new(DATA_ROOT)));
        assert!(is_system_data_root(Path::new(LEGACY_DATA_ROOT)));
        assert!(!is_system_data_root(Path::new("/tmp/custom")));

        let _ = fs::remove_dir_all(&root);
    }
}
