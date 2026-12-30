//! Names that several parts of the Launcher agree on: package IDs, environment variables and addresses.

pub fn is_valid_id(id: &str) -> bool {
    let parts: Vec<&str> = id.split('.').collect();
    id.len() <= 128
        && parts.len() >= 2
        && parts.iter().all(|p| {
            !p.is_empty() && p.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        })
}

/// Only the ordinary XFCE app uses the foreground memory guard.
pub const XFCE_ID: &str = "io.gizlet.xfce";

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
