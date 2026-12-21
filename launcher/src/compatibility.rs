//! Persistent state and card logs for the on-device compatibility test.
//!
//! The test is deliberately informational. It leaves a resumable state file in
//! the writable data partition and mirrors a compact, redacted text log to the
//! boot partition at step milestones (via a background writer so UI frame
//! metrics are never distorted by FAT16 mount/umount latency).

use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const REQUEST: &str = "/run/gizlet-compat-test";
pub const CANCEL_REQUEST: &str = "/run/gizlet-compat-test.cancel";
pub const VERDICT_REQUEST: &str = "/run/gizlet-compat-test.verdict";
pub const STATE_RELATIVE: &str = "device/diagnostics/compat-test/state.json";
pub const LOG_RELATIVE: &str = "device/diagnostics/compat-test/compatibility-test.log";
pub const BOOT_LOG_NAME: &str = "compatibility-test.log";
/// Maximum tail bytes mirrored to FAT16 `GIZLETBOOT/diagnostics/` so a long
/// compatibility run can never fill the boot partition.
pub const BOOT_LOG_MAX_BYTES: usize = 256 * 1024;
/// How long `gizlet run` lets a compatibility-launched app run before sending
/// SIGTERM so unattended `gizlet test auto` completes without manual exit.
pub const AUTO_LAUNCH_DWELL_SECS: u64 = 8;

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    #[serde(alias = "all")]
    Auto,
    Manual,
}

impl Mode {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(Self::Auto),
            "manual" => Some(Self::Manual),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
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
    /// Per-run timestamped filename under `GIZLETBOOT/diagnostics/` (e.g. `compat-20261221-161500.log`).
    #[serde(default)]
    pub boot_log_file: Option<String>,
    /// Exit status recorded by `gizlet run` when a compatibility-launched app exits.
    #[serde(default)]
    pub handoff_exit_code: Option<i32>,
    /// True when the supervisor intentionally stopped the compatibility-launched app (timer or Fn).
    #[serde(default)]
    pub handoff_auto_ended: bool,
    /// Pass counter for `AppLaunch` (0 = initial launch, 1 = reload verification after save change).
    #[serde(default)]
    pub handoff_pass: u8,
}

impl State {
    pub fn new(run_id: String, mode: Mode, step_count: usize) -> Self {
        let now = timestamp();
        let boot_log_file = Some(boot_log_filename_now(&run_id));
        let (launcher_tag, runtime_tag) = crate::ota::running_tags();
        let launcher_version = launcher_tag
            .or_else(crate::ota::launcher_release_tag)
            .unwrap_or_else(|| "development".into());
        let runtime_version = runtime_tag
            .or_else(|| {
                std::env::var("GIZLET_RUNTIME_VERSION")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            })
            .unwrap_or_else(|| {
                if cfg!(feature = "gizlet-os") {
                    "local".into()
                } else {
                    "-".into()
                }
            });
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
            launcher_version,
            runtime_version,
            expected_app: None,
            save_before: None,
            save_after: None,
            installed_this_run: Vec::new(),
            handoff_returned: false,
            boot_log_file,
            handoff_exit_code: None,
            handoff_auto_ended: false,
            handoff_pass: 0,
        }
    }
}

fn boot_log_filename_now(run_id: &str) -> String {
    let iso = crate::diagnostics::format_utc_timestamp(SystemTime::now());
    let digits: String = iso.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() >= 14 {
        format!("compat-{}-{}.log", &digits[0..8], &digits[8..14])
    } else {
        let safe: String = run_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        format!("compat-{safe}.log")
    }
}

fn valid_boot_filename(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
        && name.ends_with(".log")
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

pub fn header_for(state: &State) -> String {
    format!(
        "Gizlet OS compatibility test\nrun_id={} mode={} started={} device={} launcher={} runtime={}\n",
        state.run_id,
        state.mode.as_str(),
        state.started_at,
        redacted_detail(&state.device_model),
        redacted_detail(&state.launcher_version),
        redacted_detail(&state.runtime_version)
    )
}

/// Starts a fresh per-run text log on the data partition only (non-blocking
/// w.r.t. `GIZLETBOOT` mounting).
pub fn clear_log_data(prefix: &Path, state: &State) -> io::Result<()> {
    let path = log_path(prefix);
    let content = header_for(state);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    crate::write_atomic(&path, content.as_bytes())
}

/// Starts a fresh per-run text log and mirrors it to `GIZLETBOOT`.
pub fn clear_log(prefix: &Path, state: &State) -> io::Result<()> {
    clear_log_data(prefix, state)?;
    let _ = sync_boot_log(prefix, state.boot_log_file.as_deref(), None);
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

/// Non-destructive check used by the app supervisor (`gizlet run`) so cancelling
/// during `AppLaunch` stops the running app without consuming the flag before
/// the Launcher sees it.
pub fn is_cancel_requested() -> bool {
    Path::new(CANCEL_REQUEST).exists()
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

/// Appends one redacted line to the data-partition compatibility log without
/// touching `GIZLETBOOT`. Fast and safe to call on every frame action.
pub fn append_data_log(prefix: &Path, state: &State, line: &str) -> io::Result<()> {
    let path = log_path(prefix);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let needs_header = fs::metadata(&path).map_or(true, |m| m.len() == 0);
    let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
    if needs_header {
        file.write_all(header_for(state).as_bytes())?;
    }
    let redacted = redacted_detail(line);
    writeln!(file, "{}", redacted.trim_end())
}

/// Reads the data-partition compatibility log bounded to the newest
/// [`BOOT_LOG_MAX_BYTES`] on a UTF-8 line boundary for FAT16 `GIZLETBOOT`.
pub fn read_bounded_boot_log(prefix: &Path) -> io::Result<Vec<u8>> {
    let bytes = fs::read(log_path(prefix))?;
    if bytes.len() <= BOOT_LOG_MAX_BYTES {
        return Ok(bytes);
    }
    let mut start = bytes.len() - BOOT_LOG_MAX_BYTES;
    if let Some(nl) = bytes[start..].iter().position(|&b| b == b'\n') {
        start += nl + 1;
    } else {
        while start < bytes.len() && (bytes[start] & 0b1100_0000) == 0b1000_0000 {
            start += 1;
        }
    }
    let mut out = Vec::with_capacity(bytes.len() - start + 64);
    out.extend_from_slice(b"[truncated older compatibility log lines]\n");
    out.extend_from_slice(&bytes[start..]);
    Ok(out)
}

/// Mirrors the current data-partition compatibility log to
/// `GIZLETBOOT/diagnostics/compatibility-test.log` and (when set) the per-run
/// timestamped `compat-*.log` in a single mount cycle.
///
/// On systems without `GIZLETBOOT` (desktop builds without `boot_dir_override`),
/// this is a clean no-op returning `Ok(Vec::new())`. When a real boot write
/// fails, the warning is recorded in the data-partition log and the error is
/// returned so the UI can alert the user explicitly.
pub fn sync_boot_log(
    prefix: &Path,
    boot_log_file: Option<&str>,
    boot_dir_override: Option<&Path>,
) -> io::Result<Vec<PathBuf>> {
    if boot_dir_override.is_none() && !crate::bootfs::should_mount_bootfs() {
        return Ok(Vec::new());
    }
    let path = log_path(prefix);
    let content = read_bounded_boot_log(prefix)?;
    let mut files: Vec<(&str, &[u8])> = vec![(BOOT_LOG_NAME, content.as_slice())];
    if let Some(name) = boot_log_file.filter(|name| *name != BOOT_LOG_NAME && valid_boot_filename(name)) {
        files.push((name, content.as_slice()));
    }
    match crate::diagnostics::report::write_boot_files(&files, boot_dir_override) {
        Ok(written) => Ok(written),
        Err(error) => {
            let warning = format!("卡写入失败: {}", redacted_detail(&error.to_string()));
            if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
                let _ = writeln!(file, "{warning}");
            }
            eprintln!("gizlet compatibility test: {warning}");
            Err(error)
        }
    }
}

/// Appends one redacted event to the data-partition log and mirrors it to
/// `GIZLETBOOT` when available (best-effort; used by CLI/handoff callers).
pub fn append_event(prefix: &Path, state: &State, line: &str) -> io::Result<()> {
    append_data_log(prefix, state, line)?;
    let _ = sync_boot_log(prefix, state.boot_log_file.as_deref(), None);
    Ok(())
}

/// Returns the unattended dwell window if `app_id` is the active compatibility
/// test's `AppLaunch` target.
pub fn auto_launch_window(prefix: &Path, app_id: &str) -> Option<Duration> {
    let state = load(prefix).ok().flatten()?;
    if state.status == Status::Running
        && state.expected_app.as_deref() == Some(app_id)
        && !state.handoff_returned
    {
        Some(Duration::from_secs(AUTO_LAUNCH_DWELL_SECS))
    } else {
        None
    }
}

/// Records the exit outcome of a compatibility-launched app before `gizlet run`
/// returns control to `gizlet session`.
pub fn record_handoff_outcome(
    prefix: &Path,
    app_id: &str,
    exit_code: i32,
    clean_stop: bool,
) -> io::Result<bool> {
    let Some(mut state) = load(prefix)? else {
        return Ok(false);
    };
    if !matches!(state.status, Status::Running | Status::Cancelling)
        || state.expected_app.as_deref() != Some(app_id)
    {
        return Ok(false);
    }
    state.handoff_exit_code = Some(exit_code);
    state.handoff_auto_ended = clean_stop;
    save(prefix, &mut state)?;
    append_data_log(
        prefix,
        &state,
        &format!("应用结束 id={app_id} exit_code={exit_code} clean_stop={clean_stop}"),
    )?;
    Ok(true)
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

/// Renders a redacted summary of the latest compatibility test for inclusion in
/// `gizlet diag save` and Launcher diagnostic snapshots (`hw-*.txt`).
pub fn render_export_summary(prefix: &Path) -> Option<String> {
    let state = load(prefix).ok().flatten();
    let log_text = fs::read_to_string(log_path(prefix)).ok();
    if state.is_none() && log_text.is_none() {
        return None;
    }
    let mut out = String::from("== Compatibility Test\n");
    if let Some(state) = state {
        let passed = state.steps.iter().filter(|s| s.status == "passed").count();
        let failed = state
            .steps
            .iter()
            .filter(|s| matches!(s.status.as_str(), "failed" | "interrupted"))
            .count();
        let other = state.steps.len().saturating_sub(passed + failed);
        let _ = writeln!(
            out,
            "run_id={} mode={} status={:?} progress={}/{} passed={} failed={} other={}",
            redacted_detail(&state.run_id),
            state.mode.as_str(),
            state.status,
            state.step_index,
            state.step_count,
            passed,
            failed,
            other,
        );
        if let Some(cur) = state.current_step.as_deref() {
            let _ = writeln!(out, "current_step={}", redacted_detail(cur));
        }
        if let Some(boot_file) = state.boot_log_file.as_deref() {
            let _ = writeln!(out, "boot_log=GIZLETBOOT/diagnostics/{}", redacted_detail(boot_file));
        }
        for step in &state.steps {
            let _ = writeln!(
                out,
                "[{}] ({}) {} ({}ms): {}",
                redacted_detail(&step.status),
                redacted_detail(&step.phase),
                redacted_detail(&step.name),
                step.duration_ms,
                redacted_detail(&step.detail),
            );
        }
    }
    if let Some(log) = log_text {
        let lines: Vec<&str> = log.lines().collect();
        let start = lines.len().saturating_sub(40);
        let _ = writeln!(out, "-- compatibility-test.log (last {} lines)", lines.len() - start);
        for line in &lines[start..] {
            let _ = writeln!(out, "{}", redacted_detail(line));
        }
    }
    Some(out)
}

pub fn redacted_detail(detail: &str) -> String {
    crate::diagnostics::report::redact_text(detail)
}

#[derive(Clone, Debug)]
struct SyncJob {
    prefix: PathBuf,
    boot_log_file: Option<String>,
    boot_dir_override: Option<PathBuf>,
}

#[derive(Default)]
struct SyncSlot {
    pending: Option<SyncJob>,
    in_flight: bool,
    shutdown: bool,
    last_error: Option<String>,
    error_dirty: bool,
    sync_count: u64,
}

/// Serialized, coalescing background writer for `GIZLETBOOT/diagnostics/` so
/// milestone card writes never stall the Launcher UI loop or distort frame
/// timings, while `flush()` guarantees durability before handoff or shutdown.
pub struct BootLogSyncer {
    shared: Arc<(Mutex<SyncSlot>, Condvar)>,
    worker: Option<JoinHandle<()>>,
}

impl Default for BootLogSyncer {
    fn default() -> Self {
        Self::new()
    }
}

impl BootLogSyncer {
    pub fn new() -> Self {
        let shared = Arc::new((Mutex::new(SyncSlot::default()), Condvar::new()));
        let worker_shared = Arc::clone(&shared);
        let worker = std::thread::Builder::new()
            .name("compat-boot-log".into())
            .spawn(move || Self::worker_loop(worker_shared))
            .ok();
        Self { shared, worker }
    }

    fn worker_loop(shared: Arc<(Mutex<SyncSlot>, Condvar)>) {
        let (lock, cvar) = &*shared;
        loop {
            let job = {
                let mut slot = lock.lock().unwrap_or_else(|e| e.into_inner());
                while slot.pending.is_none() && !slot.shutdown {
                    slot = cvar.wait(slot).unwrap_or_else(|e| e.into_inner());
                }
                if let Some(job) = slot.pending.take() {
                    slot.in_flight = true;
                    job
                } else {
                    break;
                }
            };
            let result = sync_boot_log(
                &job.prefix,
                job.boot_log_file.as_deref(),
                job.boot_dir_override.as_deref(),
            );
            let mut slot = lock.lock().unwrap_or_else(|e| e.into_inner());
            slot.in_flight = false;
            slot.sync_count += 1;
            match result {
                Ok(_) => {
                    slot.last_error = None;
                    slot.error_dirty = false;
                }
                Err(error) => {
                    slot.last_error = Some(redacted_detail(&error.to_string()));
                    slot.error_dirty = true;
                }
            }
            cvar.notify_all();
        }
    }

    /// Coalesces a pending boot-partition mirror without blocking the caller.
    pub fn enqueue(
        &self,
        prefix: PathBuf,
        boot_log_file: Option<String>,
        boot_dir_override: Option<PathBuf>,
    ) {
        if self.worker.is_none() {
            let _ = sync_boot_log(&prefix, boot_log_file.as_deref(), boot_dir_override.as_deref());
            return;
        }
        let (lock, cvar) = &*self.shared;
        let mut slot = lock.lock().unwrap_or_else(|e| e.into_inner());
        slot.pending = Some(SyncJob {
            prefix,
            boot_log_file,
            boot_dir_override,
        });
        cvar.notify_one();
    }

    /// Returns a newly observed boot write failure, if any, without blocking.
    pub fn poll_error(&self) -> Option<String> {
        let (lock, _) = &*self.shared;
        let mut slot = lock.lock().unwrap_or_else(|e| e.into_inner());
        if slot.error_dirty {
            slot.error_dirty = false;
            slot.last_error.clone()
        } else {
            None
        }
    }

    /// Blocks until any queued or in-flight boot-partition sync has finished.
    pub fn flush(&self) {
        if self.worker.is_none() {
            return;
        }
        let (lock, cvar) = &*self.shared;
        let mut slot = lock.lock().unwrap_or_else(|e| e.into_inner());
        while slot.pending.is_some() || slot.in_flight {
            slot = cvar.wait(slot).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Number of completed background sync attempts (used in tests).
    pub fn sync_count(&self) -> u64 {
        let (lock, _) = &*self.shared;
        lock.lock().unwrap_or_else(|e| e.into_inner()).sync_count
    }
}

impl Drop for BootLogSyncer {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.shared;
        {
            let mut slot = lock.lock().unwrap_or_else(|e| e.into_inner());
            slot.shutdown = true;
            cvar.notify_all();
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);

    fn temp() -> PathBuf {
        let n = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("gizlet-compat-test-{n}-{seq}"));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn state_round_trips_and_log_is_redacted() {
        let prefix = temp();
        let mut state = State::new("run-1".into(), Mode::Auto, 3);
        save(&prefix, &mut state).unwrap();
        append_event(&prefix, &state, "ssid=private password=secret").unwrap();
        let loaded = load(&prefix).unwrap().unwrap();
        assert_eq!(loaded.run_id, "run-1");
        assert_eq!(loaded.mode, Mode::Auto);
        assert!(loaded.boot_log_file.as_deref().is_some_and(|n| n.starts_with("compat-")));
        let log = fs::read_to_string(log_path(&prefix)).unwrap();
        assert!(log.contains("ssid=[REDACTED]"));
        assert!(log.contains("password=[REDACTED]"));
        // Legacy state.json written with `"mode": "all"` must still deserialize cleanly.
        let legacy: State = serde_json::from_str(
            &serde_json::to_string(&loaded)
                .unwrap()
                .replace("\"mode\":\"auto\"", "\"mode\":\"all\""),
        )
        .unwrap();
        assert_eq!(legacy.mode, Mode::Auto);
        let _ = fs::remove_dir_all(prefix);
    }

    #[test]
    fn boot_log_syncer_mirrors_latest_and_per_run_and_reports_errors() {
        let prefix = temp();
        let boot = temp();
        let mut state = State::new("run-sync".into(), Mode::Auto, 2);
        state.boot_log_file = Some("compat-20261221-161500.log".into());
        save(&prefix, &mut state).unwrap();
        clear_log_data(&prefix, &state).unwrap();
        append_data_log(&prefix, &state, "开始 第一步").unwrap();

        let syncer = BootLogSyncer::new();
        syncer.enqueue(prefix.clone(), state.boot_log_file.clone(), Some(boot.clone()));
        syncer.flush();
        assert!(syncer.poll_error().is_none());
        assert_eq!(syncer.sync_count(), 1);
        assert!(boot.join("diagnostics").join(BOOT_LOG_NAME).is_file());
        assert!(boot.join("diagnostics/compat-20261221-161500.log").is_file());

        // Pointing boot_dir at a regular file must surface a write error instead of swallowing it.
        let bad_boot = prefix.join("not-a-dir");
        fs::write(&bad_boot, b"file").unwrap();
        syncer.enqueue(prefix.clone(), state.boot_log_file.clone(), Some(bad_boot));
        syncer.flush();
        assert!(syncer.poll_error().is_some());
        let data_log = fs::read_to_string(log_path(&prefix)).unwrap();
        assert!(data_log.contains("卡写入失败:"));

        let _ = fs::remove_dir_all(prefix);
        let _ = fs::remove_dir_all(boot);
    }

    #[test]
    fn auto_launch_window_and_handoff_outcome_round_trip() {
        let prefix = temp();
        let mut state = State::new("run-launch".into(), Mode::Auto, 1);
        state.expected_app = Some("io.gizlet.demo".into());
        save(&prefix, &mut state).unwrap();

        assert_eq!(
            auto_launch_window(&prefix, "io.gizlet.demo"),
            Some(Duration::from_secs(AUTO_LAUNCH_DWELL_SECS))
        );
        assert_eq!(auto_launch_window(&prefix, "io.gizlet.other"), None);

        assert!(record_handoff_outcome(&prefix, "io.gizlet.demo", 0, true).unwrap());
        assert!(mark_handoff_return(&prefix, "io.gizlet.demo").unwrap());
        assert_eq!(auto_launch_window(&prefix, "io.gizlet.demo"), None);

        let loaded = load(&prefix).unwrap().unwrap();
        assert_eq!(loaded.handoff_exit_code, Some(0));
        assert!(loaded.handoff_auto_ended);
        assert!(loaded.handoff_returned);

        let _ = fs::remove_dir_all(prefix);
    }

    #[test]
    fn save_snapshot_includes_compatibility_summary_and_log() {
        let prefix = temp();
        let boot = temp();
        let mut state = State::new("run-snap".into(), Mode::Auto, 2);
        state.steps.push(StepResult {
            name: "设置 → 显示".into(),
            phase: "auto".into(),
            status: "passed".into(),
            detail: "亮度正常".into(),
            started_at: "t0".into(),
            ended_at: Some("t1".into()),
            duration_ms: 420,
            expected: String::new(),
            actual: String::new(),
        });
        save(&prefix, &mut state).unwrap();
        clear_log_data(&prefix, &state).unwrap();
        append_data_log(&prefix, &state, "完成 设置 → 显示").unwrap();

        let report = crate::diagnostics::report::simulated_report();
        let saved = crate::diagnostics::report::save_snapshot(&report, &prefix, Some(&boot)).unwrap();
        let hw_text = fs::read_to_string(&saved.data_path).unwrap();
        assert!(hw_text.contains("== Compatibility Test"));
        assert!(hw_text.contains("run_id=run-snap"));
        assert!(hw_text.contains("设置 → 显示"));
        assert!(boot.join("diagnostics").join(BOOT_LOG_NAME).is_file());

        let _ = fs::remove_dir_all(prefix);
        let _ = fs::remove_dir_all(boot);
    }
}
