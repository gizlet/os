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

#[derive(Deserialize)]
struct ModelEntry {
    id: String,
    #[serde(default)]
    types: Vec<String>,
}

#[derive(Deserialize)]
struct ModelsList {
    #[serde(default)]
    data: Vec<ModelEntry>,
}

pub fn models_url(base_url: &str) -> String {
    format!("{}/models", base_url.trim_end_matches('/'))
}

pub fn transcriptions_url(base_url: &str) -> String {
    format!("{}/audio/transcriptions", base_url.trim_end_matches('/'))
}

/// Selects an available transcription model from `/v1/models`, preferring
/// dedicated non-test transcription models (e.g. `openai/whisper-1`) and skipping
/// the synthetic stub `gizlet/test`.
pub fn select_transcription_model(body: &[u8]) -> Result<String, DictationError> {
    let list: ModelsList = serde_json::from_slice(body).map_err(|_| DictationError {
        code: "invalid_models".into(),
        message: "invalid /v1/models response".into(),
    })?;
    let candidates: Vec<&ModelEntry> = list
        .data
        .iter()
        .filter(|m| {
            m.id != gizlet_base::names::TEST_MODEL
                && m.types.iter().any(|t| t == "transcription")
        })
        .collect();
    let preferred = candidates
        .iter()
        .find(|m| {
            m.types.len() == 1
                || m.id.contains("whisper")
                || m.id.contains("transcri")
        })
        .or_else(|| candidates.first());
    preferred
        .map(|m| m.id.clone())
        .ok_or_else(|| DictationError {
            code: "no_transcription_model".into(),
            message: "no transcription model configured".into(),
        })
}

pub fn build_multipart_wav_body(wav: &[u8], boundary: &str, model: &str) -> Vec<u8> {
    let mut body = Vec::with_capacity(wav.len() + 256);
    body.extend_from_slice(
        format!(
            "--{boundary}\r\n\
             Content-Disposition: form-data; name=\"model\"\r\n\r\n\
             {model}\r\n\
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

fn parse_error_response(status: u16, body: &[u8], fallback_code: &str) -> DictationError {
    if let Ok(env) = serde_json::from_slice::<ErrorEnvelope>(body) {
        return DictationError {
            code: env.error.code,
            message: env.error.message,
        };
    }
    DictationError {
        code: fallback_code.into(),
        message: format!("HTTP {status}"),
    }
}

pub fn parse_transcription_response(status: u16, body: &[u8]) -> Result<String, DictationError> {
    if (200..300).contains(&status) {
        if let Ok(parsed) = serde_json::from_slice::<SuccessBody>(body) {
            return Ok(parsed.text.trim().to_string());
        }
        let plain = String::from_utf8_lossy(body).trim().to_string();
        return Ok(plain);
    }
    Err(parse_error_response(status, body, "transcription_failed"))
}

/// Synchronously discovers an available transcription model via `GET {base_url}/models`
/// and posts mono 16 kHz PCM samples to `{base_url}/audio/transcriptions`.
pub fn transcribe_samples(base_url: &str, samples: &[i16]) -> Result<String, DictationError> {
    gizlet_base::http::install_tls();
    let wav = encode_wav_mono(samples, TARGET_SAMPLE_RATE);
    let boundary = format!("----gizlet-atvv-{}", std::process::id());
    let models_endpoint = models_url(base_url);
    let transcribe_endpoint = transcriptions_url(base_url);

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

        let models_resp = client
            .get(models_endpoint)
            .send()
            .await
            .map_err(|e| DictationError { code: "offline".into(), message: e.to_string() })?;
        let models_status = models_resp.status().as_u16();
        let models_bytes = models_resp
            .bytes()
            .await
            .map_err(|e| DictationError { code: "offline".into(), message: e.to_string() })?;
        if !(200..300).contains(&models_status) {
            return Err(parse_error_response(models_status, &models_bytes, "models_failed"));
        }
        let model = select_transcription_model(&models_bytes)?;
        let payload = build_multipart_wav_body(&wav, &boundary, &model);

        let resp = client
            .post(transcribe_endpoint)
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

    fn read_http_request(sock: &mut std::net::TcpStream) -> String {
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
            if let Some(h_end) = header_end {
                if buf.len() >= h_end + content_len.unwrap_or(0) {
                    break;
                }
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    }

    #[test]
    fn selects_provider_qualified_transcription_model_and_skips_test_model() {
        let catalog = serde_json::json!({
            "object": "list",
            "data": [
                { "id": "gizlet/test", "types": ["chat", "speech", "transcription"] },
                { "id": "openai/gpt-4o-mini", "types": ["chat"] },
                { "id": "google/gemini-2.5-flash", "types": ["chat", "transcription"] },
                { "id": "openai/gpt-4o-transcribe", "types": ["transcription"] }
            ]
        });
        assert_eq!(
            select_transcription_model(catalog.to_string().as_bytes()).unwrap(),
            "openai/gpt-4o-transcribe"
        );

        let fallback = serde_json::json!({
            "object": "list",
            "data": [
                { "id": "gizlet/test", "types": ["chat", "speech", "transcription"] },
                { "id": "google/gemini-2.5-flash", "types": ["chat", "transcription"] }
            ]
        });
        assert_eq!(
            select_transcription_model(fallback.to_string().as_bytes()).unwrap(),
            "google/gemini-2.5-flash"
        );

        let test_only = serde_json::json!({
            "object": "list",
            "data": [
                { "id": "gizlet/test", "types": ["chat", "speech", "transcription"] }
            ]
        });
        assert_eq!(
            select_transcription_model(test_only.to_string().as_bytes()).unwrap_err().code,
            "no_transcription_model"
        );
    }

    #[test]
    fn posts_multipart_wav_and_parses_result_and_errors() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = std::thread::spawn(move || {
            for idx in 0..4 {
                let (mut sock, _) = listener.accept().unwrap();
                let raw = read_http_request(&mut sock);
                let (status, json) = if raw.starts_with("GET /v1/models ") {
                    (
                        "200 OK",
                        r#"{"object":"list","data":[{"id":"gizlet/test","types":["chat","speech","transcription"]},{"id":"openai/gpt-4o-transcribe","types":["transcription"]}]}"#,
                    )
                } else {
                    assert!(raw.contains("POST /v1/audio/transcriptions"));
                    assert!(raw.contains("openai/gpt-4o-transcribe"));
                    assert!(!raw.contains("\r\n\r\nwhisper-1\r\n"));
                    assert!(raw.contains("Content-Type: audio/wav"));
                    assert!(raw.contains("RIFF"));
                    if idx < 2 {
                        ("200 OK", r#"{"text":"  超级马里奥  "}"#)
                    } else {
                        ("403 Forbidden", r#"{"error":{"code":"ai_disabled","message":"AI off"}}"#)
                    }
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
