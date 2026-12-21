//! Persistent state and card logs for the on-device compatibility test.
//!
//! The test is deliberately informational. It leaves a resumable state file in
//! the writable data partition and mirrors a compact, redacted text log to the
//! boot partition so a card reader can export it after a run or an interruption.

use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const REQUEST: &str = "/run/gizlet-compat-test";
pub const CANCEL_REQUEST: &str = "/run/gizlet-compat-test.cancel";
pub const VERDICT_REQUEST: &str = "/run/gizlet-compat-test.verdict";
pub const STATE_RELATIVE: &str = "device/diagnostics/compat-test/state.json";
pub const LOG_RELATIVE: &str = "device/diagnostics/compat-test/compatibility-test.log";
pub const BOOT_LOG_NAME: &str = "compatibility-test.log";

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    All,
    Auto,
    Manual,
}

impl Mode {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "all" | "full" => Some(Self::All),
            "auto" => Some(Self::Auto),
            "manual" => Some(Self::Manual),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Auto => "auto",
            Self::Manual => "manual",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    #[default]
    Idle,
    Running,
    /// A cancellation was requested and the runner is restoring reversible settings.
    Cancelling,
    Completed,
    CompletedWithFailures,
    Cancelled,
    Interrupted,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct StepResult {
    pub name: String,
    pub phase: String,
    pub status: String,
    pub detail: String,
    pub started_at: String,
    pub ended_at: Option<String>,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub expected: String,
    #[serde(default)]
    pub actual: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct State {
    pub schema: u32,
    pub run_id: String,
    pub mode: Mode,
    pub status: Status,
    pub step_index: usize,
    pub step_count: usize,
    pub current_step: Option<String>,
    pub started_at: String,
    pub updated_at: String,
    pub original_brightness: Option<String>,
    pub original_volume: Option<String>,
    pub steps: Vec<StepResult>,
    #[serde(default)]
    pub device_model: String,
    #[serde(default)]
    pub launcher_version: String,
    #[serde(default)]
    pub runtime_version: String,
    #[serde(default)]
    pub expected_app: Option<String>,
    #[serde(default)]
    pub save_before: Option<String>,
    #[serde(default)]
    pub save_after: Option<String>,
    #[serde(default)]
    pub installed_this_run: Vec<String>,
    #[serde(default)]
    pub handoff_returned: bool,
}

impl State {
    pub fn new(run_id: String, mode: Mode, step_count: usize) -> Self {
        let now = timestamp();
        Self {
            schema: 1,
            run_id,
            mode,
            status: Status::Running,
            step_index: 0,
            step_count,
            current_step: None,
            started_at: now.clone(),
            updated_at: now,
            original_brightness: None,
            original_volume: None,
            steps: Vec::new(),
            device_model: crate::diagnostics::detect_board_model()
                .short_name()
                .to_string(),
            launcher_version: crate::ota::launcher_release_tag()
                .unwrap_or_else(|| "development".into()),
            runtime_version: std::env::var("GIZLET_RUNTIME_VERSION")
                .unwrap_or_else(|_| "unknown".into()),
            expected_app: None,
            save_before: None,
            save_after: None,
            installed_this_run: Vec::new(),
            handoff_returned: false,
        }
    }
}

pub fn timestamp() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    format!("unix-ms-{millis}")
}

pub fn state_path(prefix: &Path) -> PathBuf {
    prefix.join(STATE_RELATIVE)
}

pub fn log_path(prefix: &Path) -> PathBuf {
    prefix.join(LOG_RELATIVE)
}

/// Starts a fresh per-run text log. The data copy is always retained even when
/// GIZLETBOOT cannot be mounted, and the failure is recorded explicitly there.
pub fn clear_log(prefix: &Path, state: &State) -> io::Result<()> {
    let path = log_path(prefix);
    let mut content = format!(
        "Gizlet OS compatibility test\nrun_id={} mode={} started={} device={} launcher={} runtime={}\n",
        state.run_id,
        state.mode.as_str(),
        state.started_at,
        redacted_detail(&state.device_model),
        redacted_detail(&state.launcher_version),
        redacted_detail(&state.runtime_version)
    );
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    crate::write_atomic(&path, content.as_bytes())?;
    if let Err(error) =
        crate::diagnostics::report::write_boot_file(BOOT_LOG_NAME, content.as_bytes(), None)
    {
        let warning = format!("卡写入失败: {}\n", redacted_detail(&error.to_string()));
        content.push_str(&warning);
        crate::write_atomic(&path, content.as_bytes())?;
        eprintln!("gizlet compatibility test: {warning}");
    }
    Ok(())
}

pub fn load(prefix: &Path) -> io::Result<Option<State>> {
    let path = state_path(prefix);
    match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub fn save(prefix: &Path, state: &mut State) -> io::Result<()> {
    state.updated_at = timestamp();
    let bytes = serde_json::to_vec_pretty(state)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let path = state_path(prefix);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    crate::write_atomic(&path, &bytes)
}

pub fn request(mode: Mode) -> io::Result<()> {
    let path = Path::new(REQUEST);
    let temp = path.with_extension(format!("{}.new", std::process::id()));
    fs::write(&temp, mode.as_str().as_bytes())?;
    fs::rename(temp, path)
}

pub fn cancel() -> io::Result<()> {
    fs::write(CANCEL_REQUEST, b"cancel\n")
}

pub fn verdict(value: &str) -> io::Result<()> {
    let value = match value {
        "normal" | "passed" => "passed",
        "abnormal" | "failed" => "failed",
        "skip" | "skipped" => "skipped",
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "verdict must be normal, abnormal, or skip",
            ))
        }
    };
    let path = Path::new(VERDICT_REQUEST);
    let temp = path.with_extension(format!("{}.new", std::process::id()));
    fs::write(&temp, value.as_bytes())?;
    fs::rename(temp, path)
}

pub fn take_verdict() -> Option<String> {
    let path = Path::new(VERDICT_REQUEST);
    let value = fs::read_to_string(path).ok()?;
    let _ = fs::remove_file(path);
    match value.trim() {
        "passed" | "failed" | "skipped" => Some(value.trim().into()),
        _ => None,
    }
}

pub fn take_request() -> Option<Mode> {
    let path = Path::new(REQUEST);
    let text = fs::read_to_string(path).ok()?;
    let _ = fs::remove_file(path);
    Mode::parse(text.trim())
}

pub fn take_cancel() -> bool {
    let path = Path::new(CANCEL_REQUEST);
    if !path.exists() {
        return false;
    }
    let _ = fs::remove_file(path);
    true
}

pub fn append_event(prefix: &Path, state: &State, line: &str) -> io::Result<()> {
    let path = log_path(prefix);
    let mut content = fs::read_to_string(&path).unwrap_or_default();
    if content.is_empty() {
        content.push_str("Gizlet OS compatibility test\n");
        content.push_str(&format!(
            "run_id={} mode={} started={} device={} launcher={} runtime={}\n",
            state.run_id,
            state.mode.as_str(),
            state.started_at,
            redacted_detail(&state.device_model),
            redacted_detail(&state.launcher_version),
            redacted_detail(&state.runtime_version)
        ));
    }
    let line = redacted_detail(line);
    content.push_str(line.trim_end());
    content.push('\n');
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    crate::write_atomic(&path, content.as_bytes())?;
    match crate::diagnostics::report::write_boot_file(BOOT_LOG_NAME, content.as_bytes(), None) {
        Ok(_) => Ok(()),
        Err(error) => {
            // Keep a durable data-partition indication. A stderr-only warning is
            // lost when the device is shut down and the card is removed.
            let warning = format!("卡写入失败: {}", redacted_detail(&error.to_string()));
            let mut with_warning = content.clone();
            with_warning.push_str(&warning);
            with_warning.push('\n');
            crate::write_atomic(&path, with_warning.as_bytes())?;
            eprintln!("gizlet compatibility test: {warning}");
            Ok(())
        }
    }
}

/// Records the return from the exact app that this run handed the screen to.
/// It is called before the Launcher consumes its normal return-page marker.
pub fn mark_handoff_return(prefix: &Path, app_id: &str) -> io::Result<bool> {
    let Some(mut state) = load(prefix)? else {
        return Ok(false);
    };
    if !matches!(state.status, Status::Running | Status::Cancelling)
        || state.expected_app.as_deref() != Some(app_id)
    {
        return Ok(false);
    }
    state.handoff_returned = true;
    save(prefix, &mut state)?;
    append_event(prefix, &state, &format!("应用返回 id={app_id}"))?;
    Ok(true)
}

pub fn redacted_detail(detail: &str) -> String {
    crate::diagnostics::report::redact_text(detail)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp() -> PathBuf {
        let n = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("gizlet-compat-test-{n}"));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn state_round_trips_and_log_is_redacted() {
        let prefix = temp();
        let mut state = State::new("run-1".into(), Mode::All, 3);
        save(&prefix, &mut state).unwrap();
        append_event(&prefix, &state, "ssid=private password=secret").unwrap();
        let loaded = load(&prefix).unwrap().unwrap();
        assert_eq!(loaded.run_id, "run-1");
        let log = fs::read_to_string(log_path(&prefix)).unwrap();
        assert!(log.contains("ssid=[REDACTED]"));
        assert!(log.contains("password=[REDACTED]"));
        let _ = fs::remove_dir_all(prefix);
    }
}
