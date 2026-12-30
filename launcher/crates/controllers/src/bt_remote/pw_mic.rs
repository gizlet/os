//! PipeWire virtual microphone source (`gizlet_atvv_mic`, `16000 Hz`, `S16_LE`,
//! mono, `priority.session = 3000`) for Bluetooth ATVV remote voice capture.
//!
//! Replaces the legacy `snd-aloop` substream 1 + `/run/gizlet/bt-mic.json` +
//! `type asym` `/run/gizlet-asound.conf` plumbing: PipeWire automatically
//! routes capture clients to `gizlet_atvv_mic` while an ATVV remote is
//! connected, and removes the node cleanly on `Drop` or daemon exit.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

pub const SAMPLE_RATE: u32 = 16_000;
pub const CHANNELS: u32 = 1;
pub const FRAME_SAMPLES: usize = 256; // 16 ms @ 16 kHz
pub const TAIL_SILENCE_SAMPLES: usize = (SAMPLE_RATE as usize * 80) / 1000; // 80 ms = 1280 samples

/// Thread-safe FIFO sample queue feeding the PipeWire virtual source callback.
#[derive(Default)]
pub struct PcmQueue {
    samples: VecDeque<i16>,
    active_tail_pending: bool,
}

impl PcmQueue {
    pub fn push_speech(&mut self, pcm: &[i16]) {
        if self.samples.len() > SAMPLE_RATE as usize * 2 {
            // Keep max 2s queued so latency stays tight.
            let drop_n = self.samples.len() - SAMPLE_RATE as usize;
            self.samples.drain(..drop_n);
        }
        self.samples.extend(pcm);
        self.active_tail_pending = true;
    }

    pub fn push_tail_silence(&mut self) {
        if self.active_tail_pending {
            self.samples
                .extend(std::iter::repeat_n(0i16, TAIL_SILENCE_SAMPLES));
            self.active_tail_pending = false;
        }
    }

    pub fn drain_into(&mut self, out: &mut [i16]) -> bool {
        if self.samples.is_empty() {
            out.fill(0);
            return false;
        }
        for slot in out.iter_mut() {
            *slot = self.samples.pop_front().unwrap_or(0);
        }
        true
    }

    pub fn next_frame(&mut self, out: &mut [i16; FRAME_SAMPLES]) -> bool {
        self.drain_into(out)
    }
}

/// Active PipeWire virtual microphone node fed by ATVV ADPCM speech frames.
pub struct PwMicWriter {
    pub(crate) queue: Arc<Mutex<PcmQueue>>,
    #[cfg(target_os = "linux")]
    _source: Option<gizlet_device::pipewire::linux::PwVirtualSource>,
}

impl PwMicWriter {
    pub fn start(name: &str) -> Option<Self> {
        let queue = Arc::new(Mutex::new(PcmQueue::default()));
        #[cfg(target_os = "linux")]
        {
            let q = Arc::clone(&queue);
            let desc = if name.trim().is_empty() {
                "Gizlet Bluetooth Remote Mic".to_string()
            } else {
                format!("{name} Mic")
            };
            match gizlet_device::pipewire::linux::PwVirtualSource::open(
                gizlet_device::pipewire::ATVV_MIC_SOURCE_NAME,
                &desc,
                SAMPLE_RATE,
                3000,
                Box::new(move |out| {
                    if let Ok(mut guard) = q.lock() {
                        guard.drain_into(out);
                    } else {
                        out.fill(0);
                    }
                }),
            ) {
                Ok(source) => Some(Self {
                    queue,
                    _source: Some(source),
                }),
                Err(err) => {
                    eprintln!("gizlet-bt-remote: PipeWire virtual mic unavailable: {err}");
                    None
                }
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = name;
            Some(Self { queue })
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test(queue: Arc<Mutex<PcmQueue>>) -> Self {
        Self {
            queue,
            #[cfg(target_os = "linux")]
            _source: None,
        }
    }

    pub fn push_pcm(&self, samples: &[i16]) {
        if let Ok(mut q) = self.queue.lock() {
            q.push_speech(samples);
        }
    }

    pub fn finish_utterance(&self) {
        if let Ok(mut q) = self.queue.lock() {
            q.push_tail_silence();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm_queue_appends_80ms_zero_tail_after_speech_and_caps_latency() {
        let mut q = PcmQueue::default();
        let speech = vec![1234i16; FRAME_SAMPLES];
        q.push_speech(&speech);
        q.push_tail_silence();

        let mut frame = [0i16; FRAME_SAMPLES];
        assert!(q.next_frame(&mut frame));
        assert_eq!(frame, [1234i16; FRAME_SAMPLES]);

        // 80 ms = 1280 samples = 5 frames of digital zero tail
        for _ in 0..5 {
            assert!(q.next_frame(&mut frame));
            assert_eq!(frame, [0i16; FRAME_SAMPLES]);
        }
        assert!(!q.next_frame(&mut frame));

        // Latency cap trims backlog once queue exceeds 2 seconds.
        let big = vec![42i16; SAMPLE_RATE as usize * 3];
        q.push_speech(&big);
        q.push_speech(&[99i16; 10]);
        assert!(q.samples.len() <= SAMPLE_RATE as usize * 2 + 10);
    }
}
