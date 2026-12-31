//! Names that several parts of the Launcher agree on: package IDs, environment variables and addresses.

pub fn is_valid_id(id: &str) -> bool {
    let parts: Vec<&str> = id.split('.').collect();
    id.len() <= 128
        && parts.len() >= 2
        && parts.iter().all(|p| {
            !p.is_empty() && p.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        })
}

/// Set to `"1"` when an app runs inside a guarded Linux desktop session scope.
pub const DESKTOP_GUARD_ENV: &str = "GIZLET_DESKTOP_GUARD";

/// Path of the app's root-owned cgroup v2 scope (`/sys/fs/cgroup/system.slice/gizlet-desktop-<id>.scope`).
pub const DESKTOP_CGROUP_ENV: &str = "GIZLET_DESKTOP_CGROUP";

/// Inherited file descriptor of the pre-mapped 65536 sub-UID user namespace (`desktop_session = "container"`).
pub const DESKTOP_USERNS_FD_ENV: &str = "GIZLET_DESKTOP_USERNS_FD";

/// Path of the root-owned desktop memory-pressure state file (`/run/gizlet/desktop-pressure`).
pub const DESKTOP_PRESSURE_ENV: &str = "GIZLET_DESKTOP_PRESSURE";

/// Path of the filtered removable-media root (`/run/gizlet/desktop-media`).
pub const DESKTOP_MEDIA_ENV: &str = "GIZLET_DESKTOP_MEDIA";

/// Internal root-to-root handoff env consumed by `--drop-privileges` to provision
/// the pre-mapped container user namespace (`desktop_session = "container"` only).
pub const INTERNAL_DESKTOP_USERNS_ENV: &str = "GIZLET_INTERNAL_DESKTOP_USERNS";

/// The socket an app's `gizlet` reaches its root side through.
pub const BROKER_ENV: &str = "GIZLET_BROKER";

/// Set by the broker on the commands it runs: the app they run for.
pub const FOR_ENV: &str = "GIZLET_BROKERED_FOR";

/// Environment variable naming the per-app uinput broker Unix socket.
pub const UINPUT_SOCK_ENV: &str = "GIZLET_UINPUT_SOCK";

/// What apps set as the OpenAI SDK's base URL.
pub const BASE_URL: &str = "http://127.0.0.1:8766/v1";

/// gizlet.io's test model: fixed answers on every endpoint, free, for any signed-in account.
pub const TEST_MODEL: &str = "gizlet/test";
