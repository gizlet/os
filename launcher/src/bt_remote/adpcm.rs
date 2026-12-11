//! ATVV (Android TV Voice) protocol constants, IMA-ADPCM decoder, resampling and WAV writer.

pub const ATVV_SERVICE_UUID: &str = "ab5e0001-5a21-4f05-bc7d-af01f617b664";
pub const ATVV_TX_UUID: &str = "ab5e0002-5a21-4f05-bc7d-af01f617b664";
pub const ATVV_RX_UUID: &str = "ab5e0003-5a21-4f05-bc7d-af01f617b664";
pub const ATVV_CTL_UUID: &str = "ab5e0004-5a21-4f05-bc7d-af01f617b664";

// Commands written to TX (AB5E0002)
pub const CMD_GET_CAPS: u8 = 0x0A;
pub const CMD_MIC_OPEN: u8 = 0x0C;
pub const CMD_MIC_CLOSE: u8 = 0x0D;
pub const CMD_MIC_EXTEND: u8 = 0x0E;

// Notifications received on CTL (AB5E0004)
pub const CTL_AUDIO_STOP: u8 = 0x00;
pub const CTL_AUDIO_START: u8 = 0x04;
pub const CTL_START_SEARCH: u8 = 0x08;
pub const CTL_CAPS_RESP: u8 = 0x0B;
pub const CTL_MIC_OPEN_ERROR: u8 = 0x0C;

// Codec flags
pub const CODEC_ADPCM_8K: u16 = 0x0001;
pub const CODEC_ADPCM_16K: u16 = 0x0002;

pub const TARGET_SAMPLE_RATE: u32 = 16_000;
pub const DEFAULT_FRAME_BYTES: usize = 134; // 6-byte header + 128-byte ADPCM = 256 samples (16 ms @ 16 kHz)
pub const HEADER_BYTES: usize = 6;

static INDEX_TABLE: [i32; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];

static STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493, 10442,
    11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AtvvCaps {
    pub ver_major: u8,
    pub ver_minor: u8,
    pub codecs: u16,
    pub frame_bytes: usize,
    pub packet_bytes: usize,
}

impl Default for AtvvCaps {
    fn default() -> Self {
        Self {
            ver_major: 1,
            ver_minor: 0,
            codecs: CODEC_ADPCM_16K | CODEC_ADPCM_8K,
            frame_bytes: DEFAULT_FRAME_BYTES,
            packet_bytes: 20,
        }
    }
}

impl AtvvCaps {
    pub fn preferred_codec(&self) -> u16 {
        if self.codecs & CODEC_ADPCM_16K != 0 {
            CODEC_ADPCM_16K
        } else if self.codecs & CODEC_ADPCM_8K != 0 {
            CODEC_ADPCM_8K
        } else {
            CODEC_ADPCM_16K
        }
    }

    pub fn sample_rate(&self) -> u32 {
        if self.preferred_codec() == CODEC_ADPCM_8K { 8_000 } else { 16_000 }
    }

    pub fn mic_open_cmd(&self) -> Vec<u8> {
        // ATVV encodes the selected codec as a two-byte big-endian bitmask: [0x0C, codec_hi, codec_lo].
        let [hi, lo] = self.preferred_codec().to_be_bytes();
        vec![CMD_MIC_OPEN, hi, lo]
    }

    pub fn mic_close_cmd(&self) -> Vec<u8> {
        if self.ver_major >= 1 {
            vec![CMD_MIC_CLOSE, 0x00]
        } else {
            vec![CMD_MIC_CLOSE]
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CtlEvent {
    StartSearch,
    AudioStart { stream_id: u8, codec: u16 },
    AudioStop { reason: u8 },
    CapsResp(AtvvCaps),
    MicOpenError(u8),
    Unknown(Vec<u8>),
}

pub fn get_caps_cmd() -> [u8; 5] {
    [CMD_GET_CAPS, 0x01, 0x00, 0x00, (CODEC_ADPCM_8K | CODEC_ADPCM_16K) as u8]
}

pub fn parse_ctl_notification(data: &[u8]) -> Option<CtlEvent> {
    let &op = data.first()?;
    Some(match op {
        CTL_START_SEARCH => CtlEvent::StartSearch,
        CTL_AUDIO_STOP => CtlEvent::AudioStop { reason: data.get(1).copied().unwrap_or(0) },
        CTL_AUDIO_START => {
            let stream_id = data.get(1).copied().unwrap_or(0);
            let codec = match data.len() {
                4.. => u16::from_be_bytes([data[2], data[3]]),
                3 => u16::from(data[2]),
                _ => CODEC_ADPCM_16K,
            };
            CtlEvent::AudioStart { stream_id, codec }
        }
        CTL_CAPS_RESP if data.len() >= 9 => {
            let frame_bytes = u16::from_be_bytes([data[5], data[6]]) as usize;
            let packet_bytes = u16::from_be_bytes([data[7], data[8]]) as usize;
            CtlEvent::CapsResp(AtvvCaps {
                ver_major: data[1],
                ver_minor: data[2],
                codecs: u16::from_be_bytes([data[3], data[4]]),
                frame_bytes: frame_bytes.max(HEADER_BYTES + 1),
                packet_bytes: packet_bytes.max(1),
            })
        }
        CTL_CAPS_RESP if data.len() >= 5 => CtlEvent::CapsResp(AtvvCaps {
            ver_major: data[1],
            ver_minor: data[2],
            codecs: u16::from_be_bytes([data[3], data[4]]),
            frame_bytes: DEFAULT_FRAME_BYTES,
            packet_bytes: 20,
        }),
        CTL_MIC_OPEN_ERROR => CtlEvent::MicOpenError(data.get(1).copied().unwrap_or(0)),
        _ => CtlEvent::Unknown(data.to_vec()),
    })
}

/// Stateful IMA-ADPCM frame reassembler and 16 kHz PCM decoder.
#[derive(Clone, Debug)]
pub struct AdpcmDecoder {
    frame_bytes: usize,
    sample_rate: u32,
    buf: Vec<u8>,
    predictor: i32,
    step_index: usize,
    last_16k_sample: Option<i16>,
    expected_seq: Option<u16>,
    pub frames_decoded: u64,
    pub seq_gaps: u64,
}

impl AdpcmDecoder {
    pub fn new(frame_bytes: usize, sample_rate: u32) -> Self {
        Self {
            frame_bytes: frame_bytes.max(HEADER_BYTES + 1),
            sample_rate: if sample_rate == 8_000 { 8_000 } else { 16_000 },
            buf: Vec::with_capacity(frame_bytes * 2),
            predictor: 0,
            step_index: 0,
            last_16k_sample: None,
            expected_seq: None,
            frames_decoded: 0,
            seq_gaps: 0,
        }
    }

    pub fn reset(&mut self, frame_bytes: usize, sample_rate: u32) {
        self.frame_bytes = frame_bytes.max(HEADER_BYTES + 1);
        self.sample_rate = if sample_rate == 8_000 { 8_000 } else { 16_000 };
        self.buf.clear();
        self.predictor = 0;
        self.step_index = 0;
        self.last_16k_sample = None;
        self.expected_seq = None;
    }

    pub fn push_notification(&mut self, chunk: &[u8]) -> Vec<i16> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        while self.buf.len() >= self.frame_bytes {
            let frame: Vec<u8> = self.buf.drain(..self.frame_bytes).collect();
            self.decode_frame(&frame, &mut out);
        }
        out
    }

    pub fn decode_frame(&mut self, frame: &[u8], out: &mut Vec<i16>) {
        let payload = if self.frame_bytes > HEADER_BYTES && frame.len() >= HEADER_BYTES {
            let seq = u16::from_be_bytes([frame[0], frame[1]]);
            if let Some(exp) = self.expected_seq {
                if seq != exp {
                    self.seq_gaps += 1;
                }
            }
            self.expected_seq = Some(seq.wrapping_add(1));
            self.predictor = i16::from_be_bytes([frame[3], frame[4]]) as i32;
            self.step_index = (frame[5] as usize).min(STEP_TABLE.len() - 1);
            &frame[HEADER_BYTES..]
        } else {
            frame
        };

        let mut decoded = Vec::with_capacity(payload.len() * 2);
        for &byte in payload {
            // High nibble first per Android TV Voice specification.
            decoded.push(self.decode_nibble((byte >> 4) & 0x0f));
            decoded.push(self.decode_nibble(byte & 0x0f));
        }

        if self.sample_rate == 8_000 {
            for s in decoded {
                let mid = match self.last_16k_sample {
                    Some(prev) => ((prev as i32 + s as i32) / 2) as i16,
                    None => s,
                };
                out.push(mid);
                out.push(s);
                self.last_16k_sample = Some(s);
            }
        } else {
            out.extend_from_slice(&decoded);
        }
        self.frames_decoded += 1;
    }

    fn decode_nibble(&mut self, nibble: u8) -> i16 {
        let step = STEP_TABLE[self.step_index];
        let mut diff = step >> 3;
        if nibble & 0x04 != 0 {
            diff += step;
        }
        if nibble & 0x02 != 0 {
            diff += step >> 1;
        }
        if nibble & 0x01 != 0 {
            diff += step >> 2;
        }
        if nibble & 0x08 != 0 {
            self.predictor -= diff;
        } else {
            self.predictor += diff;
        }
        self.predictor = self.predictor.clamp(-32768, 32767);
        self.step_index =
            (self.step_index as i32 + INDEX_TABLE[(nibble & 0x0f) as usize]).clamp(0, 88) as usize;
        self.predictor as i16
    }
}

/// Computes normalized RMS energy `[0.0, 1.0]` of an S16_LE mono PCM chunk for live UI meters.
pub fn rms_level(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f64 = samples
        .iter()
        .map(|&s| {
            let f = f64::from(s) / 32768.0;
            f * f
        })
        .sum();
    ((sum / samples.len() as f64).sqrt() * 3.5).clamp(0.0, 1.0) as f32
}

/// Encodes mono S16_LE samples into a standard 16 kHz WAV container.
pub fn encode_wav_mono(samples: &[i16], sample_rate: u32) -> Vec<u8> {
    let data_bytes = (samples.len() * 2) as u32;
    let riff_size = 36 + data_bytes;
    let byte_rate = sample_rate * 2;
    let mut wav = Vec::with_capacity(44 + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&riff_size.to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    wav.extend_from_slice(&1u16.to_le_bytes()); // Mono
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes()); // Block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // Bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in samples {
        wav.extend_from_slice(&s.to_le_bytes());
    }
    wav
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_adpcm_frame(seq: u16, id: u8, pcm: &[i16]) -> (Vec<u8>, Vec<i16>) {
        assert_eq!(pcm.len() % 2, 0);
        let mut predictor = 0i32;
        let mut index = 0usize;
        let mut out = Vec::with_capacity(HEADER_BYTES + pcm.len() / 2);
        let mut reconstructed = Vec::with_capacity(pcm.len());
        out.extend_from_slice(&seq.to_be_bytes());
        out.push(id);
        out.extend_from_slice(&(predictor as i16).to_be_bytes());
        out.push(index as u8);

        let mut encode_sample = |target: i16| -> u8 {
            let step = STEP_TABLE[index];
            let mut delta = target as i32 - predictor;
            let mut nibble = 0u8;
            if delta < 0 {
                nibble = 8;
                delta = -delta;
            }
            if delta >= step {
                nibble |= 4;
                delta -= step;
            }
            if delta >= step >> 1 {
                nibble |= 2;
                delta -= step >> 1;
            }
            if delta >= step >> 2 {
                nibble |= 1;
            }

            let mut diff = step >> 3;
            if nibble & 4 != 0 { diff += step; }
            if nibble & 2 != 0 { diff += step >> 1; }
            if nibble & 1 != 0 { diff += step >> 2; }
            if nibble & 8 != 0 { predictor -= diff; } else { predictor += diff; }
            predictor = predictor.clamp(-32768, 32767);
            index = (index as i32 + INDEX_TABLE[nibble as usize]).clamp(0, 88) as usize;
            reconstructed.push(predictor as i16);
            nibble
        };

        for pair in pcm.chunks_exact(2) {
            let hi = encode_sample(pair[0]);
            let lo = encode_sample(pair[1]);
            out.push((hi << 4) | lo);
        }
        (out, reconstructed)
    }

    #[test]
    fn decodes_ima_adpcm_high_nibble_first_across_ble_fragments() {
        // Explicit reference byte vector (high nibble first: byte 0x78 -> nibble 7, then nibble 8)
        // With prev_sample=0, index=0 (step=7):
        //   nibble 7 (+(0 + 7 + 3 + 1) = +11) -> sample = 11, next index = 8
        //   nibble 8 (-(0 + 2) at step=16 -> -2) -> sample = 9
        let mut ref_pkt = vec![0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x78];
        ref_pkt.resize(DEFAULT_FRAME_BYTES, 0);
        let mut ref_dec = AdpcmDecoder::new(DEFAULT_FRAME_BYTES, 16_000);
        let ref_pcm = ref_dec.push_notification(&ref_pkt);
        assert_eq!(&ref_pcm[..2], &[11, 9]);

        let src: Vec<i16> = (0..256)
            .map(|i| ((i as f32 * 2.0 * std::f32::consts::PI / 32.0).sin() * 12_000.0) as i16)
            .collect();
        let (frame, expected_reconstructed) = encode_adpcm_frame(7, 0, &src);
        assert_eq!(frame.len(), DEFAULT_FRAME_BYTES);

        let mut dec = AdpcmDecoder::new(DEFAULT_FRAME_BYTES, 16_000);
        // Feed in 20-byte BLE MTU chunks
        let mut out = Vec::new();
        for chunk in frame.chunks(20) {
            out.extend(dec.push_notification(chunk));
        }
        assert_eq!(out, expected_reconstructed);
        assert_eq!(dec.frames_decoded, 1);

        // Steady-state region after ADPCM index ramp tracks sine closely
        let steady_err = src[32..]
            .iter()
            .zip(out[32..].iter())
            .map(|(a, b)| (i32::from(*a) - i32::from(*b)).abs())
            .max()
            .unwrap();
        assert!(steady_err < 1600, "unexpected steady ADPCM error: {steady_err}");
    }

    #[test]
    fn parses_ctl_packets_upsamples_8k_and_encodes_wav() {
        let caps = parse_ctl_notification(&[0x0B, 1, 0, 0x00, 0x03, 0x00, 134, 0x00, 20]).unwrap();
        assert_eq!(
            caps,
            CtlEvent::CapsResp(AtvvCaps {
                ver_major: 1,
                ver_minor: 0,
                codecs: 0x03,
                frame_bytes: 134,
                packet_bytes: 20,
            })
        );
        assert_eq!(parse_ctl_notification(&[CTL_START_SEARCH]), Some(CtlEvent::StartSearch));
        assert_eq!(parse_ctl_notification(&[CTL_AUDIO_STOP, 0x02]), Some(CtlEvent::AudioStop { reason: 2 }));

        // 8 kHz upsample produces 2x output samples cleanly
        let (frame8, _) = encode_adpcm_frame(0, 0, &[0, 2000, 4000, 2000]);
        let mut dec = AdpcmDecoder::new(frame8.len(), 8_000);
        let up = dec.push_notification(&frame8);
        assert_eq!(up.len(), 8);

        let wav = encode_wav_mono(&[100, -100, 200], 16_000);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 16_000);
        assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 6);
        assert_eq!(wav.len(), 50);

        // ATVV 1.0 exact TX command bytes
        assert_eq!(get_caps_cmd(), [0x0A, 0x01, 0x00, 0x00, 0x03]);
        let caps16 = AtvvCaps::default();
        assert_eq!(caps16.mic_open_cmd(), vec![0x0C, 0x00, 0x02]);
        assert_eq!(caps16.mic_close_cmd(), vec![0x0D, 0x00]);
        let caps8 = AtvvCaps {
            codecs: CODEC_ADPCM_8K,
            ..AtvvCaps::default()
        };
        assert_eq!(caps8.mic_open_cmd(), vec![0x0C, 0x00, 0x01]);
        let caps04 = AtvvCaps {
            ver_major: 0,
            ver_minor: 4,
            ..caps16
        };
        assert_eq!(caps04.mic_open_cmd(), vec![0x0C, 0x00, 0x02]);
        assert_eq!(caps04.mic_close_cmd(), vec![0x0D]);
    }
}
