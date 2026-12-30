//! Settings → Gizlet Account's test: a streamed chat reply and speech through
//! the running gateway, as an app would ask for them, with gizlet.io's test
//! model, which costs nothing. It checks the gateway, the official site or
//! mirror and the session; the Launcher then plays the speech on the speaker.

use super::message;
use gizlet_base::names::{BASE_URL, TEST_MODEL};
use gizlet_base::settings::Language;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// 16-bit PCM samples to play, interleaved when there are several channels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clip {
    pub rate: u32,
    pub channels: u16,
    pub samples: Vec<i16>,
}

/// The samples of a 16-bit PCM WAV file.
pub fn parse_wav(bytes: &[u8]) -> Option<Clip> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let u16_at = |at: usize| Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?));
    let u32_at = |at: usize| Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    let (mut format, mut data) = (None, None);
    let mut at = 12;
    while at + 8 <= bytes.len() {
        let size = u32_at(at + 4)? as usize;
        let body = at + 8;
        match &bytes[at..at + 4] {
            b"fmt " => format = Some((u16_at(body)?, u16_at(body + 2)?, u32_at(body + 4)?, u16_at(body + 14)?)),
            b"data" => data = Some(bytes.get(body..body + size.min(bytes.len() - body))?),
            _ => {}
        }
        at = body + size + size % 2;
    }
    let (encoding, channels, rate, bits) = format?;
    if encoding != 1 || bits != 16 || channels == 0 || rate == 0 {
        return None;
    }
    let samples: Vec<i16> = data?.as_chunks::<2>().0.iter().map(|pair| i16::from_le_bytes(*pair)).collect();
    (!samples.is_empty()).then_some(Clip { rate, channels, samples })
}

/// The text of a streamed chat reply, if it ended with `[DONE]`.
fn streamed_reply(sse: &str) -> Option<String> {
    let mut text = String::new();
    let mut done = false;
    for data in sse.lines().filter_map(|line| line.strip_prefix("data:")).map(str::trim) {
        if data == "[DONE]" {
            done = true;
            continue;
        }
        let chunk: serde_json::Value = serde_json::from_str(data).ok()?;
        text.push_str(chunk.pointer("/choices/0/delta/content").and_then(|c| c.as_str()).unwrap_or_default());
    }
    (done && !text.is_empty()).then_some(text)
}

/// Runs the test; the speech to play, or why it failed, in `lang`.
pub fn run(lang: Language) -> Result<Clip, String> {
    let chat = format!(r#"{{"model":"{TEST_MODEL}","stream":true,"messages":[{{"role":"user","content":"Hello"}}]}}"#);
    let reply = post("/chat/completions", &chat, lang)?;
    streamed_reply(&String::from_utf8_lossy(&reply)).ok_or_else(|| message("test_incomplete", lang, "", 0))?;
    let speech = format!(r#"{{"model":"{TEST_MODEL}","input":"Hello","voice":"gizlet","response_format":"wav"}}"#);
    let audio = post("/audio/speech", &speech, lang)?;
    parse_wav(&audio).ok_or_else(|| message("test_incomplete", lang, "", 0))
}

/// POSTs `body` to the gateway as an app would: its answer, or what went wrong.
fn post(path: &str, body: &str, lang: Language) -> Result<Vec<u8>, String> {
    let out = unique_temp("answer");
    let mut curl = Command::new("curl");
    gizlet_base::process::isolate_child(&mut curl);
    curl.args(["-q", "-sS", "--proto", "=http", "--connect-timeout", "5", "--max-time", "90", "-o"])
        .arg(&out)
        .args(["-w", "%{http_code}", "-H", "content-type: application/json", "-H", "authorization: Bearer gizlet", "--data-binary", "@-"])
        .arg(format!("{BASE_URL}{path}"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let result = (|| {
        let mut child = curl.spawn().map_err(|e| format!("curl: {e}"))?;
        child.stdin.take().map(|mut stdin| stdin.write_all(body.as_bytes()));
        let output = child.wait_with_output().map_err(|e| format!("curl: {e}"))?;
        match output.status.code() {
            Some(0) => {}
            Some(7) => return Err(message("gateway_down", lang, "", 0)),
            Some(28) => return Err(message("test_timeout", lang, "", 0)),
            _ => return Err(String::from_utf8_lossy(&output.stderr).trim().to_string()),
        }
        let status: u16 = String::from_utf8_lossy(&output.stdout).trim().parse().unwrap_or(0);
        let answer = std::fs::read(&out).unwrap_or_default();
        if status == 200 {
            return Ok(answer);
        }
        // The gateway's errors say what is wrong in the profile's language.
        let said = serde_json::from_slice::<serde_json::Value>(&answer)
            .ok()
            .and_then(|v| v.pointer("/error/message").and_then(|m| m.as_str()).map(str::to_string));
        Err(said.unwrap_or_else(|| message("upstream_error", lang, "", status)))
    })();
    let _ = std::fs::remove_file(&out);
    result
}

fn unique_temp(what: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    std::env::temp_dir().join(format!("gizlet-ai-test-{}-{nanos}.{what}", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav(channels: u16, bits: u16, samples: &[i16]) -> Vec<u8> {
        let data: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&16_000u32.to_le_bytes());
        out.extend_from_slice(&(16_000u32 * 2 * channels as u32).to_le_bytes());
        out.extend_from_slice(&(2 * channels).to_le_bytes());
        out.extend_from_slice(&bits.to_le_bytes());
        out.extend_from_slice(b"LIST\x03\x00\x00\x00abc\x00");
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&data);
        out
    }

    #[test]
    fn reads_16_bit_pcm_and_skips_other_chunks() {
        assert_eq!(parse_wav(&wav(1, 16, &[1, -2, 3])), Some(Clip { rate: 16_000, channels: 1, samples: vec![1, -2, 3] }));
        assert_eq!(parse_wav(&wav(1, 8, &[1, 2])), None, "only 16-bit");
        assert_eq!(parse_wav(b"RIFF\0\0\0\0WAVE"), None);
        assert_eq!(parse_wav(b"{\"error\":{}}"), None);
    }

    #[test]
    fn reads_a_streamed_reply_only_when_it_ends() {
        let sse = "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"\"}}]}\n\n\
                   data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\n\n\
                   data: {\"choices\":[{\"delta\":{\"content\":\" there\"}}]}\n\n";
        assert_eq!(streamed_reply(sse), None, "no [DONE]");
        assert_eq!(streamed_reply(&format!("{sse}data: [DONE]\n\n")).as_deref(), Some("Hello there"));
    }
}
