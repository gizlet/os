//! Carries IPP requests to printers on the network with curl, over TLS for
//! `ipps://` addresses.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

/// The HTTP URL for an `ipp://` or `ipps://` printer URI, with IPP's port 631 when it names none.
pub fn http_url(uri: &str) -> Result<String, String> {
    let (scheme, rest) = uri.split_once("://").ok_or_else(|| format!("{uri} is not an ipp:// or ipps:// address"))?;
    let http = match scheme.to_ascii_lowercase().as_str() {
        "ipp" => "http",
        "ipps" => "https",
        _ => return Err(format!("{uri} is not an ipp:// or ipps:// address")),
    };
    let (authority, path) = match rest.find('/') {
        Some(at) => (&rest[..at], &rest[at..]),
        None => (rest, "/"),
    };
    if authority.is_empty() || authority.contains('@') || authority.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(format!("{uri} names no printer"));
    }
    let has_port = match authority.rfind(']') {
        Some(close) => authority[close..].contains(':'),
        None => authority.contains(':'),
    };
    let port = if has_port { "" } else { ":631" };
    Ok(format!("{http}://{authority}{port}{path}"))
}

/// The options every request to a printer takes: printers sign their own
/// certificates, so `ipps://` encrypts without checking them.
fn curl() -> Command {
    let mut command = Command::new("curl");
    command.args(["-q", "-sS", "--fail", "--insecure", "--noproxy", "*", "-H", "Content-Type: application/ipp", "-H", "Expect:"]);
    gizlet_base::process::isolate_child(&mut command);
    command
}

fn curl_error(uri: &str, stderr: &[u8]) -> String {
    let error = String::from_utf8_lossy(stderr);
    let error = error.trim().trim_start_matches("curl: ").trim_start_matches(|c: char| c == '(' || c.is_ascii_digit() || c == ')').trim();
    if error.is_empty() { format!("{uri} did not answer") } else { error.to_string() }
}

/// Posts an IPP request to a printer and returns the response body.
pub fn remote(uri: &str, body: &[u8], timeout: Duration) -> Result<Vec<u8>, String> {
    let url = http_url(uri)?;
    let seconds = timeout.as_secs().max(1).to_string();
    let mut child = curl()
        .args(["--connect-timeout", &seconds, "--max-time", &seconds, "--data-binary", "@-", "--", &url])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run curl: {e}"))?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let body = body.to_vec();
    let writer = std::thread::spawn(move || stdin.write_all(&body));
    let output = child.wait_with_output().map_err(|e| format!("curl: {e}"))?;
    let _ = writer.join();
    if !output.status.success() {
        return Err(curl_error(uri, &output.stderr));
    }
    Ok(output.stdout)
}

/// Why a job did not reach its printer.
#[derive(Debug, PartialEq)]
pub enum SendError {
    Canceled,
    /// The printer did not answer: off, asleep or out of reach. It did not
    /// get the whole request, so trying again cannot print twice.
    Unreachable(String),
    /// The whole request went out but no answer came back: the printer may
    /// have accepted the job.
    Uncertain(String),
    Failed(String),
}

/// Posts the request in `file`, an IPP header and its document, with its
/// length, and returns the response body. `canceled` is asked every 200 ms;
/// a stalled upload ends after a minute.
pub fn post_file(uri: &str, file: &Path, canceled: &dyn Fn() -> bool) -> Result<Vec<u8>, SendError> {
    let url = http_url(uri).map_err(SendError::Failed)?;
    let size = std::fs::metadata(file).map_err(|e| SendError::Failed(e.to_string()))?.len();
    let answer = file.with_extension("answer");
    let _ = std::fs::remove_file(&answer);
    // The answer goes to a file and stdout says how much of the request went out.
    let mut child = curl()
        .args(["--connect-timeout", "15", "--speed-limit", "1", "--speed-time", "60", "-X", "POST", "-w", "%{size_upload}", "-o"])
        .arg(&answer)
        .arg("-T")
        .arg(file)
        .args(["--", &url])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| SendError::Failed(format!("cannot run curl: {e}")))?;
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let out = std::thread::spawn(move || {
        let mut data = Vec::new();
        let _ = std::io::Read::read_to_end(&mut stdout, &mut data);
        data
    });
    let err = std::thread::spawn(move || {
        let mut data = Vec::new();
        let _ = std::io::Read::read_to_end(&mut stderr, &mut data);
        data
    });
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if canceled() => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(SendError::Canceled);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(200)),
            Err(e) => return Err(SendError::Failed(e.to_string())),
        }
    };
    let uploaded: u64 = String::from_utf8_lossy(&out.join().unwrap_or_default()).trim().parse().unwrap_or(0);
    let stderr = err.join().unwrap_or_default();
    let body = std::fs::read(&answer).unwrap_or_default();
    let _ = std::fs::remove_file(&answer);
    match status.code() {
        Some(0) => Ok(body),
        // Not resolved, no connection, timed out, TLS failed, or no or a broken answer.
        Some(6 | 7 | 28 | 35 | 52 | 55 | 56) if uploaded >= size => Err(SendError::Uncertain(curl_error(uri, &stderr))),
        Some(6 | 7 | 28 | 35 | 52 | 55 | 56) => Err(SendError::Unreachable(curl_error(uri, &stderr))),
        _ => Err(SendError::Failed(curl_error(uri, &stderr))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn printer_uris_become_http_urls_on_ipps_port() {
        assert_eq!(http_url("ipp://NPIC574FF.local/ipp/print").unwrap(), "http://NPIC574FF.local:631/ipp/print");
        assert_eq!(http_url("ipps://printer.local:443/ipp/print").unwrap(), "https://printer.local:443/ipp/print");
        assert_eq!(http_url("IPPS://[fe80::1]/ipp").unwrap(), "https://[fe80::1]:631/ipp");
        assert_eq!(http_url("ipp://[fe80::1]:8631").unwrap(), "http://[fe80::1]:8631/");
        assert!(http_url("http://printer/ipp").is_err());
        assert!(http_url("ipp:///ipp").is_err());
        assert!(http_url("ipp://user@printer/ipp").is_err());
    }

}
