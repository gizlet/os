//! Clean-room Apple Lossless (ALAC) verbatim packet encoder for 44.1 kHz
//! 16-bit stereo PCM (352 frames per AirPlay packet).
//!
//! Uses ALAC's standard uncompressed (`isNotCompressed = 1`) stereo channel
//! pair element (`ID_CPE = 1`), producing a 1416-byte lossless payload per
//! 352-sample frame that fits inside one Ethernet/Wi-Fi MTU with negligible CPU.

pub const SAMPLE_RATE: u32 = 44_100;
pub const CHANNELS: u16 = 2;
pub const FRAMES_PER_PACKET: usize = 352;
pub const PCM_BYTES_PER_PACKET: usize = FRAMES_PER_PACKET * 4;

struct BitWriter {
    buf: Vec<u8>,
    cur: u8,
    bits: u8,
}

impl BitWriter {
    fn with_capacity(cap: usize) -> Self {
        BitWriter { buf: Vec::with_capacity(cap), cur: 0, bits: 0 }
    }

    fn write_bits(&mut self, value: u32, count: u8) {
        for shift in (0..count).rev() {
            let bit = ((value >> shift) & 1) as u8;
            self.cur = (self.cur << 1) | bit;
            self.bits += 1;
            if self.bits == 8 {
                self.buf.push(self.cur);
                self.cur = 0;
                self.bits = 0;
            }
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            self.cur <<= 8 - self.bits;
            self.buf.push(self.cur);
        }
        self.buf
    }
}

/// Encodes interleaved little-endian S16 stereo PCM (`pcm_s16le.len() == frames * 4`)
/// into a single ALAC frame ready for AirPlay RTP (`ct=2`, `audioFormat=0x40000`).
pub fn encode_stereo_s16le(pcm_s16le: &[u8]) -> Vec<u8> {
    let frames = pcm_s16le.len() / 4;
    let mut bw = BitWriter::with_capacity(frames * 4 + 16);

    // ID_CPE (3 bits = 1) + element_instance_tag (4 bits = 0) + unused (12 bits = 0).
    bw.write_bits(0b001, 3);
    bw.write_bits(0, 4);
    bw.write_bits(0, 12);
    // hasSize (1) + unusedBytes (2 = 0) + isNotCompressed (1 = 1).
    bw.write_bits(1, 1);
    bw.write_bits(0, 2);
    bw.write_bits(1, 1);
    // outputSamples (32 bits big-endian).
    bw.write_bits(frames as u32, 32);

    // Uncompressed ALAC stores interleaved big-endian samples (L0, R0, L1, R1, ...).
    for sample in pcm_s16le.chunks_exact(2) {
        let v = u16::from_le_bytes([sample[0], sample[1]]);
        bw.write_bits(u32::from(v), 16);
    }

    // ID_END (3 bits = 7) + zero pad to byte boundary.
    bw.write_bits(0b111, 3);
    bw.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_352_frame_stereo_packet_under_mtu() {
        let mut pcm = vec![0u8; PCM_BYTES_PER_PACKET];
        // Sample 0: L = 0x1234, R = -1 (0xFFFF)
        pcm[0..2].copy_from_slice(&0x1234i16.to_le_bytes());
        pcm[2..4].copy_from_slice(&(-1i16).to_le_bytes());
        let alac = encode_stereo_s16le(&pcm);
        // Header bits: 3 + 4 + 12 + 1 + 2 + 1 + 32 = 55 bits
        // Samples: 352 * 32 = 11264 bits; ID_END: 3 bits -> 11322 bits -> 1416 bytes.
        assert_eq!(alac.len(), 1416);
        // First 3 bits = 0b001 (ID_CPE) -> byte 0 top 3 bits = 0x20.
        assert_eq!(alac[0], 0x20);
        // Bit 19 = hasSize (1), bits 20..22 = 0, bit 22 = isNotCompressed (1) -> byte 2 = 0x12.
        assert_eq!(alac[2], 0x12);
    }
}
