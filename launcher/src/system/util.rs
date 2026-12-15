use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[cfg(unix)]
fn set_nonblocking(fd: libc::c_int) {
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags >= 0 {
            let _ = libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
}

#[cfg(unix)]
fn drain_nonblocking(file: &mut impl Read, buf: &mut Vec<u8>) -> bool {
    let mut chunk = [0u8; 16 * 1024];
    loop {
        match file.read(&mut chunk) {
            Ok(0) => return false, // EOF
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return true,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return false,
        }
    }
}

/// Runs `program args` and returns `(status, stdout, stderr)` when it exits
/// within `limit`; a hung tool is killed. On Unix, a single `poll(2)` loop
/// (plus Linux `pidfd_open`) drains both pipes and detects child exit with
/// zero helper threads and zero 20 ms polling sleep.
#[cfg(unix)]
pub fn run_status_for(
    limit: Duration,
    program: &str,
    args: &[&str],
) -> Result<(std::process::ExitStatus, String, String), String> {
    use std::os::fd::AsRawFd;

    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{program}: {e}"))?;

    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    if let Some(ref f) = stdout {
        set_nonblocking(f.as_raw_fd());
    }
    if let Some(ref f) = stderr {
        set_nonblocking(f.as_raw_fd());
    }

    #[cfg(target_os = "linux")]
    struct PidFd(libc::c_int);
    #[cfg(target_os = "linux")]
    impl Drop for PidFd {
        fn drop(&mut self) {
            if self.0 >= 0 {
                unsafe { libc::close(self.0) };
            }
        }
    }
    #[cfg(target_os = "linux")]
    let mut pidfd = {
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, child.id() as libc::pid_t, 0 as libc::c_uint) };
        if fd >= 0 {
            Some(PidFd(fd as libc::c_int))
        } else {
            None
        }
    };

    let mut out_bytes = Vec::new();
    let mut err_bytes = Vec::new();
    let mut exit_status = None;
    let deadline = Instant::now() + limit;

    while stdout.is_some() || stderr.is_some() || exit_status.is_none() {
        let now = Instant::now();
        if now >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{program} did not finish in {} s", limit.as_secs()));
        }
        let rem_ms = deadline.saturating_duration_since(now).as_millis().min(i32::MAX as u128) as i32;

        let mut fds = [libc::pollfd { fd: -1, events: 0, revents: 0 }; 3];
        let mut nfds: usize = 0;
        let out_idx = stdout.as_ref().map(|f| {
            let i = nfds;
            fds[i] = libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            nfds += 1;
            i
        });
        let err_idx = stderr.as_ref().map(|f| {
            let i = nfds;
            fds[i] = libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            nfds += 1;
            i
        });
        #[cfg(target_os = "linux")]
        let pid_idx = if exit_status.is_none() {
            pidfd.as_ref().map(|p| {
                let i = nfds;
                fds[i] = libc::pollfd { fd: p.0, events: libc::POLLIN, revents: 0 };
                nfds += 1;
                i
            })
        } else {
            None
        };
        #[cfg(not(target_os = "linux"))]
        let pid_idx: Option<usize> = None;

        let timeout = if nfds == 0 {
            // Non-Linux fallback once both pipes reached EOF before child exit reaped.
            rem_ms.min(5).max(1)
        } else if exit_status.is_none() && pid_idx.is_none() {
            rem_ms.min(20).max(1)
        } else {
            rem_ms.max(1)
        };

        if nfds > 0 {
            let rc = unsafe { libc::poll(fds.as_mut_ptr(), nfds as libc::nfds_t, timeout) };
            if rc < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
            }
        } else {
            std::thread::sleep(Duration::from_millis(timeout as u64));
        }

        if let Some(i) = out_idx {
            if fds[i].revents != 0 {
                if let Some(ref mut f) = stdout {
                    if !drain_nonblocking(f, &mut out_bytes) {
                        stdout = None;
                    }
                }
            }
        }
        if let Some(i) = err_idx {
            if fds[i].revents != 0 {
                if let Some(ref mut f) = stderr {
                    if !drain_nonblocking(f, &mut err_bytes) {
                        stderr = None;
                    }
                }
            }
        }
        let check_exit = exit_status.is_none()
            && (pid_idx.is_some_and(|i| fds[i].revents != 0)
                || pid_idx.is_none()
                || (stdout.is_none() && stderr.is_none()));
        if check_exit {
            match child.try_wait() {
                Ok(Some(status)) => {
                    exit_status = Some(status);
                    #[cfg(target_os = "linux")]
                    {
                        pidfd = None;
                    }
                    // Drain any remaining buffered bytes after child exit before closing.
                    if let Some(ref mut f) = stdout {
                        if !drain_nonblocking(f, &mut out_bytes) {
                            stdout = None;
                        }
                    }
                    if let Some(ref mut f) = stderr {
                        if !drain_nonblocking(f, &mut err_bytes) {
                            stderr = None;
                        }
                    }
                }
                Ok(None) => {}
                Err(e) => return Err(format!("{program}: {e}")),
            }
        }
    }

    let status = exit_status.unwrap();
    let out = String::from_utf8_lossy(&out_bytes).into_owned();
    let err = String::from_utf8_lossy(&err_bytes).into_owned();
    Ok((status, out, err))
}

#[cfg(not(unix))]
pub fn run_status_for(
    limit: Duration,
    program: &str,
    args: &[&str],
) -> Result<(std::process::ExitStatus, String, String), String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{program}: {e}"))?;
    let drain = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut text = String::new();
            if let Some(mut p) = pipe {
                let mut bytes = Vec::new();
                let _ = p.read_to_end(&mut bytes);
                text = String::from_utf8_lossy(&bytes).into_owned();
            }
            text
        })
    };
    let out = drain(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let err = drain(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() < limit => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{program} did not finish in {} s", limit.as_secs()));
            }
            Err(e) => return Err(format!("{program}: {e}")),
        }
    };
    let out = out.join().unwrap_or_default();
    let err = err.join().unwrap_or_default();
    Ok((status, out, err))
}

/// Runs `program args` and returns its stdout when it exits successfully
/// within `limit`; a hung tool is killed.
pub fn run_for(limit: Duration, program: &str, args: &[&str]) -> Result<String, String> {
    let (status, out, err) = run_status_for(limit, program, args)?;
    if status.success() {
        return Ok(out);
    }
    let msg = strip_ansi(if err.trim().is_empty() { out.trim() } else { err.trim() });
    Err(if msg.is_empty() { format!("{program} failed ({status})") } else { msg })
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

/// Removes terminal escape sequences.
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// Splits a table row on runs of two or more spaces.
#[allow(dead_code)]
pub fn columns(line: &str) -> Vec<String> {
    line.split("  ").map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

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
