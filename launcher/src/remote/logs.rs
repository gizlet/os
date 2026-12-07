//! The Logs tab: this boot's journal, all of it or one unit's, read with
//! `journalctl` and followed as it grows.

use serde_json::{json, Value};
use std::process::{Child, Command, Stdio};

/// Lines shown first, and at most.
pub const DEFAULT_LINES: u32 = 500;
pub const MAX_LINES: u32 = 100_000;

/// Whether `unit` can be handed to `journalctl -u`.
pub fn valid_unit(unit: &str) -> bool {
    !unit.is_empty() && !unit.starts_with('-') && unit.len() <= 256
        && unit.bytes().all(|b| b.is_ascii_alphanumeric() || b"@._:-".contains(&b))
}

/// `journalctl` for this boot: the last `lines` lines of `unit` (all units
/// when None), as JSON for the page or as text to download, then following.
pub fn journal(unit: Option<&str>, lines: u32, follow: bool, json: bool) -> std::io::Result<Child> {
    let mut command = Command::new("journalctl");
    command.args(["--no-pager", "--boot", "--lines"]).arg(lines.clamp(1, MAX_LINES).to_string());
    command.args(["--output", if json { "json" } else { "short-iso" }]);
    if json {
        command.arg("--output-fields=MESSAGE,PRIORITY,SYSLOG_IDENTIFIER,_PID,_SYSTEMD_UNIT,_COMM");
    }
    if let Some(unit) = unit {
        command.args(["--unit", unit]);
    }
    if follow {
        command.arg("--follow");
    }
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()
}

/// A line of `journalctl --output json` as the page reads it:
/// `{"t": ms, "p": priority, "id": "name", "pid": 612, "m": "message"}`.
pub fn compact(line: &str) -> Option<Value> {
    let entry: Value = serde_json::from_str(line).ok()?;
    let micros: u64 = entry["__REALTIME_TIMESTAMP"].as_str()?.parse().ok()?;
    let message = match &entry["MESSAGE"] {
        Value::String(text) => text.clone(),
        // Not UTF-8: journald gives the bytes.
        Value::Array(bytes) => String::from_utf8_lossy(&bytes.iter().filter_map(|b| b.as_u64().map(|b| b as u8)).collect::<Vec<u8>>()).into_owned(),
        _ => String::new(),
    };
    let ident = entry["SYSLOG_IDENTIFIER"].as_str().or_else(|| entry["_COMM"].as_str()).or_else(|| entry["_SYSTEMD_UNIT"].as_str()).unwrap_or("");
    let priority: u8 = entry["PRIORITY"].as_str().and_then(|p| p.parse().ok()).unwrap_or(6);
    let mut out = json!({ "t": micros / 1000, "p": priority, "id": ident, "m": message });
    if let Some(pid) = entry["_PID"].as_str().and_then(|p| p.parse::<u32>().ok()) {
        out["pid"] = json!(pid);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_are_names_and_never_options() {
        assert!(valid_unit("gizlet-service-io.gizlet.tailscale.service"));
        assert!(valid_unit("getty@tty1.service"));
        assert!(!valid_unit("--since=yesterday"));
        assert!(!valid_unit("a b"));
        assert!(!valid_unit(""));
    }

    #[test]
    fn journal_lines_become_short_records() {
        let line = r#"{"__REALTIME_TIMESTAMP":"1796636460123456","PRIORITY":"3","SYSLOG_IDENTIFIER":"gizlet-launcher","_PID":"612","MESSAGE":"overeaten exited with status 101"}"#;
        assert_eq!(compact(line).unwrap(), json!({ "t": 1796636460123u64, "p": 3, "id": "gizlet-launcher", "pid": 612, "m": "overeaten exited with status 101" }));
        let bytes = r#"{"__REALTIME_TIMESTAMP":"1000","MESSAGE":[104,105,255],"_COMM":"tailscaled"}"#;
        assert_eq!(compact(bytes).unwrap(), json!({ "t": 1, "p": 6, "id": "tailscaled", "m": "hi\u{fffd}" }));
        assert!(compact("not json").is_none());
    }
}
