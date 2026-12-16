use gizlet_launcher::process::{self, StdinMode};
use std::time::Duration;

#[cfg_attr(not(target_os = "linux"), allow(unused_imports))]
pub use gizlet_launcher::process::strip_ansi;

/// Runs `program args` and returns `(status, stdout, stderr)` when it exits
/// within `limit`; a hung tool (and its process group) is killed.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn run_status_for(
    limit: Duration,
    program: &str,
    args: &[&str],
) -> Result<(std::process::ExitStatus, String, String), String> {
    process::run_status_for(limit, program, args)
}

/// Runs `program args` and returns its stdout when it exits successfully
/// within `limit`; a hung tool (and its process group) is killed.
pub fn run_for(limit: Duration, program: &str, args: &[&str]) -> Result<String, String> {
    process::run_for_with(
        limit,
        program,
        args,
        StdinMode::Null,
        process::current_tracker().as_deref(),
    )
}

/// Like [`run_for`], but connects stdin to an immediately closed pipe at EOF
/// instead of `/dev/null` (required for BlueZ `btmgmt`, whose `epoll_ctl` on
/// `/dev/null` fails with `EPERM` and leaves it stuck in `epoll_wait`).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn run_for_eof_stdin(limit: Duration, program: &str, args: &[&str]) -> Result<String, String> {
    process::run_for_with(
        limit,
        program,
        args,
        StdinMode::EofPipe,
        process::current_tracker().as_deref(),
    )
}

pub fn run(program: &str, args: &[&str]) -> Result<String, String> {
    run_for(Duration::from_secs(10), program, args)
}

#[allow(dead_code)]
pub fn on_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|dir| dir.join(program).is_file()))
        .unwrap_or(false)
}

/// Splits a table row on runs of two or more spaces.
#[allow(dead_code)]
pub fn columns(line: &str) -> Vec<String> {
    line.split("  ").map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn strips_ansi_and_splits_columns() {
        assert_eq!(strip_ansi("\u{1b}[1;90m>\u{1b}[0m Home"), "> Home");
        assert_eq!(columns("    Home Net        psk      ****"), ["Home Net", "psk", "****"]);
    }

    #[cfg(unix)]
    #[test]
    fn reads_output_larger_than_a_pipe() {
        // 1 MiB on stdout and on stderr, far over a 64 KiB pipe buffer.
        let script = "head -c 1048576 /dev/zero; head -c 1048576 /dev/zero >&2";
        let out = run_for(Duration::from_secs(10), "sh", &["-c", script]).unwrap();
        assert_eq!(out.len(), 1 << 20);
    }

    #[cfg(unix)]
    #[test]
    fn kills_a_hung_command() {
        let started = Instant::now();
        assert!(run_for(Duration::from_millis(200), "sleep", &["5"]).is_err());
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(run("echo", &["hi"]).unwrap(), "hi\n");
    }

    #[cfg(unix)]
    #[test]
    fn run_status_for_preserves_exit_code_and_bounds_hangs() {
        let (status, out, err) =
            run_status_for(Duration::from_secs(5), "sh", &["-c", "echo ok; echo cable_attached >&2; exit 4"])
                .unwrap();
        assert_eq!(status.code(), Some(4));
        assert_eq!(out.trim(), "ok");
        assert_eq!(err.trim(), "cable_attached");

        let started = Instant::now();
        assert!(run_status_for(Duration::from_millis(200), "sleep", &["5"]).is_err());
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
