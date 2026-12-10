//! Sends recorded ATVV 16 kHz mono WAV buffers to the built-in AI gateway (`/v1/audio/transcriptions`).

use super::adpcm::{encode_wav_mono, TARGET_SAMPLE_RATE};
use serde::Deserialize;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DictationError {
    pub code: String,
    pub message: String,
}

#[derive(Deserialize)]
struct SuccessBody {
    text: String,
}

#[derive(Deserialize)]
struct ErrorProblem {
    code: String,
    message: String,
}

#[derive(Deserialize)]
struct ErrorEnvelope {
    error: ErrorProblem,
}

pub fn transcriptions_url(base_url: &str) -> String {
    format!("{}/audio/transcriptions", base_url.trim_end_matches('/'))
}

pub fn build_multipart_wav_body(wav: &[u8], boundary: &str) -> Vec<u8> {
    let mut body = Vec::with_capacity(wav.len() + 256);
    body.extend_from_slice(
        format!(
            "--{boundary}\r\n\
             Content-Disposition: form-data; name=\"model\"\r\n\r\n\
             whisper-1\r\n\
             --{boundary}\r\n\
             Content-Disposition: form-data; name=\"file\"; filename=\"speech.wav\"\r\n\
             Content-Type: audio/wav\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(wav);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

pub fn parse_transcription_response(status: u16, body: &[u8]) -> Result<String, DictationError> {
    if (200..300).contains(&status) {
        if let Ok(parsed) = serde_json::from_slice::<SuccessBody>(body) {
            return Ok(parsed.text.trim().to_string());
        }
        let plain = String::from_utf8_lossy(body).trim().to_string();
        return Ok(plain);
    }
    if let Ok(env) = serde_json::from_slice::<ErrorEnvelope>(body) {
        return Err(DictationError {
            code: env.error.code,
            message: env.error.message,
        });
    }
    Err(DictationError {
        code: "transcription_failed".into(),
        message: format!("HTTP {status}"),
    })
}

/// Synchronously posts mono 16 kHz PCM samples to `{base_url}/audio/transcriptions`.
pub fn transcribe_samples(base_url: &str, samples: &[i16]) -> Result<String, DictationError> {
    crate::ai::gateway::install_tls();
    let wav = encode_wav_mono(samples, TARGET_SAMPLE_RATE);
    let boundary = format!("----gizlet-atvv-{}", std::process::id());
    let payload = build_multipart_wav_body(&wav, &boundary);
    let url = transcriptions_url(base_url);

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| DictationError { code: "runtime".into(), message: e.to_string() })?;

    rt.block_on(async move {
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| DictationError { code: "client".into(), message: e.to_string() })?;

        let resp = client
            .post(url)
            .header("content-type", format!("multipart/form-data; boundary={boundary}"))
            .body(payload)
            .send()
            .await
            .map_err(|e| DictationError { code: "offline".into(), message: e.to_string() })?;

        let status = resp.status().as_u16();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| DictationError { code: "offline".into(), message: e.to_string() })?;
        parse_transcription_response(status, &bytes)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn posts_multipart_wav_and_parses_result_and_errors() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = std::thread::spawn(move || {
            for idx in 0..2 {
                let (mut sock, _) = listener.accept().unwrap();
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut content_len = None;
                let mut header_end = None;
                loop {
                    let n = sock.read(&mut tmp).unwrap();
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none() {
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            let h_end = pos + 4;
                            header_end = Some(h_end);
                            let hdr = String::from_utf8_lossy(&buf[..h_end]);
                            for line in hdr.lines() {
                                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                                    content_len = v.trim().parse::<usize>().ok();
                                }
                            }
                        }
                    }
                    if let (Some(h_end), Some(len)) = (header_end, content_len) {
                        if buf.len() >= h_end + len {
                            break;
                        }
                    }
                }
                let raw = String::from_utf8_lossy(&buf);
                assert!(raw.contains("POST /v1/audio/transcriptions"));
                assert!(raw.contains("Content-Type: audio/wav"));
                assert!(raw.contains("RIFF"));

                let (status, json) = if idx == 0 {
                    ("200 OK", r#"{"text":"  超级马里奥  "}"#)
                } else {
                    ("403 Forbidden", r#"{"error":{"code":"ai_disabled","message":"AI off"}}"#)
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
                    json.len()
                );
                sock.write_all(resp.as_bytes()).unwrap();
            }
        });

        let base = format!("http://{addr}/v1");
        let text = transcribe_samples(&base, &[0i16; 320]).unwrap();
        assert_eq!(text, "超级马里奥");

        let err = transcribe_samples(&base, &[0i16; 320]).unwrap_err();
        assert_eq!(err.code, "ai_disabled");
        assert_eq!(err.message, "AI off");
        srv.join().unwrap();
    }
}
