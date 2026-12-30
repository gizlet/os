//! The Logs tab: this boot's journal, all of it or one unit's, read with
//! `journalctl` and followed as it grows.

use bytes::Bytes;
use serde_json::{json, Value};
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// The source that is the Launcher's console rather than a unit's journal.
pub const SESSION: &str = "session";

/// Where boot-session copies the Launcher's and its apps' console: the first
/// 256 KiB of each run of the session. On a computer `GIZLET_SESSION_LOG`
/// names another file, for tests.
pub fn session_log() -> PathBuf {
    if !cfg!(feature = "gizlet-os") {
        if let Some(path) = std::env::var_os("GIZLET_SESSION_LOG") {
            return PathBuf::from(path);
        }
    }
    PathBuf::from("/run/gizlet-session.log")
}

/// A console line as text: terminal escapes, carriage returns and other
/// control characters but tabs taken out.
pub fn plain(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            if c == '\t' || !c.is_control() {
                out.push(c);
            }
            continue;
        }
        match chars.next() {
            // CSI: parameters, then one final byte from @ to ~.
            Some('[') => {
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            // OSC: up to BEL or ESC \.
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// Sends `file`'s last `lines` lines on `tx`, as server-sent events of
/// [`compact`]'s shape or as plain text when `raw`; then, when `follow`,
/// what is added, starting over when the file is emptied for a new run.
pub fn follow_file(mut file: std::fs::File, lines: u32, follow: bool, raw: bool, tx: &tokio::sync::mpsc::Sender<Bytes>) {
    let send = |line: &str| -> bool {
        let text = plain(line);
        let block = if raw {
            Bytes::from(text + "\n")
        } else if text.trim().is_empty() {
            return true;
        } else {
            Bytes::from(format!("data: {}\n\n", json!({ "p": 6, "id": SESSION, "m": text })))
        };
        tx.blocking_send(block).is_ok()
    };
    let mut data = Vec::new();
    if file.read_to_end(&mut data).is_err() {
        return;
    }
    let mut pos = data.len() as u64;
    let text = String::from_utf8_lossy(&data).into_owned();
    let mut all: Vec<&str> = text.split('\n').collect();
    let mut rest = all.pop().unwrap_or("").as_bytes().to_vec();
    let start = all.len().saturating_sub(lines.clamp(1, MAX_LINES) as usize);
    for line in &all[start..] {
        if !send(line) {
            return;
        }
    }
    if !follow {
        if !rest.is_empty() {
            send(&String::from_utf8_lossy(&rest));
        }
        return;
    }
    let mut quiet = Duration::ZERO;
    let step = Duration::from_millis(500);
    loop {
        std::thread::sleep(step);
        if tx.is_closed() {
            return;
        }
        let Ok(len) = file.metadata().map(|m| m.len()) else { return };
        if len < pos {
            // A new run of the session empties it.
            pos = 0;
            rest.clear();
        }
        if len == pos {
            quiet += step;
            if !raw && quiet >= Duration::from_secs(15) {
                quiet = Duration::ZERO;
                if tx.blocking_send(Bytes::from_static(b": still here\n\n")).is_err() {
                    return;
                }
            }
            continue;
        }
        quiet = Duration::ZERO;
        let mut added = Vec::new();
        if file.seek(SeekFrom::Start(pos)).is_err() || file.by_ref().take(len - pos).read_to_end(&mut added).is_err() {
            return;
        }
        pos += added.len() as u64;
        rest.extend_from_slice(&added);
        while let Some(end) = rest.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = rest.drain(..=end).collect();
            if !send(&String::from_utf8_lossy(&line[..line.len() - 1])) {
                return;
            }
        }
    }
}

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
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    gizlet_base::process::isolate_child(&mut command).spawn()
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
    fn console_lines_lose_their_terminal_escapes() {
        assert_eq!(plain("\u{1b}[1;32mready\u{1b}[0m\r"), "ready");
        assert_eq!(plain("\u{1b}]0;title\u{7}a\tb\u{1b}]2;x\u{1b}\\c"), "a\tbc");
        assert_eq!(plain("小王子"), "小王子");
    }

    #[test]
    fn the_console_file_is_followed_and_started_over_when_emptied() {
        let path = std::env::temp_dir().join(format!("gizlet-remote-session-{}", std::process::id()));
        std::fs::write(&path, "one\n\u{1b}[31mtwo\u{1b}[0m\r\nthree\n").unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Bytes>(64);
        follow_file(std::fs::File::open(&path).unwrap(), 2, false, true, &tx);
        drop(tx);
        let mut got = String::new();
        while let Some(block) = rx.blocking_recv() {
            got.push_str(&String::from_utf8_lossy(&block));
        }
        assert_eq!(got, "two\nthree\n", "the last two lines, plain");
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Bytes>(64);
        let file = std::fs::File::open(&path).unwrap();
        let follower = std::thread::spawn(move || follow_file(file, 1, true, false, &tx));
        assert!(String::from_utf8_lossy(&rx.blocking_recv().unwrap()).contains(r#""m":"three""#));
        use std::io::Write;
        std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(b"four\n").unwrap();
        assert!(String::from_utf8_lossy(&rx.blocking_recv().unwrap()).contains(r#""m":"four""#));
        std::fs::write(&path, "new run\n").unwrap();
        assert!(String::from_utf8_lossy(&rx.blocking_recv().unwrap()).contains(r#""m":"new run""#));
        drop(rx);
        follower.join().unwrap();
        let _ = std::fs::remove_file(path);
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
