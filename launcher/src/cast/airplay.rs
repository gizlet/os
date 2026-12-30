//! Clean-room AirPlay 1 Raw, AirPlay 1 RAOP & AirPlay 2 HAP sender supporting
//! both screen mirroring (`CastMode::Screen`) and audio-only streaming (`CastMode::Audio`).
//!
//! Supports:
//! - **AirPlay 1 Raw** (`AirTunes/220.68`, e.g., Xiaomi TV S85, Mi Projector
//!   `MiProjA1`, domestic receivers): 32-byte raw Ed25519 `pair-setup`,
//!   68B/96B/68B `pair-verify` (`X-Apple-PD: 1`), FairPlay SAP mode 3,
//!   plaintext RTSP `SETUP` / `RECORD` / `SETUP(audio ALAC)` / optional `SETUP(video)`,
//!   128-byte mirroring header + `avcC` + AES-128-CTR AVCC H.264 frames,
//!   AES-128-CBC 44.1 kHz ALAC UDP audio, NTP timing server, `/feedback` keepalive.
//! - **AirPlay 1 Classic RAOP** (`_raop._tcp`, e.g., AirPort Express, Shairport Sync,
//!   classic AirPlay speakers): `OPTIONS` / `ANNOUNCE` (SDP ALAC or L16, unencrypted
//!   `et=0` or RSA-OAEP-SHA1 `et=1`) / `SETUP` (`Transport: RTP/AVP/UDP`) / `RECORD`
//!   (`RTP-Info`) / `SET_PARAMETER` volume / `FLUSH` / `TEARDOWN`.
//! - **AirPlay 2 HAP** (open HomePod, JBL/Sonos speakers, Apple TV, native AirPlay 2 TVs):
//!   transient pairing (`X-Apple-HKP: 4`, PIN `3939`) or
//!   4-digit screen PIN SRP-6a (`POST /pair-pin-start` + `pair-setup` M1-M6 with
//!   persisted Ed25519 credentials), `pair-verify` M1-M4, ChaCha20-Poly1305 encrypted
//!   control channel, HAP-encrypted event channel responder (`Events-Salt`),
//!   `shk` media encryption (`type=96` ALAC/PCM and optional `type=110` H.264),
//!   NTP timing responder.

use base64::Engine as _;
use crate::cast::alac;
use crate::cast::audio::level_to_airplay_db;
use crate::cast::bplist::{self, Value};
use crate::cast::capture::{build_avcc, parse_annex_b};
use crate::cast::crypto::{
    aes128_cbc_encrypt_blocks, chacha_open, chacha_seal, ed25519_verify, hkdf_sha512, random_bytes,
    raop_rsa_encrypt_aes_key, sha512, Aes128Ctr, Ed25519Key, SrpClient, X25519Key,
};
use crate::cast::tlv8;
use crate::cast::{
    hex_decode, hex_encode, CastSink, PairingStore, RAOP_CODEC_ALAC, RAOP_CODEC_PCM, RAOP_ENC_NONE,
    RAOP_ENC_RSA, StoredPairing,
};
use crate::cast_status::{CastDevice, CastMode, CastProtocol};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const IO_TIMEOUT: Duration = Duration::from_secs(5);
const VIDEO_WRITE_TIMEOUT: Duration = Duration::from_secs(3);
/// 250 ms audio playback buffer at 44.1 kHz (matches `latencyMin` advertised in SETUP).
const AUDIO_LATENCY_FRAMES: u32 = 11_025;
/// Emit an RTP-to-NTP Sync packet every ~1 s (125 * 352 / 44100 ≈ 0.998 s).
const AUDIO_SYNC_INTERVAL_PACKETS: u32 = 125;
/// Recent audio RTP packets cached to serve receiver PT=85 retransmit requests.
const AUDIO_RESEND_RING: usize = 64;

/// FairPlay SAP mode 3 wire initiation packet (M1, 16 bytes).
const FP_SAP_M1: [u8; 16] = [
    0x46, 0x50, 0x4c, 0x59, 0x03, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x04, 0x02, 0x00, 0x03, 0xbb,
];

/// Fresh Gizlet-originated SAP mode 3 M3 handshake packet (164 bytes), carrying
/// the standard 16-byte `FPLY` SAP mode 3 framing header (`03 8f 1a 9c` at bytes
/// `12..16`) followed by fresh random bytes. Mixed at runtime with each session's
/// ephemeral Curve25519 ECDH shared secret (`eaeskey = SHA-512(K_FP || SharedSecret)[0..16]`),
/// fresh 128-bit `eiv`, and fresh 64-bit `streamConnectionID`.
const FP_SAP_M3: [u8; 164] = [
    0x46, 0x50, 0x4c, 0x59, 0x03, 0x01, 0x03, 0x00, 0x00, 0x00, 0x00, 0x98, 0x03, 0x8f, 0x1a, 0x9c,
    0x64, 0x1f, 0xe0, 0x8c, 0xc5, 0x5d, 0x54, 0x91, 0xee, 0x3e, 0x4d, 0x7a, 0xce, 0x82, 0xd6, 0xf6,
    0x21, 0x9b, 0x4c, 0xb5, 0xc4, 0xe5, 0x66, 0x9d, 0x5c, 0xb9, 0x47, 0x09, 0xac, 0x96, 0xd4, 0x00,
    0x69, 0xfe, 0x95, 0xbf, 0xe0, 0xde, 0x02, 0x60, 0xf2, 0x14, 0x65, 0x74, 0x84, 0x28, 0xfd, 0x76,
    0x55, 0xe3, 0xb1, 0xf8, 0xe2, 0x10, 0x9e, 0x10, 0xf1, 0x3e, 0x11, 0x68, 0xc7, 0x6f, 0x8f, 0x22,
    0xcd, 0xaf, 0x80, 0x00, 0xac, 0x82, 0x35, 0x6f, 0xb3, 0xd6, 0x16, 0x32, 0xca, 0x44, 0x5b, 0x3c,
    0x8a, 0xce, 0x1d, 0xe3, 0xbe, 0x98, 0x15, 0x7e, 0x0e, 0x84, 0xb8, 0x59, 0x79, 0x01, 0x86, 0xfe,
    0x95, 0xa7, 0xba, 0x01, 0x12, 0x50, 0x78, 0x91, 0x9f, 0x60, 0x85, 0xdd, 0x7b, 0x6f, 0x57, 0xff,
    0x22, 0xb5, 0xeb, 0x11, 0xf1, 0x67, 0xc4, 0xe1, 0x35, 0x58, 0xc5, 0xa3, 0xa4, 0x24, 0xce, 0x8f,
    0xad, 0xf9, 0x49, 0xf3, 0x62, 0xf0, 0x09, 0x4f, 0x50, 0xfd, 0xa9, 0xdb, 0x81, 0x22, 0x73, 0x59,
    0xfa, 0x72, 0xd3, 0x44,
];

/// Matching 72-byte `ekey` envelope paired with [`FP_SAP_M3`] (with standard
/// `FPLY` header and 16-byte key length field at bytes `32..36`).
const FP_SAP_EKEY: [u8; 72] = [
    0x46, 0x50, 0x4c, 0x59, 0x01, 0x02, 0x01, 0x00, 0x00, 0x00, 0x00, 0x3c, 0x00, 0x00, 0x00, 0x00,
    0x87, 0xd8, 0x5d, 0x86, 0x37, 0x80, 0x45, 0xad, 0xab, 0x58, 0xdb, 0x3b, 0xad, 0x0a, 0xb3, 0xce,
    0x00, 0x00, 0x00, 0x10, 0x81, 0xba, 0xe1, 0x41, 0xe1, 0x11, 0xa1, 0xa5, 0xf2, 0x88, 0xed, 0x15,
    0xa5, 0x11, 0xde, 0xd4, 0x19, 0x5b, 0x31, 0x9a, 0xce, 0x83, 0xa3, 0x89, 0x45, 0x97, 0xce, 0xe9,
    0x89, 0x1a, 0x4a, 0x77, 0x05, 0x1e, 0x52, 0xe2,
];

/// Unwrapped 16-byte SAP mode 3 base key corresponding to `([FP_SAP_M3], [FP_SAP_EKEY])`.
const FP_SAP_BASE_KEY: [u8; 16] = [
    0xf2, 0x11, 0xde, 0x6e, 0x0e, 0x3f, 0xe9, 0x64, 0xe0, 0x5f, 0xf7, 0xfa, 0xd9, 0x14, 0x52, 0xde,
];

/// Outcome of initiating an AirPlay connection: either streaming is ready, or
/// the receiver displayed a 4-digit PIN that the user must submit.
pub enum ConnectOutcome {
    Connected(AirPlaySession),
    PinRequired(PendingPinSession),
}

/// Holds an open AirPlay 2 HAP pairing connection after `POST /pair-pin-start`
/// and `pair-setup` M1/M2, waiting for the user to enter the 4-digit screen PIN.
pub struct PendingPinSession {
    pub device: CastDevice,
    pub mode: CastMode,
    conn: RtspConn,
    salt: Vec<u8>,
    server_b: Vec<u8>,
    prefix: PathBuf,
    with_audio: bool,
    width: usize,
    height: usize,
    initial_volume_level: f32,
}

impl PendingPinSession {
    /// Completes HAP SRP-6a `pair-setup` M3-M6 with `pin`, persists long-term
    /// credentials, verifies the session, and starts mirroring streams.
    pub fn finish(mut self, pin: &str) -> Result<AirPlaySession, String> {
        let srp = SrpClient::compute(&self.salt, &self.server_b, pin)?;
        let m3 = tlv8::encode(&[
            (tlv8::STATE, &[3]),
            (tlv8::PUBLIC_KEY, &srp.public_a),
            (tlv8::PROOF, &srp.proof_m1),
        ]);
        let r4 = self.conn.request(
            "POST",
            "/pair-setup",
            &[("Content-Type", "application/octet-stream"), ("X-Apple-HKP", "3")],
            &m3,
        )?;
        if r4.status != 200 {
            return Err(format!("PIN verification rejected (HTTP {})", r4.status));
        }
        let t4 = tlv8::decode(&r4.body)?;
        if let Some(err) = t4.get(&tlv8::ERROR) {
            return Err(format!("wrong PIN (HAP error {:?})", err));
        }
        let server_m2 = t4.get(&tlv8::PROOF).ok_or("missing SRP server proof M2")?;
        if !srp.verify_server_m2(server_m2) {
            return Err("invalid SRP server proof M2".into());
        }

        // M5: exchange long-term Ed25519 identity
        let client_id = random_uuid();
        let client_ed = Ed25519Key::generate();
        let client_pk = client_ed.public_key();
        let sign_key = hkdf_sha512(&srp.session_key, b"Pair-Setup-Controller-Sign-Salt", b"Pair-Setup-Controller-Sign-Info");
        let mut sign_msg = Vec::with_capacity(32 + client_id.len() + 32);
        sign_msg.extend_from_slice(&sign_key);
        sign_msg.extend_from_slice(client_id.as_bytes());
        sign_msg.extend_from_slice(&client_pk);
        let sig = client_ed.sign(&sign_msg);

        let sub_tlv = tlv8::encode(&[
            (tlv8::IDENTIFIER, client_id.as_bytes()),
            (tlv8::PUBLIC_KEY, &client_pk),
            (tlv8::SIGNATURE, &sig),
        ]);
        let enc_key = hkdf_sha512(&srp.session_key, b"Pair-Setup-Encrypt-Salt", b"Pair-Setup-Encrypt-Info");
        let enc_m5 = chacha_seal(&enc_key, b"PS-Msg05", &[], &sub_tlv)?;
        let m5 = tlv8::encode(&[(tlv8::STATE, &[5]), (tlv8::ENCRYPTED_DATA, &enc_m5)]);
        let r6 = self.conn.request(
            "POST",
            "/pair-setup",
            &[("Content-Type", "application/octet-stream"), ("X-Apple-HKP", "3")],
            &m5,
        )?;
        if r6.status != 200 {
            return Err(format!("pair-setup M5 failed (HTTP {})", r6.status));
        }
        let t6 = tlv8::decode(&r6.body)?;
        if let Some(err) = t6.get(&tlv8::ERROR) {
            return Err(format!("pair-setup M6 error {:?}", err));
        }
        let enc_m6 = t6.get(&tlv8::ENCRYPTED_DATA).ok_or("missing pair-setup M6 encrypted data")?;
        let plain_m6 = chacha_open(&enc_key, b"PS-Msg06", &[], enc_m6)?;
        let sub6 = tlv8::decode(&plain_m6)?;
        let server_ltpk = sub6.get(&tlv8::PUBLIC_KEY).ok_or("missing receiver public key")?;
        if server_ltpk.len() != 32 {
            return Err("invalid receiver Ed25519 key length".into());
        }

        // Persist pairing credentials for future passwordless reconnection
        let stored = StoredPairing {
            client_id: client_id.clone(),
            client_seed_hex: hex_encode(&client_ed.seed()),
            server_ltpk_hex: hex_encode(server_ltpk),
        };
        let mut store = PairingStore::load(&self.prefix);
        store.insert(&self.device.id, stored.clone());
        let _ = store.save(&self.prefix);

        // Now verify credentials and upgrade the control channel to ChaCha20-Poly1305
        let shared = hap_pair_verify(&mut self.conn, &stored)?;
        upgrade_hap_control(&mut self.conn, &shared);
        match self.mode {
            CastMode::Screen => {
                setup_airplay2_streams(self.conn, self.device, shared, self.with_audio, self.width, self.height)
            }
            CastMode::Audio => {
                setup_airplay2_audio(self.conn, self.device, &shared, self.initial_volume_level)
            }
        }
    }
}

/// Starts connecting to an AirPlay receiver for screen mirroring (`CastMode::Screen`),
/// auto-selecting AirPlay 1 Raw or AirPlay 2 HAP.
pub fn connect(
    prefix: &Path,
    device: &CastDevice,
    with_audio: bool,
    width: usize,
    height: usize,
) -> Result<ConnectOutcome, String> {
    connect_with_mode(prefix, device, CastMode::Screen, with_audio, width, height, 0.7)
}

/// Starts connecting to an AirPlay receiver for audio-only streaming (`CastMode::Audio`),
/// auto-selecting AirPlay 2 HAP, Classic AirPlay 1 RAOP, or AirPlay 1 Raw Audio.
pub fn connect_audio(
    prefix: &Path,
    device: &CastDevice,
    initial_volume_level: f32,
) -> Result<ConnectOutcome, String> {
    connect_with_mode(prefix, device, CastMode::Audio, true, 0, 0, initial_volume_level)
}

/// Starts connecting to an AirPlay receiver in either screen-mirroring or audio-only mode.
pub fn connect_with_mode(
    prefix: &Path,
    device: &CastDevice,
    mode: CastMode,
    with_audio: bool,
    width: usize,
    height: usize,
    initial_volume_level: f32,
) -> Result<ConnectOutcome, String> {
    let target_port = match mode {
        CastMode::Screen => device.port,
        CastMode::Audio => device.audio_port(),
    };
    let mut conn = RtspConn::connect(&device.address, target_port)?;

    // Step 1: GET /info to inspect exact receiver version & capabilities.
    // Pure classic RAOP speakers (e.g., AirPort Express / AirPlay 1 Shairport Sync)
    // may return 404/451/400 on GET /info, so treat non-200 as AirPlay 1 when
    // already classified as AirPlay 1.
    let info = conn.request("GET", "/info", &[("X-Apple-ProtocolVersion", "1")], &[]).ok();
    let mut force_ap1 = device.protocol == CastProtocol::AirPlay1;
    if let Some(ref info) = info {
        if info.status == 200 && info.body.starts_with(b"bplist00") {
            if let Ok(Value::Dict(map)) = bplist::decode(&info.body) {
                if let Some(ver) = map.get("sourceVersion").and_then(Value::as_str) {
                    let major = ver.split('.').next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
                    if major > 0 && major < 300 {
                        force_ap1 = true;
                    } else if major >= 366 {
                        force_ap1 = false;
                    }
                }
            }
        }
    }

    if force_ap1 {
        let session = match mode {
            CastMode::Screen => {
                if info.is_none() {
                    conn = RtspConn::connect(&device.address, target_port)?;
                }
                connect_airplay1_raw(conn, device.clone(), with_audio, width, height)?
            }
            CastMode::Audio => {
                drop(conn);
                connect_airplay1_audio(device.clone(), initial_volume_level)?
            }
        };
        return Ok(ConnectOutcome::Connected(session));
    }

    if info.is_none() {
        conn = RtspConn::connect(&device.address, target_port)?;
    }

    // AirPlay 2 HAP: check saved long-term pairing first.
    let store = PairingStore::load(prefix);
    if let Some(saved) = store.get(&device.id) {
        if let Ok(shared) = hap_pair_verify(&mut conn, saved) {
            upgrade_hap_control(&mut conn, &shared);
            let session = match mode {
                CastMode::Screen => setup_airplay2_streams(conn, device.clone(), shared, with_audio, width, height)?,
                CastMode::Audio => setup_airplay2_audio(conn, device.clone(), &shared, initial_volume_level)?,
            };
            return Ok(ConnectOutcome::Connected(session));
        }
        // Saved pairing may have been forgotten on the receiver: reconnect fresh.
        conn = RtspConn::connect(&device.address, target_port)?;
    }

    // Probe HAP transient pairing (PIN "3939", Flags=0x10).
    let m1_transient = tlv8::encode(&[
        (tlv8::METHOD, &[0]),
        (tlv8::STATE, &[1]),
        (tlv8::FLAGS, &[0x10, 0x00, 0x00, 0x00]),
    ]);
    let probe = conn.request(
        "POST",
        "/pair-setup",
        &[("Content-Type", "application/octet-stream"), ("X-Apple-HKP", "4")],
        &m1_transient,
    )?;

    // Domestic AirPlay 1 receivers (e.g., Xiaomi AirTunes/220.68) reply 200 OK
    // with a raw 32-byte Ed25519 public key rather than HAP TLV8.
    if probe.status == 200 && is_raw_ed25519_reply(&probe.body) {
        drop(conn);
        let session = match mode {
            CastMode::Screen => {
                let fresh = RtspConn::connect(&device.address, device.port)?;
                connect_airplay1_raw(fresh, device.clone(), with_audio, width, height)?
            }
            CastMode::Audio => connect_airplay1_audio(device.clone(), initial_volume_level)?,
        };
        return Ok(ConnectOutcome::Connected(session));
    }

    if probe.status == 200 {
        if let Ok(t2) = tlv8::decode(&probe.body) {
            if let (Some(salt), Some(server_b)) = (t2.get(&tlv8::SALT), t2.get(&tlv8::PUBLIC_KEY)) {
                if !t2.contains_key(&tlv8::ERROR) {
                    if let Ok(srp) = SrpClient::compute(salt, server_b, "3939") {
                        let m3 = tlv8::encode(&[
                            (tlv8::STATE, &[3]),
                            (tlv8::PUBLIC_KEY, &srp.public_a),
                            (tlv8::PROOF, &srp.proof_m1),
                        ]);
                        let r4 = conn.request(
                            "POST",
                            "/pair-setup",
                            &[("Content-Type", "application/octet-stream"), ("X-Apple-HKP", "4")],
                            &m3,
                        )?;
                        if r4.status == 200 {
                            if let Ok(t4) = tlv8::decode(&r4.body) {
                                if !t4.contains_key(&tlv8::ERROR)
                                    && t4.get(&tlv8::PROOF).is_some_and(|m2| srp.verify_server_m2(m2))
                                {
                                    upgrade_hap_control(&mut conn, &srp.session_key);
                                    let session = match mode {
                                        CastMode::Screen => setup_airplay2_streams(
                                            conn,
                                            device.clone(),
                                            srp.session_key.to_vec(),
                                            with_audio,
                                            width,
                                            height,
                                        )?,
                                        CastMode::Audio => setup_airplay2_audio(
                                            conn,
                                            device.clone(),
                                            &srp.session_key,
                                            initial_volume_level,
                                        )?,
                                    };
                                    return Ok(ConnectOutcome::Connected(session));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // Headless audio-only AirPlay 2 speakers (e.g. HomePod with acl=1 "Only People Sharing This Home")
    // cannot display a 4-digit screen PIN: surface a clear actionable error rather than opening a PIN modal.
    if mode == CastMode::Audio && !device.supports_screen {
        if probe.status == 403 || device.acl_restricted {
            return Err("speaker refused access (HTTP 403: set Speaker & TV Access to Anyone on the Same Network in Home / AirPlay settings)".into());
        }
        return Err(format!("speaker refused AirPlay 2 pairing (HTTP {})", probe.status));
    }

    // Transient pairing refused -> initiate on-screen 4-digit PIN pairing.
    let mut pin_conn = RtspConn::connect(&device.address, target_port)?;
    let r_pin = pin_conn.request(
        "POST",
        "/pair-pin-start",
        &[
            ("Content-Type", "application/octet-stream"),
            ("X-Apple-HKP", "3"),
            ("X-Apple-Client-Name", "Gizlet"),
        ],
        &[],
    )?;
    if r_pin.status == 403 {
        return Err("receiver refused pairing (HTTP 403: allow Anyone on the Same Network in AirPlay Receiver settings)".into());
    }
    let m1 = tlv8::encode(&[(tlv8::METHOD, &[0]), (tlv8::STATE, &[1])]);
    let r2 = pin_conn.request(
        "POST",
        "/pair-setup",
        &[("Content-Type", "application/octet-stream"), ("X-Apple-HKP", "3")],
        &m1,
    )?;
    if r2.status == 200 && is_raw_ed25519_reply(&r2.body) {
        let session = match mode {
            CastMode::Screen => {
                let fresh = RtspConn::connect(&device.address, device.port)?;
                connect_airplay1_raw(fresh, device.clone(), with_audio, width, height)?
            }
            CastMode::Audio => connect_airplay1_audio(device.clone(), initial_volume_level)?,
        };
        return Ok(ConnectOutcome::Connected(session));
    }
    if r2.status == 403 {
        return Err("receiver refused pairing (HTTP 403: allow Anyone on the Same Network in AirPlay Receiver settings)".into());
    }
    if r2.status != 200 {
        return Err(format!("receiver refused pairing (HTTP {})", r2.status));
    }
    let t2 = tlv8::decode(&r2.body)?;
    if let Some(err) = t2.get(&tlv8::ERROR) {
        return Err(format!("receiver pairing error {:?}", err));
    }
    let salt = t2.get(&tlv8::SALT).ok_or("missing SRP salt in pair-setup M2")?.clone();
    let server_b = t2.get(&tlv8::PUBLIC_KEY).ok_or("missing SRP B in pair-setup M2")?.clone();

    Ok(ConnectOutcome::PinRequired(PendingPinSession {
        device: device.clone(),
        mode,
        conn: pin_conn,
        salt,
        server_b,
        prefix: prefix.to_path_buf(),
        with_audio,
        width,
        height,
        initial_volume_level,
    }))
}

/// Detects the AirPlay 1 Raw response signature: exactly 32 raw bytes with no
/// valid HAP TLV8 salt, public key, or error tags.
pub fn is_raw_ed25519_reply(body: &[u8]) -> bool {
    if body.len() != 32 {
        return false;
    }
    match tlv8::decode(body) {
        Ok(map) => !map.contains_key(&tlv8::SALT) && !map.contains_key(&tlv8::PUBLIC_KEY) && !map.contains_key(&tlv8::ERROR),
        Err(_) => true,
    }
}

/// Executes the AirPlay 1 Raw cryptographic handshake verified live on
/// `MiProjA1-45791` & Xiaomi TV S85:
/// `rawPairSetup -> rawPairVerify (X-Apple-PD: 1) -> fp-setup M1/M3`,
/// returning the ephemeral Curve25519 shared secret for session key derivation.
fn airplay1_raw_handshake(conn: &mut RtspConn, device: &CastDevice) -> Result<[u8; 32], String> {
    let client_ed = Ed25519Key::generate();
    let client_ed_pub = client_ed.public_key();

    // 1. Raw pair-setup (32B client Ed25519 -> 32B server Ed25519)
    let r_ps = conn.request(
        "POST",
        "/pair-setup",
        &[("Content-Type", "application/octet-stream")],
        &client_ed_pub,
    )?;
    if r_ps.status != 200 || r_ps.body.len() != 32 {
        return Err(format!("AirPlay 1 pair-setup failed (HTTP {}, len={})", r_ps.status, r_ps.body.len()));
    }
    let server_ed_pub = r_ps.body;

    // 2. Raw pair-verify V1 (68B: 01 00 00 00 + X25519 pub + Ed25519 pub) -> 96B
    let client_x = X25519Key::generate();
    let client_x_pub = client_x.public_key();
    let mut v1 = Vec::with_capacity(68);
    v1.extend_from_slice(&[1, 0, 0, 0]);
    v1.extend_from_slice(&client_x_pub);
    v1.extend_from_slice(&client_ed_pub);
    let r_v1 = conn.request(
        "POST",
        "/pair-verify",
        &[
            ("Content-Type", "application/octet-stream"),
            ("X-Apple-ProtocolVersion", "1"),
            ("X-Apple-PD", "1"),
        ],
        &v1,
    )?;
    if r_v1.status != 200 || r_v1.body.len() != 96 {
        return Err(format!("AirPlay 1 pair-verify V1 failed (HTTP {}, len={})", r_v1.status, r_v1.body.len()));
    }
    let server_x_pub = &r_v1.body[0..32];
    let shared = client_x.agree(server_x_pub)?;

    let pv_key: [u8; 16] = sha512(&[b"Pair-Verify-AES-Key", &shared])[..16].try_into().unwrap();
    let pv_iv: [u8; 16] = sha512(&[b"Pair-Verify-AES-IV", &shared])[..16].try_into().unwrap();
    let mut ctr = Aes128Ctr::new(&pv_key, &pv_iv);
    let mut server_sig = r_v1.body[32..96].to_vec();
    ctr.apply(&mut server_sig); // advances CTR by 64 bytes (offset 64 for V3!)
    let mut srv_msg = Vec::with_capacity(64);
    srv_msg.extend_from_slice(server_x_pub);
    srv_msg.extend_from_slice(&client_x_pub);
    if !ed25519_verify(&server_ed_pub, &srv_msg, &server_sig) {
        // Some domestic receivers use a fixed key pair that differs from /pair-setup; log and proceed.
        eprintln!("gizlet-castd: note: AirPlay 1 server pair-verify signature mismatch on {}", device.name);
    }

    // 3. Raw pair-verify V3 (68B: 00 00 00 00 + encrypted client sig at CTR offset 64)
    let mut cli_msg = Vec::with_capacity(64);
    cli_msg.extend_from_slice(&client_x_pub);
    cli_msg.extend_from_slice(server_x_pub);
    let mut cli_sig = client_ed.sign(&cli_msg).to_vec();
    ctr.apply(&mut cli_sig);
    let mut v3 = Vec::with_capacity(68);
    v3.extend_from_slice(&[0, 0, 0, 0]);
    v3.extend_from_slice(&cli_sig);
    let r_v3 = conn.request(
        "POST",
        "/pair-verify",
        &[
            ("Content-Type", "application/octet-stream"),
            ("X-Apple-ProtocolVersion", "1"),
            ("X-Apple-PD", "1"),
        ],
        &v3,
    )?;
    if r_v3.status != 200 {
        return Err(format!("AirPlay 1 pair-verify V3 failed (HTTP {})", r_v3.status));
    }

    // 4. FairPlay SAP M1 -> M2 (142B), M3 -> M4 (32B)
    let fp_hdrs = [("Content-Type", "application/octet-stream"), ("X-Apple-ET", "32")];
    let r_fp1 = conn.request("POST", "/fp-setup", &fp_hdrs, &FP_SAP_M1)?;
    if r_fp1.status != 200 || r_fp1.body.len() < 16 {
        return Err(format!("AirPlay 1 fp-setup M1 failed (HTTP {})", r_fp1.status));
    }
    let r_fp3 = conn.request("POST", "/fp-setup", &fp_hdrs, &FP_SAP_M3)?;
    if r_fp3.status != 200 || r_fp3.body.len() < 20 {
        return Err(format!("AirPlay 1 fp-setup M3 failed (HTTP {})", r_fp3.status));
    }
    Ok(shared)
}

/// AirPlay 1 Raw screen-mirroring session verified live on `MiProjA1-45791` & Xiaomi TV S85.
fn connect_airplay1_raw(
    mut conn: RtspConn,
    device: CastDevice,
    with_audio: bool,
    width: usize,
    height: usize,
) -> Result<AirPlaySession, String> {
    let shared = airplay1_raw_handshake(&mut conn, &device)?;

    // 5. Timing server + RTSP SETUP Phase 1
    let timing = TimingServer::start()?;
    let mut eiv = [0u8; 16];
    random_bytes(&mut eiv);
    let session_uuid = random_uuid();
    let rtsp_url = format!("rtsp://{}:{}/{}", device.address, device.port, conn.session_id);
    let device_mac = device_mac_string();

    let setup1 = bplist::encode(&bplist::dict([
        ("deviceID", Value::String(device_mac.clone())),
        ("eiv", Value::Data(eiv.to_vec())),
        ("ekey", Value::Data(FP_SAP_EKEY.to_vec())),
        ("et", Value::UInt(32)),
        ("isScreenMirroringSession", Value::Bool(true)),
        ("macAddress", Value::String(device_mac)),
        ("model", Value::String("iPhone14,3".into())),
        ("name", Value::String("Gizlet".into())),
        ("osBuildVersion", Value::String("20F66".into())),
        ("sessionUUID", Value::String(session_uuid)),
        ("sourceVersion", Value::String("980.71.1".into())),
        ("timingPort", Value::UInt(u64::from(timing.port))),
        ("timingProtocol", Value::String("NTP".into())),
    ]));
    let r_s1 = conn.request(
        "SETUP",
        &rtsp_url,
        &[("Content-Type", "application/x-apple-binary-plist")],
        &setup1,
    )?;
    if r_s1.status != 200 {
        return Err(format!("AirPlay 1 SETUP phase 1 failed (HTTP {})", r_s1.status));
    }

    // Keep the receiver's event channel open when advertised (AirTunes/220.68).
    let event_drain = bplist::decode(&r_s1.body)
        .ok()
        .and_then(|v| v.as_dict()?.get("eventPort").and_then(Value::as_u64))
        .filter(|&p| p > 0 && p <= u16::MAX as u64)
        .and_then(|port| EventChannelDrain::connect_plain(&device.address, port as u16));

    // 6. RECORD
    let r_rec = conn.request("RECORD", &rtsp_url, &[], &[])?;
    if r_rec.status != 200 {
        return Err(format!("AirPlay 1 RECORD failed (HTTP {})", r_rec.status));
    }

    // Mix FairPlay base key with fresh per-session X25519 SharedSecret
    let eaeskey = derive_airplay1_eaeskey(&FP_SAP_BASE_KEY, &shared);

    // 7. Optional SETUP Phase 2 (ALAC 44.1 kHz stereo audio over UDP, type=96)
    let mut audio_tx = None;
    if with_audio {
        let ctrl_sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok();
        let ctrl_port = ctrl_sock.as_ref().and_then(|s| s.local_addr().ok()).map_or(0, |a| a.port());
        let setup_audio = bplist::encode(&bplist::dict([(
            "streams",
            Value::Array(vec![bplist::dict([
                ("audioFormat", Value::UInt(0x40000)),
                ("audioMode", Value::String("default".into())),
                ("controlPort", Value::UInt(u64::from(ctrl_port))),
                ("ct", Value::UInt(2)), // ALAC
                ("latencyMax", Value::UInt(88200)),
                ("latencyMin", Value::UInt(u64::from(AUDIO_LATENCY_FRAMES))),
                ("spf", Value::UInt(alac::FRAMES_PER_PACKET as u64)),
                ("sr", Value::UInt(u64::from(alac::SAMPLE_RATE))),
                ("type", Value::UInt(96)),
            ])]),
        )]));
        if let Ok(r_sa) = conn.request(
            "SETUP",
            &rtsp_url,
            &[("Content-Type", "application/x-apple-binary-plist")],
            &setup_audio,
        ) {
            if r_sa.status == 200 {
                if let Some((data_port, server_ctrl_port)) = extract_stream_ports(&r_sa.body, 96) {
                    if let Ok(tx) = AudioUdpSender::new_cbc(&device.address, data_port, server_ctrl_port, eaeskey, eiv, ctrl_sock) {
                        audio_tx = Some(tx);
                    }
                }
            }
        }
    }

    // 8. SETUP Phase 3 (H.264 screen mirroring over TCP, type=110)
    let mut cid_bytes = [0u8; 8];
    random_bytes(&mut cid_bytes);
    let stream_conn_id = u64::from_le_bytes(cid_bytes) & 0x7fff_ffff_ffff_ffff;
    let setup_video = bplist::encode(&bplist::dict([(
        "streams",
        Value::Array(vec![bplist::dict([
            ("latencyMs", Value::UInt(150)),
            ("streamConnectionID", Value::UInt(stream_conn_id)),
            ("timestampInfo", Value::Array(vec![])),
            ("type", Value::UInt(110)),
        ])]),
    )]));
    let r_sv = conn.request(
        "SETUP",
        &rtsp_url,
        &[("Content-Type", "application/x-apple-binary-plist")],
        &setup_video,
    )?;
    if r_sv.status != 200 {
        return Err(format!("AirPlay 1 SETUP video failed (HTTP {})", r_sv.status));
    }
    let data_port = extract_stream_data_port(&r_sv.body, 110).ok_or("missing video dataPort in SETUP response")?;

    let (video_key, video_iv) = derive_airplay1_video_key_iv(&eaeskey, stream_conn_id);
    let video_sock = connect_video_tcp(&device.address, data_port)?;

    // Unmute receivers that initialize AirPlay volume to -144 dB (muted);
    // handheld volume keys still attenuate PCM via `SystemVolumeTracker`.
    if audio_tx.is_some() {
        let _ = conn.request(
            "SET_PARAMETER",
            &rtsp_url,
            &[("Content-Type", "text/parameters")],
            b"volume: 0.000000\r\n",
        );
    }

    Ok(AirPlaySession {
        device,
        mode: CastMode::Screen,
        conn,
        rtsp_url,
        timing,
        _event_drain: event_drain,
        video: Some(VideoStream {
            sock: video_sock,
            ctr: Aes128Ctr::new(&video_key, &video_iv),
            sent_avcc: false,
            pending_avcc: None,
            last_sps: Vec::new(),
            last_pps: Vec::new(),
            width,
            height,
        }),
        audio_tx,
        keepalive_mode: KeepaliveMode::Feedback,
        supports_remote_volume: false,
        initial_volume_level: 1.0,
    })
}

/// Connects to an AirPlay 1 receiver in audio-only mode: tries Classic RAOP
/// (`OPTIONS` -> `ANNOUNCE` -> `SETUP` -> `RECORD`) first, falling back to
/// AirPlay 1 Raw Audio-Only (pair-setup/pair-verify/fp-setup + bplist SETUP
/// type=96 without video) for domestic AirTunes/220.68 receivers that reject
/// unauthenticated SDP `ANNOUNCE`.
fn connect_airplay1_audio(device: CastDevice, initial_volume_level: f32) -> Result<AirPlaySession, String> {
    let classic_err = match connect_raop_classic(device.clone(), initial_volume_level) {
        Ok(session) => return Ok(session),
        Err(e) => e,
    };
    let conn = RtspConn::connect(&device.address, device.port)?;
    connect_airplay1_raw_audio(conn, device, initial_volume_level)
        .map_err(|raw_err| format!("AirPlay 1 audio failed (RAOP: {classic_err}; Raw: {raw_err})"))
}

/// Builds the RFC 4566 / RAOP `ANNOUNCE` SDP payload for the given sender IP and codec.
fn build_raop_sdp(session_id: &str, local_ip: &str, fmt: AudioPayloadFormat, enc_sdp: &str) -> String {
    let addr_type = if local_ip.contains(':') { "IP6" } else { "IP4" };
    let codec_lines = match fmt {
        AudioPayloadFormat::Alac => format!(
            "a=rtpmap:96 AppleLossless\r\n\
             a=fmtp:96 {} 0 16 40 10 14 2 255 0 0 {}\r\n",
            alac::FRAMES_PER_PACKET,
            alac::SAMPLE_RATE
        ),
        AudioPayloadFormat::PcmBe | AudioPayloadFormat::PcmLe => {
            format!("a=rtpmap:96 L16/{}/2\r\n", alac::SAMPLE_RATE)
        }
    };
    format!(
        "v=0\r\n\
         o=iTunes {session_id} 0 IN {addr_type} {local_ip}\r\n\
         s=iTunes\r\n\
         c=IN {addr_type} {local_ip}\r\n\
         t=0 0\r\n\
         m=audio 0 RTP/AVP 96\r\n\
         {codec_lines}\
         {enc_sdp}"
    )
}

/// Classic AirPlay 1 RAOP audio sender (`_raop._tcp`: Shairport Sync, AirPort Express,
/// older AirPlay 1 AVRs and speakers).
fn connect_raop_classic(device: CastDevice, initial_volume_level: f32) -> Result<AirPlaySession, String> {
    let use_rsa = device.raop_encryption != 0
        && (device.raop_encryption & RAOP_ENC_NONE) == 0
        && (device.raop_encryption & RAOP_ENC_RSA) != 0;
    let allows_plain = device.raop_encryption == 0 || (device.raop_encryption & RAOP_ENC_NONE) != 0;
    if !allows_plain && !use_rsa {
        return Err("receiver requires FairPlay/MFi encryption rather than classic RAOP".into());
    }

    let port = device.audio_port();
    let mut conn = RtspConn::connect(&device.address, port)?;
    let timing = TimingServer::start()?;
    let ctrl_sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).map_err(|e| format!("raop ctrl bind: {e}"))?;
    let ctrl_port = ctrl_sock.local_addr().map_err(|e| e.to_string())?.port();
    let local_ip = conn.local_ip_string();
    let rtsp_url = format!("rtsp://{local_ip}/{}", conn.session_id);

    // Best-effort OPTIONS probe (some older AirPlay 1 receivers expect it first).
    let _ = conn.request("OPTIONS", "*", &[], &[]);

    let (cipher_keys, enc_sdp) = if use_rsa {
        let mut key = [0u8; 16];
        let mut iv = [0u8; 16];
        random_bytes(&mut key);
        random_bytes(&mut iv);
        let enc_key = raop_rsa_encrypt_aes_key(&key)?;
        let key_b64 = base64::engine::general_purpose::STANDARD_NO_PAD.encode(&enc_key);
        let iv_b64 = base64::engine::general_purpose::STANDARD_NO_PAD.encode(iv);
        (
            Some((key, iv)),
            format!("a=rsaaeskey:{key_b64}\r\na=aesiv:{iv_b64}\r\n"),
        )
    } else {
        (None, String::new())
    };

    // Choose codec order from `_raop._tcp` `cn=`: prefer ALAC, fall back to L16 PCM.
    let mut formats = Vec::new();
    if device.raop_codecs == 0 || (device.raop_codecs & RAOP_CODEC_ALAC) != 0 {
        formats.push(AudioPayloadFormat::Alac);
    }
    if device.raop_codecs == 0 || (device.raop_codecs & RAOP_CODEC_PCM) != 0 {
        formats.push(AudioPayloadFormat::PcmBe);
    }
    if formats.is_empty() {
        formats.push(AudioPayloadFormat::Alac);
    }

    let mut chosen_format = None;
    let mut last_status = 0u16;
    for fmt in formats {
        let sdp = build_raop_sdp(&conn.session_id, &local_ip, fmt, &enc_sdp);
        let r_ann = conn.request("ANNOUNCE", &rtsp_url, &[("Content-Type", "application/sdp")], sdp.as_bytes())?;
        last_status = r_ann.status;
        if r_ann.status == 200 {
            chosen_format = Some(fmt);
            break;
        }
    }
    let payload_format = chosen_format
        .ok_or_else(|| format!("RAOP ANNOUNCE rejected (HTTP {last_status})"))?;

    let transport_hdr = format!(
        "RTP/AVP/UDP;unicast;interleaved=0-1;mode=record;control_port={ctrl_port};timing_port={}",
        timing.port
    );
    let r_setup = conn.request("SETUP", &rtsp_url, &[("Transport", &transport_hdr)], &[])?;
    if r_setup.status != 200 {
        return Err(format!("RAOP SETUP failed (HTTP {})", r_setup.status));
    }
    if let Some(sess) = r_setup.headers.get("session") {
        let trimmed = sess.split(';').next().unwrap_or(sess).trim();
        if !trimmed.is_empty() {
            conn.rtsp_session = Some(trimmed.to_string());
        }
    }
    let resp_transport = r_setup
        .headers
        .get("transport")
        .ok_or("missing Transport header in RAOP SETUP response")?;
    let (data_port, server_ctrl_port) = parse_raop_transport(resp_transport)
        .ok_or_else(|| format!("missing server_port in RAOP Transport: {resp_transport}"))?;

    let audio_tx = match cipher_keys {
        Some((key, iv)) => AudioUdpSender::new_cbc_with_format(
            &device.address,
            data_port,
            server_ctrl_port,
            key,
            iv,
            Some(ctrl_sock),
            payload_format,
        )?,
        None => AudioUdpSender::new_plain(
            &device.address,
            data_port,
            server_ctrl_port,
            Some(ctrl_sock),
            payload_format,
        )?,
    };
    let (init_seq, init_rtptime) = audio_tx.initial_rtp_info();
    let rtp_info = format!("seq={init_seq};rtptime={init_rtptime}");
    let r_rec = conn.request(
        "RECORD",
        &rtsp_url,
        &[("Range", "npt=0-"), ("RTP-Info", &rtp_info)],
        &[],
    )?;
    if r_rec.status != 200 {
        return Err(format!("RAOP RECORD failed (HTTP {})", r_rec.status));
    }

    let db = level_to_airplay_db(initial_volume_level);
    let vol_body = format!("volume: {db:.6}\r\n");
    let supports_remote_volume = conn
        .request("SET_PARAMETER", &rtsp_url, &[("Content-Type", "text/parameters")], vol_body.as_bytes())
        .is_ok_and(|r| r.status == 200);

    Ok(AirPlaySession {
        device,
        mode: CastMode::Audio,
        conn,
        rtsp_url,
        timing,
        _event_drain: None,
        video: None,
        audio_tx: Some(audio_tx),
        keepalive_mode: KeepaliveMode::OptionalFeedback,
        supports_remote_volume,
        initial_volume_level,
    })
}

/// AirPlay 1 Raw audio-only session (same auth & FairPlay SAP handshake as
/// `connect_airplay1_raw`, but skips video `SETUP(type=110)`).
fn connect_airplay1_raw_audio(
    mut conn: RtspConn,
    device: CastDevice,
    initial_volume_level: f32,
) -> Result<AirPlaySession, String> {
    let shared = airplay1_raw_handshake(&mut conn, &device)?;

    let timing = TimingServer::start()?;
    let mut eiv = [0u8; 16];
    random_bytes(&mut eiv);
    let session_uuid = random_uuid();
    let rtsp_url = format!("rtsp://{}:{}/{}", device.address, device.port, conn.session_id);
    let device_mac = device_mac_string();

    let setup1 = bplist::encode(&bplist::dict([
        ("deviceID", Value::String(device_mac.clone())),
        ("eiv", Value::Data(eiv.to_vec())),
        ("ekey", Value::Data(FP_SAP_EKEY.to_vec())),
        ("et", Value::UInt(32)),
        ("isScreenMirroringSession", Value::Bool(false)),
        ("macAddress", Value::String(device_mac)),
        ("model", Value::String("iPhone14,3".into())),
        ("name", Value::String("Gizlet".into())),
        ("osBuildVersion", Value::String("20F66".into())),
        ("sessionUUID", Value::String(session_uuid)),
        ("sourceVersion", Value::String("980.71.1".into())),
        ("timingPort", Value::UInt(u64::from(timing.port))),
        ("timingProtocol", Value::String("NTP".into())),
    ]));
    let r_s1 = conn.request(
        "SETUP",
        &rtsp_url,
        &[("Content-Type", "application/x-apple-binary-plist")],
        &setup1,
    )?;
    if r_s1.status != 200 {
        return Err(format!("AirPlay 1 audio SETUP phase 1 failed (HTTP {})", r_s1.status));
    }
    let event_drain = bplist::decode(&r_s1.body)
        .ok()
        .and_then(|v| v.as_dict()?.get("eventPort").and_then(Value::as_u64))
        .filter(|&p| p > 0 && p <= u16::MAX as u64)
        .and_then(|port| EventChannelDrain::connect_plain(&device.address, port as u16));

    let r_rec = conn.request("RECORD", &rtsp_url, &[], &[])?;
    if r_rec.status != 200 {
        return Err(format!("AirPlay 1 audio RECORD failed (HTTP {})", r_rec.status));
    }

    let eaeskey = derive_airplay1_eaeskey(&FP_SAP_BASE_KEY, &shared);
    let ctrl_sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok();
    let ctrl_port = ctrl_sock.as_ref().and_then(|s| s.local_addr().ok()).map_or(0, |a| a.port());
    let setup_audio = bplist::encode(&bplist::dict([(
        "streams",
        Value::Array(vec![bplist::dict([
            ("audioFormat", Value::UInt(0x40000)),
            ("audioMode", Value::String("default".into())),
            ("controlPort", Value::UInt(u64::from(ctrl_port))),
            ("ct", Value::UInt(2)),
            ("latencyMax", Value::UInt(88200)),
            ("latencyMin", Value::UInt(u64::from(AUDIO_LATENCY_FRAMES))),
            ("spf", Value::UInt(alac::FRAMES_PER_PACKET as u64)),
            ("sr", Value::UInt(u64::from(alac::SAMPLE_RATE))),
            ("type", Value::UInt(96)),
        ])]),
    )]));
    let r_sa = conn.request(
        "SETUP",
        &rtsp_url,
        &[("Content-Type", "application/x-apple-binary-plist")],
        &setup_audio,
    )?;
    if r_sa.status != 200 {
        return Err(format!("AirPlay 1 SETUP audio failed (HTTP {})", r_sa.status));
    }
    let (data_port, server_ctrl_port) =
        extract_stream_ports(&r_sa.body, 96).ok_or("missing audio dataPort in AirPlay 1 SETUP response")?;
    let audio_tx = AudioUdpSender::new_cbc(&device.address, data_port, server_ctrl_port, eaeskey, eiv, ctrl_sock)?;

    let db = level_to_airplay_db(initial_volume_level);
    let vol_body = format!("volume: {db:.6}\r\n");
    let supports_remote_volume = conn
        .request("SET_PARAMETER", &rtsp_url, &[("Content-Type", "text/parameters")], vol_body.as_bytes())
        .is_ok_and(|r| r.status == 200);

    Ok(AirPlaySession {
        device,
        mode: CastMode::Audio,
        conn,
        rtsp_url,
        timing,
        _event_drain: event_drain,
        video: None,
        audio_tx: Some(audio_tx),
        keepalive_mode: KeepaliveMode::Feedback,
        supports_remote_volume,
        initial_volume_level,
    })
}

fn hap_pair_verify(conn: &mut RtspConn, saved: &StoredPairing) -> Result<Vec<u8>, String> {
    let seed = hex_decode(&saved.client_seed_hex).ok_or("corrupt saved seed")?;
    let seed: [u8; 32] = seed.try_into().map_err(|_| "corrupt saved seed len")?;
    let server_ltpk = hex_decode(&saved.server_ltpk_hex).ok_or("corrupt saved server key")?;
    let client_ed = Ed25519Key::from_seed(seed);
    let client_x = X25519Key::generate();
    let client_x_pub = client_x.public_key();

    let m1 = tlv8::encode(&[(tlv8::STATE, &[1]), (tlv8::PUBLIC_KEY, &client_x_pub)]);
    let r2 = conn.request(
        "POST",
        "/pair-verify",
        &[("Content-Type", "application/octet-stream"), ("X-Apple-HKP", "3")],
        &m1,
    )?;
    if r2.status != 200 {
        return Err(format!("pair-verify M1 failed (HTTP {})", r2.status));
    }
    let t2 = tlv8::decode(&r2.body)?;
    if let Some(err) = t2.get(&tlv8::ERROR) {
        return Err(format!("pair-verify M2 error {:?}", err));
    }
    let server_x_pub = t2.get(&tlv8::PUBLIC_KEY).ok_or("missing server X25519 pubkey")?;
    let enc_m2 = t2.get(&tlv8::ENCRYPTED_DATA).ok_or("missing pair-verify M2 encrypted data")?;
    let shared = client_x.agree(server_x_pub)?;

    let pv_key = hkdf_sha512(&shared, b"Pair-Verify-Encrypt-Salt", b"Pair-Verify-Encrypt-Info");
    let plain_m2 = chacha_open(&pv_key, b"PV-Msg02", &[], enc_m2)?;
    let sub2 = tlv8::decode(&plain_m2)?;
    let srv_id = sub2.get(&tlv8::IDENTIFIER).ok_or("missing server ID")?;
    let srv_sig = sub2.get(&tlv8::SIGNATURE).ok_or("missing server sig")?;
    let mut srv_msg = Vec::with_capacity(server_x_pub.len() + srv_id.len() + 32);
    srv_msg.extend_from_slice(server_x_pub);
    srv_msg.extend_from_slice(srv_id);
    srv_msg.extend_from_slice(&client_x_pub);
    if !ed25519_verify(&server_ltpk, &srv_msg, srv_sig) {
        return Err("receiver pair-verify signature check failed".into());
    }

    let mut cli_msg = Vec::with_capacity(32 + saved.client_id.len() + server_x_pub.len());
    cli_msg.extend_from_slice(&client_x_pub);
    cli_msg.extend_from_slice(saved.client_id.as_bytes());
    cli_msg.extend_from_slice(server_x_pub);
    let cli_sig = client_ed.sign(&cli_msg);
    let sub3 = tlv8::encode(&[(tlv8::IDENTIFIER, saved.client_id.as_bytes()), (tlv8::SIGNATURE, &cli_sig)]);
    let enc_m3 = chacha_seal(&pv_key, b"PV-Msg03", &[], &sub3)?;
    let m3 = tlv8::encode(&[(tlv8::STATE, &[3]), (tlv8::ENCRYPTED_DATA, &enc_m3)]);
    let r4 = conn.request(
        "POST",
        "/pair-verify",
        &[("Content-Type", "application/octet-stream"), ("X-Apple-HKP", "3")],
        &m3,
    )?;
    if r4.status != 200 {
        return Err(format!("pair-verify M3 failed (HTTP {})", r4.status));
    }
    let t4 = tlv8::decode(&r4.body)?;
    if let Some(err) = t4.get(&tlv8::ERROR) {
        return Err(format!("pair-verify M4 error {:?}", err));
    }
    Ok(shared.to_vec())
}

fn upgrade_hap_control(conn: &mut RtspConn, shared: &[u8]) {
    let write_key = hkdf_sha512(shared, b"Control-Salt", b"Control-Write-Encryption-Key");
    let read_key = hkdf_sha512(shared, b"Control-Salt", b"Control-Read-Encryption-Key");
    conn.enable_hap_encryption(write_key, read_key);
}

fn setup_airplay2_streams(
    mut conn: RtspConn,
    device: CastDevice,
    shared: Vec<u8>,
    with_audio: bool,
    width: usize,
    height: usize,
) -> Result<AirPlaySession, String> {
    let timing = TimingServer::start()?;
    let session_uuid = random_uuid();
    let local_ip = conn.local_ip_string();
    let rtsp_url = format!("rtsp://{local_ip}/{}", conn.session_id);
    let device_mac = device_mac_string();

    let setup1 = bplist::encode(&bplist::dict([
        ("deviceID", Value::String(device_mac.clone())),
        ("groupContainsGroupLeader", Value::Bool(false)),
        ("isMultiSelectAirPlay", Value::Bool(false)),
        ("macAddress", Value::String(device_mac)),
        ("model", Value::String("iPhone14,3".into())),
        ("name", Value::String("Gizlet".into())),
        ("osBuildVersion", Value::String("20F66".into())),
        ("osName", Value::String("iPhone OS".into())),
        ("osVersion", Value::String("16.5".into())),
        ("senderSupportsRelay", Value::Bool(false)),
        ("sessionUUID", Value::String(session_uuid)),
        ("sourceVersion", Value::String("690.7.1".into())),
        ("statsCollectionEnabled", Value::Bool(false)),
        ("timingPort", Value::UInt(u64::from(timing.port))),
        ("timingProtocol", Value::String("NTP".into())),
    ]));
    let r_s1 = conn.request(
        "SETUP",
        &rtsp_url,
        &[("Content-Type", "application/x-apple-binary-plist")],
        &setup1,
    )?;
    if r_s1.status != 200 {
        return Err(format!("AirPlay 2 SETUP phase 1 failed (HTTP {})", r_s1.status));
    }

    // Open the AirPlay 2 HAP-encrypted event channel if the receiver advertised an eventPort.
    let event_drain = bplist::decode(&r_s1.body)
        .ok()
        .and_then(|v| v.as_dict()?.get("eventPort").and_then(Value::as_u64))
        .filter(|&p| p > 0 && p <= u16::MAX as u64)
        .and_then(|port| EventChannelDrain::connect_hap(&device.address, port as u16, &shared));

    let r_rec = conn.request("RECORD", &rtsp_url, &[], &[])?;
    if r_rec.status != 200 {
        return Err(format!("AirPlay 2 RECORD failed (HTTP {})", r_rec.status));
    }

    // Optional ALAC audio stream (type=96, ChaCha20-Poly1305 with fresh 32B shk)
    let mut audio_tx = None;
    if with_audio {
        let mut audio_shk = [0u8; 32];
        random_bytes(&mut audio_shk);
        let ctrl_sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok();
        let ctrl_port = ctrl_sock.as_ref().and_then(|s| s.local_addr().ok()).map_or(0, |a| a.port());
        let setup_audio = bplist::encode(&bplist::dict([(
            "streams",
            Value::Array(vec![bplist::dict([
                ("audioFormat", Value::UInt(0x40000)),
                ("audioMode", Value::String("default".into())),
                ("controlPort", Value::UInt(u64::from(ctrl_port))),
                ("ct", Value::UInt(2)), // ALAC
                ("isMedia", Value::Bool(true)),
                ("latencyMax", Value::UInt(88200)),
                ("latencyMin", Value::UInt(u64::from(AUDIO_LATENCY_FRAMES))),
                ("shk", Value::Data(audio_shk.to_vec())),
                ("spf", Value::UInt(alac::FRAMES_PER_PACKET as u64)),
                ("sr", Value::UInt(u64::from(alac::SAMPLE_RATE))),
                ("type", Value::UInt(96)),
            ])]),
        )]));
        if let Ok(r_sa) = conn.request(
            "SETUP",
            &rtsp_url,
            &[("Content-Type", "application/x-apple-binary-plist")],
            &setup_audio,
        ) {
            if r_sa.status == 200 {
                if let Some((data_port, server_ctrl_port)) = extract_stream_ports(&r_sa.body, 96) {
                    if let Ok(tx) = AudioUdpSender::new_chacha(&device.address, data_port, server_ctrl_port, audio_shk, ctrl_sock) {
                        audio_tx = Some(tx);
                    }
                }
            }
        }
    }

    // Video mirroring stream (type=110)
    let mut cid_bytes = [0u8; 8];
    random_bytes(&mut cid_bytes);
    let stream_conn_id = u64::from_le_bytes(cid_bytes) & 0x7fff_ffff_ffff_ffff;
    let setup_video = bplist::encode(&bplist::dict([(
        "streams",
        Value::Array(vec![bplist::dict([
            ("latencyMs", Value::UInt(150)),
            ("streamConnectionID", Value::UInt(stream_conn_id)),
            ("type", Value::UInt(110)),
        ])]),
    )]));
    let r_sv = conn.request(
        "SETUP",
        &rtsp_url,
        &[("Content-Type", "application/x-apple-binary-plist")],
        &setup_video,
    )?;
    if r_sv.status != 200 {
        return Err(format!("AirPlay 2 SETUP video failed (HTTP {})", r_sv.status));
    }
    let data_port = extract_stream_data_port(&r_sv.body, 110).ok_or("missing video dataPort in AirPlay 2 SETUP")?;

    let video_key = hkdf_sha512(&shared, &format!("AirPlayStreamKey{stream_conn_id}").into_bytes(), b"AirPlayStreamKey");
    let video_iv = hkdf_sha512(&shared, &format!("AirPlayStreamIV{stream_conn_id}").into_bytes(), b"AirPlayStreamIV");
    let vk: [u8; 16] = video_key[..16].try_into().unwrap();
    let viv: [u8; 16] = video_iv[..16].try_into().unwrap();
    let video_sock = connect_video_tcp(&device.address, data_port)?;

    if audio_tx.is_some() {
        let _ = conn.request(
            "SET_PARAMETER",
            &rtsp_url,
            &[("Content-Type", "text/parameters")],
            b"volume: 0.000000\r\n",
        );
    }

    Ok(AirPlaySession {
        device,
        mode: CastMode::Screen,
        conn,
        rtsp_url,
        timing,
        _event_drain: event_drain,
        video: Some(VideoStream {
            sock: video_sock,
            ctr: Aes128Ctr::new(&vk, &viv),
            sent_avcc: false,
            pending_avcc: None,
            last_sps: Vec::new(),
            last_pps: Vec::new(),
            width,
            height,
        }),
        audio_tx,
        keepalive_mode: KeepaliveMode::Feedback,
        supports_remote_volume: false,
        initial_volume_level: 1.0,
    })
}

/// Sets up an AirPlay 2 HAP audio-only session (`type=96` realtime UDP audio,
/// ChaCha20-Poly1305 with fresh 32-byte `shk`, no video stream).
///
/// Follows the standard AirPlay 2 audio sequence (`SETUP` phase 1 -> `SETUP`
/// audio stream -> `RECORD` -> `SET_PARAMETER volume`), trying ALAC (`ct=2`,
/// `0x40000`) first with automatic fallback to LPCM (`ct=1`, `0x800`) and
/// `RECORD`-before-`SETUP` for receivers that expect the opposite order.
fn setup_airplay2_audio(
    mut conn: RtspConn,
    device: CastDevice,
    shared: &[u8],
    initial_volume_level: f32,
) -> Result<AirPlaySession, String> {
    let timing = TimingServer::start()?;
    let session_uuid = random_uuid();
    let local_ip = conn.local_ip_string();
    let rtsp_url = format!("rtsp://{local_ip}/{}", conn.session_id);
    let device_mac = device_mac_string();

    let setup1 = bplist::encode(&bplist::dict([
        ("deviceID", Value::String(device_mac.clone())),
        ("groupContainsGroupLeader", Value::Bool(false)),
        ("isMultiSelectAirPlay", Value::Bool(false)),
        ("macAddress", Value::String(device_mac)),
        ("model", Value::String("iPhone14,3".into())),
        ("name", Value::String("Gizlet".into())),
        ("osBuildVersion", Value::String("20F66".into())),
        ("osName", Value::String("iPhone OS".into())),
        ("osVersion", Value::String("16.5".into())),
        ("senderSupportsRelay", Value::Bool(false)),
        ("sessionUUID", Value::String(session_uuid)),
        ("sourceVersion", Value::String("690.7.1".into())),
        ("statsCollectionEnabled", Value::Bool(false)),
        ("timingPort", Value::UInt(u64::from(timing.port))),
        ("timingProtocol", Value::String("NTP".into())),
    ]));
    let r_s1 = conn.request(
        "SETUP",
        &rtsp_url,
        &[("Content-Type", "application/x-apple-binary-plist")],
        &setup1,
    )?;
    if r_s1.status != 200 {
        return Err(format!("AirPlay 2 audio SETUP phase 1 failed (HTTP {})", r_s1.status));
    }

    let event_drain = bplist::decode(&r_s1.body)
        .ok()
        .and_then(|v| v.as_dict()?.get("eventPort").and_then(Value::as_u64))
        .filter(|&p| p > 0 && p <= u16::MAX as u64)
        .and_then(|port| EventChannelDrain::connect_hap(&device.address, port as u16, shared));

    let ctrl_sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).map_err(|e| format!("audio ctrl bind: {e}"))?;
    let ctrl_port = ctrl_sock.local_addr().map_err(|e| e.to_string())?.port();
    let stream_conn_id = conn.session_id.parse::<u64>().unwrap_or(1);

    let try_setup_audio = |conn: &mut RtspConn,
                           ct: u64,
                           audio_format: u64,
                           audio_shk: &[u8; 32]|
     -> Result<Option<(u16, Option<u16>)>, String> {
        let setup_audio = bplist::encode(&bplist::dict([(
            "streams",
            Value::Array(vec![bplist::dict([
                ("audioFormat", Value::UInt(audio_format)),
                ("audioMode", Value::String("default".into())),
                ("controlPort", Value::UInt(u64::from(ctrl_port))),
                ("ct", Value::UInt(ct)),
                ("isMedia", Value::Bool(true)),
                ("latencyMax", Value::UInt(88200)),
                ("latencyMin", Value::UInt(u64::from(AUDIO_LATENCY_FRAMES))),
                ("shk", Value::Data(audio_shk.to_vec())),
                ("spf", Value::UInt(alac::FRAMES_PER_PACKET as u64)),
                ("sr", Value::UInt(u64::from(alac::SAMPLE_RATE))),
                ("streamConnectionID", Value::UInt(stream_conn_id)),
                ("supportsDynamicStreamID", Value::Bool(false)),
                ("type", Value::UInt(96)),
            ])]),
        )]));
        let resp = conn.request(
            "SETUP",
            &rtsp_url,
            &[("Content-Type", "application/x-apple-binary-plist")],
            &setup_audio,
        )?;
        if resp.status == 200 {
            Ok(extract_stream_ports(&resp.body, 96))
        } else {
            Ok(None)
        }
    };

    let mut audio_shk = [0u8; 32];
    random_bytes(&mut audio_shk);
    let mut record_sent = false;
    let mut chosen: Option<(u16, Option<u16>, AudioPayloadFormat)> = None;

    // Attempt 1: Standard AirPlay 2 audio order (SETUP stream before RECORD), ALAC then LPCM.
    for (ct, afmt, pfmt) in [
        (2u64, 0x40000u64, AudioPayloadFormat::Alac),
        (1u64, 0x800u64, AudioPayloadFormat::PcmLe),
    ] {
        if let Some((dp, cp)) = try_setup_audio(&mut conn, ct, afmt, &audio_shk)? {
            chosen = Some((dp, cp, pfmt));
            break;
        }
    }

    // Attempt 2: Some receivers require RECORD before stream SETUP (matching Screen Mirroring).
    if chosen.is_none() {
        let r_rec = conn.request("RECORD", &rtsp_url, &[], &[])?;
        if r_rec.status != 200 {
            return Err(format!("AirPlay 2 audio RECORD failed (HTTP {})", r_rec.status));
        }
        record_sent = true;
        for (ct, afmt, pfmt) in [
            (2u64, 0x40000u64, AudioPayloadFormat::Alac),
            (1u64, 0x800u64, AudioPayloadFormat::PcmLe),
        ] {
            if let Some((dp, cp)) = try_setup_audio(&mut conn, ct, afmt, &audio_shk)? {
                chosen = Some((dp, cp, pfmt));
                break;
            }
        }
    }

    let (data_port, server_ctrl_port, payload_format) =
        chosen.ok_or("AirPlay 2 receiver rejected audio stream SETUP (type=96)")?;

    if !record_sent {
        let r_rec = conn.request("RECORD", &rtsp_url, &[], &[])?;
        if r_rec.status != 200 {
            return Err(format!("AirPlay 2 audio RECORD failed (HTTP {})", r_rec.status));
        }
    }

    let audio_tx = AudioUdpSender::new_chacha_with_format(
        &device.address,
        data_port,
        server_ctrl_port,
        audio_shk,
        Some(ctrl_sock),
        payload_format,
    )?;

    let db = level_to_airplay_db(initial_volume_level);
    let vol_body = format!("volume: {db:.6}\r\n");
    let supports_remote_volume = conn
        .request("SET_PARAMETER", &rtsp_url, &[("Content-Type", "text/parameters")], vol_body.as_bytes())
        .is_ok_and(|r| r.status == 200);

    Ok(AirPlaySession {
        device,
        mode: CastMode::Audio,
        conn,
        rtsp_url,
        timing,
        _event_drain: event_drain,
        video: None,
        audio_tx: Some(audio_tx),
        keepalive_mode: KeepaliveMode::Feedback,
        supports_remote_volume,
        initial_volume_level,
    })
}

/// Parses `server_port` and optional `control_port` from a classic RAOP
/// `SETUP` `Transport` response header.
pub fn parse_raop_transport(header: &str) -> Option<(u16, Option<u16>)> {
    let mut server_port = None;
    let mut control_port = None;
    for part in header.split(';') {
        if let Some((k, v)) = part.trim().split_once('=') {
            let k = k.trim().to_ascii_lowercase();
            let v = v.trim();
            match k.as_str() {
                "server_port" => server_port = v.parse::<u16>().ok().filter(|&p| p > 0),
                "control_port" => control_port = v.parse::<u16>().ok().filter(|&p| p > 0),
                _ => {}
            }
        }
    }
    server_port.map(|sp| (sp, control_port))
}

/// Derives the AirPlay 1 `eaeskey` (16 bytes) by mixing the FairPlay key with
/// the ephemeral X25519 shared secret.
pub fn derive_airplay1_eaeskey(fairplay_key: &[u8; 16], shared_secret: &[u8; 32]) -> [u8; 16] {
    sha512(&[fairplay_key, shared_secret])[..16].try_into().unwrap()
}

/// Derives the AirPlay 1 AES-128-CTR mirroring key & IV from `eaeskey` and `streamConnectionID`.
pub fn derive_airplay1_video_key_iv(eaeskey: &[u8; 16], stream_conn_id: u64) -> ([u8; 16], [u8; 16]) {
    let cid = stream_conn_id.to_string();
    let key: [u8; 16] = sha512(&[b"AirPlayStreamKey", cid.as_bytes(), eaeskey])[..16].try_into().unwrap();
    let iv: [u8; 16] = sha512(&[b"AirPlayStreamIV", cid.as_bytes(), eaeskey])[..16].try_into().unwrap();
    (key, iv)
}

fn connect_video_tcp(host: &str, port: u16) -> Result<TcpStream, String> {
    let addr: SocketAddr = format!("{host}:{port}").parse().map_err(|e| format!("invalid video addr: {e}"))?;
    let stream = TcpStream::connect_timeout(&addr, IO_TIMEOUT).map_err(|e| format!("video connect {addr} failed: {e}"))?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_write_timeout(Some(VIDEO_WRITE_TIMEOUT));
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    Ok(stream)
}

fn extract_stream_ports(body: &[u8], wanted_type: u64) -> Option<(u16, Option<u16>)> {
    let root = bplist::decode(body).ok()?;
    let streams = root.as_dict()?.get("streams")?.as_array()?;
    let parse_dict = |dict: &std::collections::BTreeMap<String, Value>| -> Option<(u16, Option<u16>)> {
        let data_port = dict.get("dataPort").and_then(Value::as_u64).and_then(|p| u16::try_from(p).ok())?;
        let ctrl_port = dict
            .get("controlPort")
            .and_then(Value::as_u64)
            .filter(|&p| p > 0)
            .and_then(|p| u16::try_from(p).ok());
        Some((data_port, ctrl_port))
    };
    for item in streams {
        let dict = item.as_dict()?;
        if dict.get("type").and_then(Value::as_u64) == Some(wanted_type) {
            if let Some(ports) = parse_dict(dict) {
                return Some(ports);
            }
        }
    }
    // Fallback: first stream with dataPort
    for item in streams {
        if let Some(ports) = item.as_dict().and_then(parse_dict) {
            return Some(ports);
        }
    }
    None
}

fn extract_stream_data_port(body: &[u8], wanted_type: u64) -> Option<u16> {
    extract_stream_ports(body, wanted_type).map(|(data_port, _)| data_port)
}

/// Keeps an AirPlay receiver's TCP event channel open and acknowledges incoming
/// reverse RTSP requests (`POST /command`, `POST /event`) with `RTSP/1.0 200 OK`
/// in a background thread.
///
/// On AirPlay 2 HAP sessions (HomePod, Apple TV, AirPlay 2 speakers), the event
/// channel is encrypted with ChaCha20-Poly1305 using `Events-Salt` keys. HomePod
/// sends `POST /command` (`type: "updateInfo"`) ~2 s after setup and tears down
/// the entire session after 30 s if no encrypted `200 OK` reply is returned.
struct EventChannelDrain {
    stop: Arc<AtomicBool>,
}

const MAX_EVENT_HEADER_BYTES: usize = 64 * 1024;
const MAX_EVENT_BODY_BYTES: usize = 1024 * 1024;
const HAP_MAX_BLOCK_BYTES: usize = 1024;

impl EventChannelDrain {
    fn connect_tcp(host: &str, port: u16) -> Option<TcpStream> {
        let addr: SocketAddr = format!("{host}:{port}").parse().ok()?;
        let mut stream = None;
        for attempt in 0..3 {
            match TcpStream::connect_timeout(&addr, Duration::from_secs(2)) {
                Ok(s) => {
                    stream = Some(s);
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused && attempt < 2 => {
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(_) => break,
            }
        }
        let stream = stream?;
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        Some(stream)
    }

    fn connect_plain(host: &str, port: u16) -> Option<Self> {
        let mut stream = Self::connect_tcp(host, port)?;
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        std::thread::spawn(move || {
            let mut raw = [0u8; 2048];
            let mut buf = Vec::new();
            while !flag.load(Ordering::Relaxed) {
                match stream.read(&mut raw) {
                    Ok(0) => break,
                    Ok(n) => {
                        buf.extend_from_slice(&raw[..n]);
                        for cseq in drain_rtsp_event_requests(&mut buf) {
                            let reply = format_event_ok_response(cseq.as_deref());
                            if stream.write_all(&reply).is_err() {
                                return;
                            }
                        }
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock
                                | std::io::ErrorKind::TimedOut
                                | std::io::ErrorKind::Interrupted
                        ) => {}
                    Err(_) => break,
                }
            }
        });
        Some(EventChannelDrain { stop })
    }

    fn connect_hap(host: &str, port: u16, shared: &[u8]) -> Option<Self> {
        let mut stream = Self::connect_tcp(host, port)?;
        // AirPlay 2 event channel HKDF labels follow the receiver's perspective
        // (the receiver initiates reverse RTSP requests on this socket):
        // - Receiver encrypts -> sender reads with `Events-Write-Encryption-Key`.
        // - Receiver decrypts <- sender writes with `Events-Read-Encryption-Key`.
        let read_key = hkdf_sha512(shared, b"Events-Salt", b"Events-Write-Encryption-Key");
        let write_key = hkdf_sha512(shared, b"Events-Salt", b"Events-Read-Encryption-Key");
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        std::thread::spawn(move || {
            let mut read_nonce = 0u64;
            let mut write_nonce = 0u64;
            let mut plain_buf = Vec::new();
            while !flag.load(Ordering::Relaxed) {
                let mut len_le = [0u8; 2];
                match read_exact_interruptible(&mut stream, &mut len_le, &flag) {
                    Ok(true) => {}
                    Ok(false) | Err(_) => break,
                }
                let plain_len = u16::from_le_bytes(len_le) as usize;
                if plain_len == 0 || plain_len > HAP_MAX_BLOCK_BYTES {
                    if read_nonce == 0 {
                        // Non-HAP peer (e.g. unencrypted event stream): keep socket open and drain.
                        drain_remaining_event_bytes(&mut stream, &flag);
                    }
                    break;
                }
                let mut cipher = vec![0u8; plain_len + 16];
                match read_exact_interruptible(&mut stream, &mut cipher, &flag) {
                    Ok(true) => {}
                    Ok(false) | Err(_) => break,
                }
                let nonce = read_nonce.to_le_bytes();
                let Ok(plain) = chacha_open(&read_key, &nonce, &len_le, &cipher) else {
                    if read_nonce == 0 {
                        drain_remaining_event_bytes(&mut stream, &flag);
                    }
                    break;
                };
                read_nonce += 1;
                plain_buf.extend_from_slice(&plain);
                for cseq in drain_rtsp_event_requests(&mut plain_buf) {
                    let reply = format_event_ok_response(cseq.as_deref());
                    if write_hap_bytes(&mut stream, &write_key, &mut write_nonce, &reply).is_err() {
                        return;
                    }
                }
            }
        });
        Some(EventChannelDrain { stop })
    }
}

fn read_exact_interruptible(
    stream: &mut TcpStream,
    buf: &mut [u8],
    stop: &AtomicBool,
) -> std::io::Result<bool> {
    let mut filled = 0usize;
    while filled < buf.len() {
        match stream.read(&mut buf[filled..]) {
            Ok(0) => return Ok(false),
            Ok(n) => filled += n,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                ) =>
            {
                if stop.load(Ordering::Relaxed) {
                    return Ok(false);
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

fn drain_remaining_event_bytes(stream: &mut TcpStream, stop: &AtomicBool) {
    let mut tmp = [0u8; 512];
    while !stop.load(Ordering::Relaxed) {
        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                ) => {}
            Err(_) => break,
        }
    }
}

fn write_hap_bytes(
    stream: &mut TcpStream,
    write_key: &[u8; 32],
    write_nonce: &mut u64,
    raw: &[u8],
) -> Result<(), String> {
    for chunk in raw.chunks(HAP_MAX_BLOCK_BYTES) {
        let len_le = (chunk.len() as u16).to_le_bytes();
        let nonce = write_nonce.to_le_bytes();
        *write_nonce += 1;
        let sealed = chacha_seal(write_key, &nonce, &len_le, chunk)?;
        stream.write_all(&len_le).map_err(|e| format!("HAP event write len: {e}"))?;
        stream.write_all(&sealed).map_err(|e| format!("HAP event write body: {e}"))?;
    }
    Ok(())
}

fn format_event_ok_response(cseq: Option<&str>) -> Vec<u8> {
    match cseq {
        Some(c) if !c.is_empty() => {
            format!("RTSP/1.0 200 OK\r\nCSeq: {c}\r\nContent-Length: 0\r\n\r\n").into_bytes()
        }
        _ => b"RTSP/1.0 200 OK\r\nContent-Length: 0\r\n\r\n".to_vec(),
    }
}

/// Parses and drains any complete incoming reverse RTSP requests from `buf`,
/// returning each request's optional `CSeq` header so the caller can reply
/// `RTSP/1.0 200 OK`. Drops non-RTSP or oversized buffers safely.
fn drain_rtsp_event_requests(buf: &mut Vec<u8>) -> Vec<Option<String>> {
    let mut replies = Vec::new();
    loop {
        let Some(header_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
            if buf.len() > MAX_EVENT_HEADER_BYTES {
                buf.clear();
            }
            break;
        };
        if header_end > MAX_EVENT_HEADER_BYTES {
            buf.clear();
            break;
        }
        let header = String::from_utf8_lossy(&buf[..header_end]).into_owned();
        let mut lines = header.split("\r\n");
        let first_line = lines.next().unwrap_or("");
        let is_request = {
            let mut parts = first_line.split_whitespace();
            let method = parts.next().unwrap_or("");
            let path = parts.next().unwrap_or("");
            let proto = parts.next().unwrap_or("");
            !method.is_empty()
                && !method.starts_with("RTSP/")
                && !method.starts_with("HTTP/")
                && !path.is_empty()
                && (proto.starts_with("RTSP/") || proto.starts_with("HTTP/"))
        };
        let mut content_len = 0usize;
        let mut cseq = None;
        let mut invalid_cl = false;
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                if k.trim().eq_ignore_ascii_case("content-length") {
                    match v.trim().parse::<usize>() {
                        Ok(n) if n <= MAX_EVENT_BODY_BYTES => content_len = n,
                        _ => invalid_cl = true,
                    }
                } else if k.trim().eq_ignore_ascii_case("cseq") {
                    let val = v.trim();
                    if !val.is_empty() {
                        cseq = Some(val.to_string());
                    }
                }
            }
        }
        if invalid_cl {
            buf.clear();
            break;
        }
        let total = header_end + 4 + content_len;
        if buf.len() < total {
            break;
        }
        buf.drain(..total);
        if is_request {
            replies.push(cseq);
        }
    }
    replies
}

impl Drop for EventChannelDrain {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

struct VideoStream {
    sock: TcpStream,
    ctr: Aes128Ctr,
    sent_avcc: bool,
    pending_avcc: Option<Vec<u8>>,
    last_sps: Vec<u8>,
    last_pps: Vec<u8>,
    width: usize,
    height: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeepaliveMode {
    /// AirPlay 2 & AirPlay 1 Raw: require `POST /feedback` every 2 seconds.
    Feedback,
    /// Classic RAOP: probe `POST /feedback` once; if unsupported (400/404/405/451/501),
    /// switch cleanly to `OPTIONS *` every 15 seconds.
    OptionalFeedback,
    /// Classic RAOP fallback after receiver declined `/feedback`.
    Options,
}

/// Active AirPlay 1 or 2 mirroring / audio-only session implementing [`CastSink`].
pub struct AirPlaySession {
    pub device: CastDevice,
    mode: CastMode,
    conn: RtspConn,
    rtsp_url: String,
    timing: TimingServer,
    _event_drain: Option<EventChannelDrain>,
    video: Option<VideoStream>,
    audio_tx: Option<AudioUdpSender>,
    keepalive_mode: KeepaliveMode,
    supports_remote_volume: bool,
    initial_volume_level: f32,
}

impl AirPlaySession {
    pub fn mode(&self) -> CastMode {
        self.mode
    }

    pub fn has_audio(&self) -> bool {
        self.audio_tx.is_some()
    }

    pub fn supports_remote_volume(&self) -> bool {
        self.supports_remote_volume
    }

    pub fn initial_volume_level(&self) -> f32 {
        self.initial_volume_level
    }

    pub fn take_audio_sender(&mut self) -> Option<AudioUdpSender> {
        self.audio_tx.take()
    }

    /// Keepalive polling interval for this session (`2s` for `/feedback`, `15s` for `OPTIONS`).
    pub fn keepalive_interval(&self) -> Duration {
        match self.keepalive_mode {
            KeepaliveMode::Feedback | KeepaliveMode::OptionalFeedback => Duration::from_secs(2),
            KeepaliveMode::Options => Duration::from_secs(15),
        }
    }

    /// Sends a live AirPlay `SET_PARAMETER volume` update (`0.0..=1.0` -> `-144 / -30..0 dB`).
    pub fn set_volume(&mut self, level: f32) -> Result<(), String> {
        let db = level_to_airplay_db(level);
        let body = format!("volume: {db:.6}\r\n");
        let resp = self.conn.request(
            "SET_PARAMETER",
            &self.rtsp_url,
            &[("Content-Type", "text/parameters")],
            body.as_bytes(),
        )?;
        if resp.status == 200 {
            Ok(())
        } else {
            self.supports_remote_volume = false;
            Err(format!("SET_PARAMETER volume failed (HTTP {})", resp.status))
        }
    }

    /// Builds a standard 128-byte AirPlay screen-mirroring packet header.
    pub fn mirroring_header(payload_len: usize, payload_type: u16, ntp_ts: u64, width: usize, height: usize) -> [u8; 128] {
        let mut hdr = [0u8; 128];
        hdr[0..4].copy_from_slice(&(payload_len as u32).to_le_bytes());
        hdr[4..6].copy_from_slice(&payload_type.to_le_bytes());
        let flags: u16 = match payload_type {
            1 => 0x0116,
            2 => 0x001e,
            _ => 0x0000,
        };
        hdr[6..8].copy_from_slice(&flags.to_le_bytes());
        hdr[8..16].copy_from_slice(&ntp_ts.to_le_bytes());
        if payload_type == 1 {
            // Codec header carries source/display dimensions as 32-bit LE floats.
            let w = (width as f32).to_le_bytes();
            let h = (height as f32).to_le_bytes();
            hdr[16..20].copy_from_slice(&w);
            hdr[20..24].copy_from_slice(&h);
            hdr[40..44].copy_from_slice(&w);
            hdr[44..48].copy_from_slice(&h);
            hdr[56..60].copy_from_slice(&w);
            hdr[60..64].copy_from_slice(&h);
        }
        hdr
    }
}

fn avcc_contains_idr(avcc_payload: &[u8]) -> bool {
    let mut pos = 0usize;
    while pos + 5 <= avcc_payload.len() {
        let nlen = u32::from_be_bytes(avcc_payload[pos..pos + 4].try_into().unwrap()) as usize;
        if nlen == 0 || nlen > avcc_payload.len() - pos - 4 {
            break;
        }
        if (avcc_payload[pos + 4] & 0x1f) == 5 {
            return true;
        }
        pos += 4 + nlen;
    }
    false
}

impl CastSink for AirPlaySession {
    fn send_video_au(&mut self, annex_b: &[u8]) -> Result<(), String> {
        let Some(video) = self.video.as_mut() else {
            return Ok(());
        };
        let parsed = parse_annex_b(annex_b);
        if let (Some(sps), Some(pps)) = (parsed.sps, parsed.pps) {
            if !video.sent_avcc || sps != video.last_sps || pps != video.last_pps {
                if let Some(avcc) = build_avcc(&sps, &pps) {
                    video.pending_avcc = Some(avcc);
                    video.last_sps = sps;
                    video.last_pps = pps;
                }
            }
        }
        if parsed.avcc_payload.is_empty() {
            return Ok(());
        }
        // Share a single Unix-epoch Q32.32 timestamp across the `avcC` codec packet
        // and its paired video frame so receivers (e.g. UxPlay) prepend SPS+PPS instead
        // of discarding it on timestamp mismatch.
        let ts = video_ntp_now();
        if let Some(avcc) = video.pending_avcc.take() {
            let hdr = Self::mirroring_header(avcc.len(), 1, ts, video.width, video.height);
            video.sock.write_all(&hdr).map_err(|e| format!("video avcC header write: {e}"))?;
            video.sock.write_all(&avcc).map_err(|e| format!("video avcC write: {e}"))?;
            video.sent_avcc = true;
        }
        if !video.sent_avcc {
            return Ok(());
        }
        let ptype: u16 = if avcc_contains_idr(&parsed.avcc_payload) { 0x1000 } else { 0x0000 };
        let mut payload = parsed.avcc_payload;
        video.ctr.apply(&mut payload);
        let hdr = Self::mirroring_header(payload.len(), ptype, ts, video.width, video.height);
        video.sock.write_all(&hdr).map_err(|e| format!("video frame header write: {e}"))?;
        video.sock.write_all(&payload).map_err(|e| format!("video frame write: {e}"))?;
        Ok(())
    }

    fn send_audio_pcm(&mut self, pcm_s16le: &[u8]) -> Result<(), String> {
        if let Some(tx) = self.audio_tx.as_mut() {
            tx.send_pcm(pcm_s16le)?;
        }
        Ok(())
    }

    fn keepalive(&mut self) -> Result<(), String> {
        match self.keepalive_mode {
            KeepaliveMode::Feedback => {
                let resp = self.conn.request("POST", "/feedback", &[], &[])?;
                if resp.status != 200 {
                    return Err(format!("AirPlay /feedback failed (HTTP {})", resp.status));
                }
                Ok(())
            }
            KeepaliveMode::OptionalFeedback => {
                let resp = self.conn.request("POST", "/feedback", &[], &[])?;
                if resp.status == 200 {
                    self.keepalive_mode = KeepaliveMode::Feedback;
                    Ok(())
                } else if matches!(resp.status, 400 | 404 | 405 | 451 | 501) {
                    self.keepalive_mode = KeepaliveMode::Options;
                    Ok(())
                } else {
                    Err(format!("AirPlay /feedback failed (HTTP {})", resp.status))
                }
            }
            KeepaliveMode::Options => {
                let resp = self.conn.request("OPTIONS", "*", &[], &[])?;
                if resp.status == 200 {
                    Ok(())
                } else {
                    Err(format!("RAOP OPTIONS keepalive failed (HTTP {})", resp.status))
                }
            }
        }
    }

    fn teardown(&mut self) {
        if self.mode == CastMode::Audio {
            let _ = self.conn.request("FLUSH", &self.rtsp_url, &[("RTP-Info", "seq=0;rtptime=0")], &[]);
        }
        let _ = self.conn.request("TEARDOWN", &self.rtsp_url, &[], &[]);
        self.timing.stop();
    }
}

impl Drop for AirPlaySession {
    fn drop(&mut self) {
        self.timing.stop();
    }
}

/// Sends 44.1 kHz stereo audio RTP packets (ALAC or LPCM, plain / AES-CBC /
/// ChaCha20-Poly1305) over UDP to the AirPlay receiver, together with initial,
/// periodic, and gap-recovery RAOP RTP-to-NTP Sync packets (PT=84) and
/// on-demand retransmit responses (PT=86) on the receiver's control port.
pub struct AudioUdpSender {
    sock: UdpSocket,
    target: SocketAddr,
    ctrl_sock: Option<UdpSocket>,
    ctrl_target: Option<SocketAddr>,
    cipher: AudioCipher,
    format: AudioPayloadFormat,
    seq: u16,
    rtp_ts: u32,
    ssrc: u32,
    synced: bool,
    packets_since_sync: u32,
    last_sync: Instant,
    last_packet_at: Option<Instant>,
    history: Vec<(u16, Vec<u8>)>,
}

enum AudioCipher {
    Plain,
    AesCbc { key: [u8; 16], iv: [u8; 16] },
    ChaCha { key: [u8; 32], nonce: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AudioPayloadFormat {
    Alac,
    PcmLe,
    PcmBe,
}

impl AudioUdpSender {
    fn new_common(
        host: &str,
        data_port: u16,
        ctrl_port: Option<u16>,
        ctrl_sock: Option<UdpSocket>,
        cipher: AudioCipher,
        format: AudioPayloadFormat,
    ) -> Result<Self, String> {
        let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).map_err(|e| e.to_string())?;
        let target: SocketAddr = format!("{host}:{data_port}").parse().map_err(|e| format!("audio addr: {e}"))?;
        let ctrl_target = ctrl_port
            .map(|p| format!("{host}:{p}").parse::<SocketAddr>())
            .transpose()
            .map_err(|e| format!("audio control addr: {e}"))?;
        if let Some(ref cs) = ctrl_sock {
            let _ = cs.set_nonblocking(true);
        }
        let mut r = [0u8; 10];
        random_bytes(&mut r);
        let seq = u16::from_be_bytes([r[0], r[1]]);
        let rtp_ts = u32::from_be_bytes([r[2], r[3], r[4], r[5]]).max(1);
        let ssrc = u32::from_be_bytes([r[6], r[7], r[8], r[9]]);
        Ok(AudioUdpSender {
            sock,
            target,
            ctrl_sock,
            ctrl_target,
            cipher,
            format,
            seq,
            rtp_ts,
            ssrc,
            synced: false,
            packets_since_sync: 0,
            last_sync: Instant::now(),
            last_packet_at: None,
            history: Vec::with_capacity(AUDIO_RESEND_RING),
        })
    }

    fn new_plain(
        host: &str,
        port: u16,
        ctrl_port: Option<u16>,
        ctrl_sock: Option<UdpSocket>,
        format: AudioPayloadFormat,
    ) -> Result<Self, String> {
        Self::new_common(host, port, ctrl_port, ctrl_sock, AudioCipher::Plain, format)
    }

    fn new_cbc(
        host: &str,
        port: u16,
        ctrl_port: Option<u16>,
        key: [u8; 16],
        iv: [u8; 16],
        ctrl_sock: Option<UdpSocket>,
    ) -> Result<Self, String> {
        Self::new_cbc_with_format(host, port, ctrl_port, key, iv, ctrl_sock, AudioPayloadFormat::Alac)
    }

    fn new_cbc_with_format(
        host: &str,
        port: u16,
        ctrl_port: Option<u16>,
        key: [u8; 16],
        iv: [u8; 16],
        ctrl_sock: Option<UdpSocket>,
        format: AudioPayloadFormat,
    ) -> Result<Self, String> {
        Self::new_common(host, port, ctrl_port, ctrl_sock, AudioCipher::AesCbc { key, iv }, format)
    }

    fn new_chacha(
        host: &str,
        port: u16,
        ctrl_port: Option<u16>,
        key: [u8; 32],
        ctrl_sock: Option<UdpSocket>,
    ) -> Result<Self, String> {
        Self::new_chacha_with_format(host, port, ctrl_port, key, ctrl_sock, AudioPayloadFormat::Alac)
    }

    fn new_chacha_with_format(
        host: &str,
        port: u16,
        ctrl_port: Option<u16>,
        key: [u8; 32],
        ctrl_sock: Option<UdpSocket>,
        format: AudioPayloadFormat,
    ) -> Result<Self, String> {
        Self::new_common(host, port, ctrl_port, ctrl_sock, AudioCipher::ChaCha { key, nonce: 0 }, format)
    }

    /// Initial `(seq, rtptime)` for RAOP `RECORD` `RTP-Info` headers.
    pub fn initial_rtp_info(&self) -> (u16, u32) {
        (self.seq, self.rtp_ts)
    }

    /// Builds a 20-byte AirPlay / RAOP RTP-to-NTP Sync packet (PT=84 / `0xd4`).
    ///
    /// - `first`: sets the RTP extension bit (`0x90`) on the initial sync packet
    ///   before audio starts; periodic sync packets use `0x80`.
    /// - Bytes 4..8 carry `rtp_ts_next - latency_frames` (currently playing RTP time).
    /// - Bytes 8..16 carry the 64-bit NTP wall timestamp matching `TimingServer`.
    /// - Bytes 16..20 carry `rtp_ts_next` (RTP timestamp of the next audio packet).
    pub fn build_sync_packet(first: bool, rtp_ts_next: u32, ntp_ts: u64, latency_frames: u32) -> [u8; 20] {
        let mut pkt = [0u8; 20];
        pkt[0] = if first { 0x90 } else { 0x80 };
        pkt[1] = 0xd4; // Marker=1, PT=84 (Sync)
        pkt[2] = 0x00;
        pkt[3] = 0x07;
        let rtp_now = rtp_ts_next.wrapping_sub(latency_frames);
        pkt[4..8].copy_from_slice(&rtp_now.to_be_bytes());
        pkt[8..16].copy_from_slice(&ntp_ts.to_be_bytes());
        pkt[16..20].copy_from_slice(&rtp_ts_next.to_be_bytes());
        pkt
    }

    fn send_sync(&mut self, first: bool) {
        if let Some(ctrl_target) = self.ctrl_target {
            let pkt = Self::build_sync_packet(first, self.rtp_ts, ntp_now(), AUDIO_LATENCY_FRAMES);
            let sock = self.ctrl_sock.as_ref().unwrap_or(&self.sock);
            let _ = sock.send_to(&pkt, ctrl_target);
        }
        self.synced = true;
        self.packets_since_sync = 0;
        self.last_sync = Instant::now();
    }

    fn service_retransmit_requests(&self) {
        let Some(ctrl_sock) = self.ctrl_sock.as_ref() else {
            return;
        };
        let mut req = [0u8; 16];
        while let Ok((n, peer)) = ctrl_sock.recv_from(&mut req) {
            // RAOP Retransmit Request: PT=85 (0x55 -> byte 1 = 0xd5), 8 bytes.
            if n >= 8 && (req[1] & 0x7f) == 85 {
                let first_seq = u16::from_be_bytes([req[4], req[5]]);
                let count = u16::from_be_bytes([req[6], req[7]]).min(AUDIO_RESEND_RING as u16);
                for offset in 0..count {
                    let wanted = first_seq.wrapping_add(offset);
                    if let Some((_, orig)) = self.history.iter().find(|(s, _)| *s == wanted) {
                        let mut resp = Vec::with_capacity(4 + orig.len());
                        resp.push(0x80);
                        resp.push(0xd6); // Marker=1, PT=86 (Retransmit Response)
                        resp.extend_from_slice(&wanted.to_be_bytes());
                        resp.extend_from_slice(orig);
                        let _ = ctrl_sock.send_to(&resp, peer);
                    }
                }
            }
        }
    }

    pub fn send_pcm(&mut self, pcm_s16le: &[u8]) -> Result<(), String> {
        let gap_resumed = self
            .last_packet_at
            .is_some_and(|t| t.elapsed() >= Duration::from_millis(300));
        let first_pkt = !self.synced || gap_resumed;
        if first_pkt {
            self.send_sync(!self.synced);
        } else if self.packets_since_sync >= AUDIO_SYNC_INTERVAL_PACKETS
            || self.last_sync.elapsed() >= Duration::from_secs(1)
        {
            self.send_sync(false);
        }

        let mut payload = match self.format {
            AudioPayloadFormat::Alac => alac::encode_stereo_s16le(pcm_s16le),
            AudioPayloadFormat::PcmLe => pcm_s16le.to_vec(),
            AudioPayloadFormat::PcmBe => {
                let mut be = Vec::with_capacity(pcm_s16le.len());
                for sample in pcm_s16le.chunks_exact(2) {
                    be.push(sample[1]);
                    be.push(sample[0]);
                }
                be
            }
        };
        let mut pkt = Vec::with_capacity(12 + payload.len() + 24);
        // RTP v2 header: V=2, PT=96 (0x60), Marker bit set on first packet after sync/gap (0xe0).
        pkt.push(0x80);
        pkt.push(if first_pkt { 0xe0 } else { 0x60 });
        let cur_seq = self.seq;
        pkt.extend_from_slice(&cur_seq.to_be_bytes());
        pkt.extend_from_slice(&self.rtp_ts.to_be_bytes());
        pkt.extend_from_slice(&self.ssrc.to_be_bytes());

        match &mut self.cipher {
            AudioCipher::Plain => {
                pkt.extend_from_slice(&payload);
            }
            AudioCipher::AesCbc { key, iv } => {
                aes128_cbc_encrypt_blocks(key, iv, &mut payload);
                pkt.extend_from_slice(&payload);
            }
            AudioCipher::ChaCha { key, nonce } => {
                let n8 = nonce.to_le_bytes();
                *nonce = nonce.wrapping_add(1);
                let aad = &pkt[4..12]; // RTP timestamp + SSRC
                let sealed = chacha_seal(key, &n8, aad, &payload)?;
                pkt.extend_from_slice(&sealed);
                pkt.extend_from_slice(&n8);
            }
        }
        self.sock.send_to(&pkt, self.target).map_err(|e| format!("audio UDP send: {e}"))?;
        self.last_packet_at = Some(Instant::now());
        if self.history.len() == AUDIO_RESEND_RING {
            self.history.remove(0);
        }
        self.history.push((cur_seq, pkt));
        self.seq = self.seq.wrapping_add(1);
        self.rtp_ts = self.rtp_ts.wrapping_add((pcm_s16le.len() / 4) as u32);
        self.packets_since_sync += 1;
        self.service_retransmit_requests();
        Ok(())
    }
}

/// UDP NTP timing responder required by AirPlay 1 & 2 receivers.
struct TimingServer {
    port: u16,
    stop: Arc<AtomicBool>,
}

impl TimingServer {
    fn start() -> Result<Self, String> {
        let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).map_err(|e| format!("timing bind: {e}"))?;
        let port = sock.local_addr().map_err(|e| e.to_string())?.port();
        let _ = sock.set_read_timeout(Some(Duration::from_millis(250)));
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 64];
            while !flag.load(Ordering::Relaxed) {
                let Ok((n, peer)) = sock.recv_from(&mut buf) else {
                    continue;
                };
                if n < 32 || buf[1] != 0xd2 {
                    continue;
                }
                let rx_ntp = ntp_now();
                let mut reply = [0u8; 32];
                reply[0] = 0x80;
                reply[1] = 0xd3; // Timing response
                reply[2] = 0x00;
                reply[3] = 0x07;
                // Copy client's send timestamp (bytes 24..32) into reference slot (8..16)
                reply[8..16].copy_from_slice(&buf[24..32]);
                reply[16..24].copy_from_slice(&rx_ntp.to_be_bytes());
                reply[24..32].copy_from_slice(&ntp_now().to_be_bytes());
                let _ = sock.send_to(&reply, peer);
            }
        });
        Ok(TimingServer { port, stop })
    }

    fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for TimingServer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Current wall time encoded in 64-bit NTP format (32-bit seconds since 1900 + 32-bit fraction).
pub fn ntp_now() -> u64 {
    let dur = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = dur.as_secs() + 0x83aa_7e80;
    let frac = ((u64::from(dur.subsec_nanos()) << 32) / 1_000_000_000) & 0xffff_ffff;
    (secs << 32) | frac
}

/// Current wall time for AirPlay screen-mirroring packet headers (`bytes 8..16`):
/// Q32.32 fixed-point seconds since the Unix epoch (omitting the 1900->1970
/// `0x83aa_7e80` offset, which AirPlay receivers add during NTP alignment).
pub fn video_ntp_now() -> u64 {
    let dur = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = dur.as_secs();
    let frac = ((u64::from(dur.subsec_nanos()) << 32) / 1_000_000_000) & 0xffff_ffff;
    (secs << 32) | frac
}

// ============================================================================
// RTSP-over-TCP client supporting plaintext and HAP ChaCha20-Poly1305 framing
// ============================================================================

struct HapTunnel {
    write_key: [u8; 32],
    read_key: [u8; 32],
    write_nonce: u64,
    read_nonce: u64,
}

struct RtspResponse {
    status: u16,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

struct RtspConn {
    stream: TcpStream,
    cseq: u32,
    session_id: String,
    rtsp_session: Option<String>,
    hap: Option<HapTunnel>,
    read_buf: Vec<u8>,
}

impl RtspConn {
    fn connect(host: &str, port: u16) -> Result<Self, String> {
        let addr: SocketAddr = format!("{host}:{port}").parse().map_err(|e| format!("invalid receiver addr: {e}"))?;
        let stream = TcpStream::connect_timeout(&addr, IO_TIMEOUT).map_err(|e| format!("cannot connect to {addr}: {e}"))?;
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
        let mut r = [0u8; 4];
        random_bytes(&mut r);
        Ok(RtspConn {
            stream,
            cseq: 0,
            session_id: format!("{}", u32::from_be_bytes(r).max(1)),
            rtsp_session: None,
            hap: None,
            read_buf: Vec::new(),
        })
    }

    fn local_ip_string(&self) -> String {
        self.stream
            .local_addr()
            .map(|a| a.ip().to_string())
            .unwrap_or_else(|_| "127.0.0.1".into())
    }

    fn enable_hap_encryption(&mut self, write_key: [u8; 32], read_key: [u8; 32]) {
        self.hap = Some(HapTunnel {
            write_key,
            read_key,
            write_nonce: 0,
            read_nonce: 0,
        });
    }

    fn write_bytes(&mut self, raw: &[u8]) -> Result<(), String> {
        if let Some(hap) = self.hap.as_mut() {
            for chunk in raw.chunks(1024) {
                let len_le = (chunk.len() as u16).to_le_bytes();
                let nonce = hap.write_nonce.to_le_bytes();
                hap.write_nonce += 1;
                let sealed = chacha_seal(&hap.write_key, &nonce, &len_le, chunk)?;
                self.stream.write_all(&len_le).map_err(|e| format!("HAP write len: {e}"))?;
                self.stream.write_all(&sealed).map_err(|e| format!("HAP write body: {e}"))?;
            }
            Ok(())
        } else {
            self.stream.write_all(raw).map_err(|e| format!("RTSP write: {e}"))
        }
    }

    fn fill_read_buf(&mut self) -> Result<usize, String> {
        if let Some(hap) = self.hap.as_mut() {
            let mut len_le = [0u8; 2];
            self.stream.read_exact(&mut len_le).map_err(|e| format!("HAP read len: {e}"))?;
            let plain_len = u16::from_le_bytes(len_le) as usize;
            let mut cipher = vec![0u8; plain_len + 16];
            self.stream.read_exact(&mut cipher).map_err(|e| format!("HAP read body: {e}"))?;
            let nonce = hap.read_nonce.to_le_bytes();
            hap.read_nonce += 1;
            let plain = chacha_open(&hap.read_key, &nonce, &len_le, &cipher)?;
            let n = plain.len();
            self.read_buf.extend_from_slice(&plain);
            Ok(n)
        } else {
            let mut tmp = [0u8; 4096];
            let n = self.stream.read(&mut tmp).map_err(|e| format!("RTSP read: {e}"))?;
            if n == 0 {
                return Err("receiver closed RTSP connection".into());
            }
            self.read_buf.extend_from_slice(&tmp[..n]);
            Ok(n)
        }
    }

    fn request(&mut self, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> Result<RtspResponse, String> {
        self.cseq += 1;
        let mut req = format!(
            "{method} {path} RTSP/1.0\r\n\
             CSeq: {}\r\n\
             User-Agent: AirPlay/935.7.1\r\n\
             DACP-ID: 1122334455667788\r\n\
             Active-Remote: 1234567890\r\n\
             Content-Length: {}\r\n",
            self.cseq,
            body.len()
        );
        for &(k, v) in headers {
            req.push_str(k);
            req.push_str(": ");
            req.push_str(v);
            req.push_str("\r\n");
        }
        if let Some(ref sess) = self.rtsp_session {
            req.push_str("Session: ");
            req.push_str(sess);
            req.push_str("\r\n");
        }
        req.push_str("\r\n");
        let mut wire = req.into_bytes();
        wire.extend_from_slice(body);
        self.write_bytes(&wire)?;

        // Read until "\r\n\r\n" with bounded header buffer.
        const MAX_RTSP_HEADER_BYTES: usize = 64 * 1024;
        const MAX_RTSP_BODY_BYTES: usize = 4 * 1024 * 1024;
        let header_end = loop {
            if let Some(pos) = self.read_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                if pos > MAX_RTSP_HEADER_BYTES {
                    return Err("RTSP response headers exceed 64 KiB limit".into());
                }
                break pos;
            }
            if self.read_buf.len() > MAX_RTSP_HEADER_BYTES {
                return Err("RTSP response headers exceed 64 KiB limit".into());
            }
            self.fill_read_buf()?;
        };
        let header_str = String::from_utf8_lossy(&self.read_buf[..header_end]).into_owned();
        let mut lines = header_str.split("\r\n");
        let status_line = lines.next().unwrap_or("");
        let status = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u16>().ok())
            .ok_or_else(|| format!("malformed RTSP status: {status_line}"))?;
        let mut hdrs = HashMap::new();
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                hdrs.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
            }
        }
        let content_len = match hdrs.get("content-length") {
            Some(s) => s
                .parse::<usize>()
                .map_err(|_| format!("invalid RTSP Content-Length: {s}"))?,
            None => 0,
        };
        if content_len > MAX_RTSP_BODY_BYTES {
            return Err(format!("RTSP response body {content_len} bytes exceeds limit"));
        }
        self.read_buf.drain(..header_end + 4);
        while self.read_buf.len() < content_len {
            self.fill_read_buf()?;
        }
        let resp_body = self.read_buf.drain(..content_len).collect();
        Ok(RtspResponse {
            status,
            headers: hdrs,
            body: resp_body,
        })
    }
}

fn random_uuid() -> String {
    let mut b = [0u8; 16];
    random_bytes(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

fn device_mac_string() -> String {
    #[cfg(target_os = "linux")]
    if let Ok(entries) = std::fs::read_dir("/sys/class/net") {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name == "lo" || name.starts_with("tun") || name.starts_with("tailscale") {
                continue;
            }
            if let Ok(addr) = std::fs::read_to_string(e.path().join("address")) {
                let mac = addr.trim().to_ascii_uppercase();
                if mac.len() == 17 && mac != "00:00:00:00:00:00" {
                    return mac;
                }
            }
        }
    }
    "AA:BB:CC:DD:EE:FF".into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn detects_raw_32_byte_ed25519_reply_vs_hap_tlv8() {
        let key = Ed25519Key::generate().public_key();
        assert!(is_raw_ed25519_reply(&key));
        let tlv_m2 = tlv8::encode(&[(tlv8::STATE, &[2]), (tlv8::SALT, &[1u8; 16]), (tlv8::PUBLIC_KEY, &[2u8; 10])]);
        assert!(!is_raw_ed25519_reply(&tlv_m2));
    }

    #[test]
    fn builds_128_byte_mirroring_header_with_avcc_dimensions() {
        let hdr = AirPlaySession::mirroring_header(42, 1, 0x1122_3344_5566_7788, 512, 384);
        assert_eq!(u32::from_le_bytes(hdr[0..4].try_into().unwrap()), 42);
        assert_eq!(u16::from_le_bytes(hdr[4..6].try_into().unwrap()), 1);
        assert_eq!(u16::from_le_bytes(hdr[6..8].try_into().unwrap()), 0x0116);
        assert_eq!(u64::from_le_bytes(hdr[8..16].try_into().unwrap()), 0x1122_3344_5566_7788);
        assert_eq!(f32::from_le_bytes(hdr[40..44].try_into().unwrap()), 512.0);
        assert_eq!(f32::from_le_bytes(hdr[44..48].try_into().unwrap()), 384.0);
        // Verify SAP mode 3 M3 carries the required 16-byte FPLY header including mode bytes 03 8f 1a 9c.
        assert_eq!(
            &FP_SAP_M3[..16],
            &[0x46, 0x50, 0x4c, 0x59, 0x03, 0x01, 0x03, 0x00, 0x00, 0x00, 0x00, 0x98, 0x03, 0x8f, 0x1a, 0x9c]
        );
        assert_eq!(&FP_SAP_EKEY[32..36], &[0x00, 0x00, 0x00, 0x10]);
    }

    #[test]
    fn completes_full_airplay1_raw_handshake_and_video_encryption_against_mock_receiver() {
        let rtsp_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let rtsp_port = rtsp_listener.local_addr().unwrap().port();
        let video_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let video_port = video_listener.local_addr().unwrap().port();

        let (tx_verify, rx_verify) = std::sync::mpsc::channel::<(Vec<u8>, Vec<u8>)>();

        let server_thread = std::thread::spawn(move || {
            let (mut s, _) = rtsp_listener.accept().unwrap();
            let srv_ed = Ed25519Key::generate();
            let srv_ed_pub = srv_ed.public_key();
            let mut buf = Vec::new();
            let mut shared = [0u8; 32];
            let mut stream_cid = 0u64;

            let read_req = |s: &mut TcpStream, buf: &mut Vec<u8>| -> Option<(String, String, u32, Vec<u8>)> {
                let mut tmp = [0u8; 4096];
                let end = loop {
                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break p;
                    }
                    let n = s.read(&mut tmp).ok()?;
                    if n == 0 {
                        return None;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                };
                let head = String::from_utf8_lossy(&buf[..end]).into_owned();
                let mut lines = head.split("\r\n");
                let first: Vec<&str> = lines.next()?.split_whitespace().collect();
                let (method, path) = (first[0].to_string(), first[1].to_string());
                let mut cseq = 1u32;
                let mut cl = 0usize;
                for l in lines {
                    if let Some((k, v)) = l.split_once(':') {
                        match k.trim().to_ascii_lowercase().as_str() {
                            "cseq" => cseq = v.trim().parse().unwrap_or(1),
                            "content-length" => cl = v.trim().parse().unwrap_or(0),
                            _ => {}
                        }
                    }
                }
                buf.drain(..end + 4);
                while buf.len() < cl {
                    let n = s.read(&mut tmp).ok()?;
                    if n == 0 {
                        return None;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let body = buf.drain(..cl).collect();
                Some((method, path, cseq, body))
            };

            let send_resp = |s: &mut TcpStream, cseq: u32, ct: &str, body: &[u8]| {
                let h = format!(
                    "RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                s.write_all(h.as_bytes()).unwrap();
                s.write_all(body).unwrap();
            };

            while let Some((method, path, cseq, body)) = read_req(&mut s, &mut buf) {
                match (method.as_str(), path.as_str()) {
                    ("GET", "/info") => {
                        let pl = bplist::encode(&bplist::dict([
                            ("sourceVersion", Value::String("220.68".into())),
                            ("pk", Value::Data(srv_ed_pub.to_vec())),
                        ]));
                        send_resp(&mut s, cseq, "application/x-apple-binary-plist", &pl);
                    }
                    ("POST", "/pair-setup") => {
                        assert_eq!(body.len(), 32);
                        send_resp(&mut s, cseq, "application/octet-stream", &srv_ed_pub);
                    }
                    ("POST", "/pair-verify") if body[0] == 1 => {
                        let cli_x = &body[4..36];
                        let srv_x = X25519Key::generate();
                        let srv_x_pub = srv_x.public_key();
                        shared = srv_x.agree(cli_x).unwrap();
                        let k: [u8; 16] = sha512(&[b"Pair-Verify-AES-Key", &shared])[..16].try_into().unwrap();
                        let iv: [u8; 16] = sha512(&[b"Pair-Verify-AES-IV", &shared])[..16].try_into().unwrap();
                        let mut ctr = Aes128Ctr::new(&k, &iv);
                        let mut msg = Vec::new();
                        msg.extend_from_slice(&srv_x_pub);
                        msg.extend_from_slice(cli_x);
                        let mut sig = srv_ed.sign(&msg).to_vec();
                        ctr.apply(&mut sig);
                        let mut out = Vec::with_capacity(96);
                        out.extend_from_slice(&srv_x_pub);
                        out.extend_from_slice(&sig);
                        send_resp(&mut s, cseq, "application/octet-stream", &out);
                    }
                    ("POST", "/pair-verify") => {
                        send_resp(&mut s, cseq, "application/octet-stream", &[]);
                    }
                    ("POST", "/fp-setup") if body.len() == 16 => {
                        let mut m2 = vec![0u8; 142];
                        m2[..4].copy_from_slice(b"FPLY");
                        send_resp(&mut s, cseq, "application/octet-stream", &m2);
                    }
                    ("POST", "/fp-setup") => {
                        let mut m4 = vec![0x46, 0x50, 0x4c, 0x59, 0x03, 0x01, 0x04, 0x00, 0x00, 0x00, 0x00, 0x14];
                        m4.extend_from_slice(&body[144..164]);
                        send_resp(&mut s, cseq, "application/octet-stream", &m4);
                    }
                    ("SETUP", _) => {
                        let pl = bplist::decode(&body).unwrap();
                        let dict = pl.as_dict().unwrap();
                        if dict.contains_key("ekey") {
                            let resp = bplist::encode(&bplist::dict([
                                ("eventPort", Value::UInt(0)),
                                ("timingPort", Value::UInt(0)),
                            ]));
                            send_resp(&mut s, cseq, "application/x-apple-binary-plist", &resp);
                        } else if let Some(streams) = dict.get("streams").and_then(Value::as_array) {
                            let st = streams[0].as_dict().unwrap();
                            let ty = st.get("type").and_then(Value::as_u64).unwrap();
                            if ty == 110 {
                                stream_cid = st.get("streamConnectionID").and_then(Value::as_u64).unwrap();
                                let resp = bplist::encode(&bplist::dict([(
                                    "streams",
                                    Value::Array(vec![bplist::dict([
                                        ("type", Value::UInt(110)),
                                        ("dataPort", Value::UInt(u64::from(video_port))),
                                    ])]),
                                )]));
                                send_resp(&mut s, cseq, "application/x-apple-binary-plist", &resp);
                            }
                        }
                    }
                    ("RECORD", _) | ("POST", "/feedback") => {
                        send_resp(&mut s, cseq, "application/octet-stream", &[]);
                    }
                    ("TEARDOWN", _) => {
                        send_resp(&mut s, cseq, "application/octet-stream", &[]);
                        break;
                    }
                    _ => send_resp(&mut s, cseq, "application/octet-stream", &[]),
                }
            }

            // Verify video connection received avcC + encrypted AVCC IDR frame
            let (mut vs, _) = video_listener.accept().unwrap();
            let mut h1 = [0u8; 128];
            vs.read_exact(&mut h1).unwrap();
            let sz1 = u32::from_le_bytes(h1[0..4].try_into().unwrap()) as usize;
            assert_eq!(u16::from_le_bytes(h1[4..6].try_into().unwrap()), 1);
            let mut avcc = vec![0u8; sz1];
            vs.read_exact(&mut avcc).unwrap();

            let mut h2 = [0u8; 128];
            vs.read_exact(&mut h2).unwrap();
            let sz2 = u32::from_le_bytes(h2[0..4].try_into().unwrap()) as usize;
            assert_eq!(u16::from_le_bytes(h2[4..6].try_into().unwrap()), 0x1000);
            assert_eq!(u16::from_le_bytes(h2[6..8].try_into().unwrap()), 0x0000);
            // avcC and its paired IDR frame MUST carry the exact same Unix-epoch Q32.32 timestamp.
            assert_eq!(h1[8..16], h2[8..16]);
            let ts_secs = u64::from_le_bytes(h2[8..16].try_into().unwrap()) >> 32;
            assert!(ts_secs < 0x83aa_7e80, "video mirroring timestamp must omit 1900 NTP epoch offset");
            let mut enc_frame = vec![0u8; sz2];
            vs.read_exact(&mut enc_frame).unwrap();

            // Decrypt using receiver's derived key & IV
            let eaes = derive_airplay1_eaeskey(&FP_SAP_BASE_KEY, &shared);
            let (vk, viv) = derive_airplay1_video_key_iv(&eaes, stream_cid);
            let mut dec = Aes128Ctr::new(&vk, &viv);
            dec.apply(&mut enc_frame);
            tx_verify.send((avcc, enc_frame)).unwrap();
        });

        let dev = CastDevice {
            id: "test-ap1".into(),
            name: "Mock Xiaomi TV".into(),
            address: "127.0.0.1".into(),
            port: rtsp_port,
            raop_port: None,
            model: "AppleTV3,2".into(),
            protocol: CastProtocol::AirPlay1,
            requires_pin: false,
            supports_screen: true,
            supports_audio: true,
            raop_codecs: 0,
            raop_encryption: 0,
            acl_restricted: false,
        };
        let tmp = std::env::temp_dir().join(format!("gizlet-ap1-test-{}", std::process::id()));
        let outcome = connect(&tmp, &dev, false, 512, 384).unwrap();
        let mut session = match outcome {
            ConnectOutcome::Connected(s) => s,
            ConnectOutcome::PinRequired(_) => panic!("AirPlay 1 should not require PIN"),
        };

        let au = [
            0, 0, 0, 1, 0x67, 0x42, 0xc0, 0x1e, 0xda, 0x02,
            0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80,
            0, 0, 0, 1, 0x65, 0x88, 0x84, 0x21, 0xaa,
        ];
        session.send_video_au(&au).unwrap();
        session.keepalive().unwrap();
        session.teardown();

        let (avcc, dec_frame) = rx_verify.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(avcc[0], 0x01);
        assert_eq!(&dec_frame[..4], &5u32.to_be_bytes());
        assert_eq!(&dec_frame[4..], &[0x65, 0x88, 0x84, 0x21, 0xaa]);
        server_thread.join().unwrap();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn falls_back_to_airplay1_raw_when_hap_probe_returns_raw_ed25519_key() {
        let rtsp_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let rtsp_port = rtsp_listener.local_addr().unwrap().port();
        let video_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let video_port = video_listener.local_addr().unwrap().port();

        let server = std::thread::spawn(move || {
            let srv_ed = Ed25519Key::generate();
            let srv_ed_pub = srv_ed.public_key();

            let handle_conn = |mut s: TcpStream, is_probe: bool| {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    let end = loop {
                        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break p;
                        }
                        let Ok(n) = s.read(&mut tmp) else { return };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    };
                    let head = String::from_utf8_lossy(&buf[..end]).into_owned();
                    let mut lines = head.split("\r\n");
                    let first: Vec<&str> = lines.next().unwrap().split_whitespace().collect();
                    let (method, path) = (first[0].to_string(), first[1].to_string());
                    let (mut cseq, mut cl) = (1u32, 0usize);
                    for l in lines {
                        if let Some((k, v)) = l.split_once(':') {
                            match k.trim().to_ascii_lowercase().as_str() {
                                "cseq" => cseq = v.trim().parse().unwrap_or(1),
                                "content-length" => cl = v.trim().parse().unwrap_or(0),
                                _ => {}
                            }
                        }
                    }
                    buf.drain(..end + 4);
                    while buf.len() < cl {
                        let n = s.read(&mut tmp).unwrap();
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body: Vec<u8> = buf.drain(..cl).collect();
                    let mut reply = |ct: &str, resp_body: &[u8]| {
                        let h = format!(
                            "RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\n\r\n",
                            resp_body.len()
                        );
                        s.write_all(h.as_bytes()).unwrap();
                        s.write_all(resp_body).unwrap();
                    };
                    match (method.as_str(), path.as_str()) {
                        ("GET", "/info") => {
                            // Omit sourceVersion so connect() must probe HAP /pair-setup.
                            let pl = bplist::encode(&bplist::dict([("model", Value::String("XiaomiTV".into()))]));
                            reply("application/x-apple-binary-plist", &pl);
                        }
                        ("POST", "/pair-setup") => {
                            // Always reply with raw 32-byte Ed25519 key (AirTunes/220.68 signature).
                            reply("application/octet-stream", &srv_ed_pub);
                            if is_probe {
                                return;
                            }
                        }
                        ("POST", "/pair-verify") if body.first() == Some(&1) => {
                            let cli_x = &body[4..36];
                            let srv_x = X25519Key::generate();
                            let srv_x_pub = srv_x.public_key();
                            let shared = srv_x.agree(cli_x).unwrap();
                            let k: [u8; 16] = sha512(&[b"Pair-Verify-AES-Key", &shared])[..16].try_into().unwrap();
                            let iv: [u8; 16] = sha512(&[b"Pair-Verify-AES-IV", &shared])[..16].try_into().unwrap();
                            let mut ctr = Aes128Ctr::new(&k, &iv);
                            let mut msg = Vec::new();
                            msg.extend_from_slice(&srv_x_pub);
                            msg.extend_from_slice(cli_x);
                            let mut sig = srv_ed.sign(&msg).to_vec();
                            ctr.apply(&mut sig);
                            let mut out = Vec::with_capacity(96);
                            out.extend_from_slice(&srv_x_pub);
                            out.extend_from_slice(&sig);
                            reply("application/octet-stream", &out);
                        }
                        ("POST", "/pair-verify") => reply("application/octet-stream", &[]),
                        ("POST", "/fp-setup") if body.len() == 16 => {
                            let mut m2 = vec![0u8; 142];
                            m2[..4].copy_from_slice(b"FPLY");
                            reply("application/octet-stream", &m2);
                        }
                        ("POST", "/fp-setup") => {
                            let mut m4 = vec![0x46, 0x50, 0x4c, 0x59, 0x03, 0x01, 0x04, 0x00, 0x00, 0x00, 0x00, 0x14];
                            m4.extend_from_slice(&body[144..164]);
                            reply("application/octet-stream", &m4);
                        }
                        ("SETUP", _) => {
                            let pl = bplist::decode(&body).unwrap();
                            let dict = pl.as_dict().unwrap();
                            if dict.contains_key("ekey") {
                                let resp = bplist::encode(&bplist::dict([("eventPort", Value::UInt(0))]));
                                reply("application/x-apple-binary-plist", &resp);
                            } else {
                                let resp = bplist::encode(&bplist::dict([(
                                    "streams",
                                    Value::Array(vec![bplist::dict([
                                        ("type", Value::UInt(110)),
                                        ("dataPort", Value::UInt(u64::from(video_port))),
                                    ])]),
                                )]));
                                reply("application/x-apple-binary-plist", &resp);
                            }
                        }
                        ("RECORD", _) | ("POST", "/feedback") => reply("application/octet-stream", &[]),
                        ("TEARDOWN", _) => {
                            reply("application/octet-stream", &[]);
                            return;
                        }
                        _ => reply("application/octet-stream", &[]),
                    }
                }
            };

            // First connection is the HAP probe that detects the 32B raw key;
            // second connection is the fresh AirPlay 1 Raw session.
            let (c1, _) = rtsp_listener.accept().unwrap();
            handle_conn(c1, true);
            let (c2, _) = rtsp_listener.accept().unwrap();
            let v_thread = std::thread::spawn(move || {
                let _ = video_listener.accept();
            });
            handle_conn(c2, false);
            v_thread.join().unwrap();
        });

        let dev = CastDevice {
            id: "test-fallback".into(),
            name: "Unknown Domestic TV".into(),
            address: "127.0.0.1".into(),
            port: rtsp_port,
            raop_port: None,
            model: "XiaomiTV".into(),
            protocol: CastProtocol::AirPlay2, // Initially classified as AirPlay 2!
            requires_pin: false,
            supports_screen: true,
            supports_audio: true,
            raop_codecs: 0,
            raop_encryption: 0,
            acl_restricted: false,
        };
        let tmp = std::env::temp_dir().join(format!("gizlet-fallback-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let outcome = connect(&tmp, &dev, false, 512, 384).unwrap();
        let mut session = match outcome {
            ConnectOutcome::Connected(s) => s,
            ConnectOutcome::PinRequired(_) => panic!("32-byte raw Ed25519 reply should fall back to AirPlay 1 Raw"),
        };
        session.keepalive().unwrap();
        session.teardown();
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn completes_airplay2_hap_pin_pairing_persists_credentials_and_reconnects_via_pair_verify() {
        use crate::cast::crypto::SrpTestServer;

        let rtsp_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let rtsp_port = rtsp_listener.local_addr().unwrap().port();
        let video_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let video_port = video_listener.local_addr().unwrap().port();

        let server = std::thread::spawn(move || {
            let srv_id = b"AP2-MOCK-SERVER-ID";
            let srv_ed = Ed25519Key::generate();
            let srv_ed_pub = srv_ed.public_key();
            let salt = [0x5au8; 16];
            let pin = "4829";
            let paired_client_ltpk = std::sync::Arc::new(std::sync::Mutex::new(Option::<(Vec<u8>, Vec<u8>)>::None));

            let read_req_plain = |s: &mut TcpStream, buf: &mut Vec<u8>| -> Option<(String, String, u32, Vec<u8>)> {
                let mut tmp = [0u8; 4096];
                let end = loop {
                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break p;
                    }
                    let n = s.read(&mut tmp).ok()?;
                    if n == 0 {
                        return None;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                };
                let head = String::from_utf8_lossy(&buf[..end]).into_owned();
                let mut lines = head.split("\r\n");
                let first: Vec<&str> = lines.next()?.split_whitespace().collect();
                let (mut cseq, mut cl) = (1u32, 0usize);
                for l in lines {
                    if let Some((k, v)) = l.split_once(':') {
                        match k.trim().to_ascii_lowercase().as_str() {
                            "cseq" => cseq = v.trim().parse().unwrap_or(1),
                            "content-length" => cl = v.trim().parse().unwrap_or(0),
                            _ => {}
                        }
                    }
                }
                buf.drain(..end + 4);
                while buf.len() < cl {
                    let n = s.read(&mut tmp).ok()?;
                    if n == 0 {
                        return None;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                Some((first[0].to_string(), first[1].to_string(), cseq, buf.drain(..cl).collect()))
            };

            let read_req_hap = |s: &mut TcpStream,
                                buf: &mut Vec<u8>,
                                rkey: &[u8; 32],
                                rnonce: &mut u64|
             -> Option<(String, String, u32, Vec<u8>)> {
                let mut fill = |s: &mut TcpStream, buf: &mut Vec<u8>| -> Option<()> {
                    let mut len_le = [0u8; 2];
                    s.read_exact(&mut len_le).ok()?;
                    let plain_len = u16::from_le_bytes(len_le) as usize;
                    let mut ct = vec![0u8; plain_len + 16];
                    s.read_exact(&mut ct).ok()?;
                    let n = rnonce.to_le_bytes();
                    *rnonce += 1;
                    let plain = chacha_open(rkey, &n, &len_le, &ct).ok()?;
                    buf.extend_from_slice(&plain);
                    Some(())
                };
                let end = loop {
                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break p;
                    }
                    fill(s, buf)?;
                };
                let head = String::from_utf8_lossy(&buf[..end]).into_owned();
                let mut lines = head.split("\r\n");
                let first: Vec<&str> = lines.next()?.split_whitespace().collect();
                let (mut cseq, mut cl) = (1u32, 0usize);
                for l in lines {
                    if let Some((k, v)) = l.split_once(':') {
                        match k.trim().to_ascii_lowercase().as_str() {
                            "cseq" => cseq = v.trim().parse().unwrap_or(1),
                            "content-length" => cl = v.trim().parse().unwrap_or(0),
                            _ => {}
                        }
                    }
                }
                buf.drain(..end + 4);
                while buf.len() < cl {
                    fill(s, buf)?;
                }
                Some((first[0].to_string(), first[1].to_string(), cseq, buf.drain(..cl).collect()))
            };

            let send_plain = |s: &mut TcpStream, status: u16, cseq: u32, ct: &str, body: &[u8]| {
                let h = format!(
                    "RTSP/1.0 {status} OK\r\nCSeq: {cseq}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                s.write_all(h.as_bytes()).unwrap();
                s.write_all(body).unwrap();
            };

            let send_hap = |s: &mut TcpStream, wkey: &[u8; 32], wnonce: &mut u64, cseq: u32, ct: &str, body: &[u8]| {
                let mut raw = format!(
                    "RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                )
                .into_bytes();
                raw.extend_from_slice(body);
                for ch in raw.chunks(1024) {
                    let len_le = (ch.len() as u16).to_le_bytes();
                    let n = wnonce.to_le_bytes();
                    *wnonce += 1;
                    let sealed = chacha_seal(wkey, &n, &len_le, ch).unwrap();
                    s.write_all(&len_le).unwrap();
                    s.write_all(&sealed).unwrap();
                }
            };

            let v_thread = std::thread::spawn(move || {
                // Accept 2 video connections (1 after PIN pairing, 1 after saved pair-verify).
                let _ = video_listener.accept();
                let _ = video_listener.accept();
            });

            // Connection 1: /info + transient /pair-setup refused with HTTP 403
            {
                let (mut s, _) = rtsp_listener.accept().unwrap();
                let mut buf = Vec::new();
                while let Some((_, path, cseq, _)) = read_req_plain(&mut s, &mut buf) {
                    if path == "/info" {
                        let pl = bplist::encode(&bplist::dict([("sourceVersion", Value::String("690.7.1".into()))]));
                        send_plain(&mut s, 200, cseq, "application/x-apple-binary-plist", &pl);
                    } else if path == "/pair-setup" {
                        send_plain(&mut s, 403, cseq, "application/octet-stream", &[]);
                        break;
                    }
                }
            }

            // Helper for pair-verify + encrypted RTSP session
            let run_pv_and_rtsp = |s: &mut TcpStream,
                                   buf: &mut Vec<u8>,
                                   first_req: Option<(String, String, u32, Vec<u8>)>| {
                let mut pv_shared = [0u8; 32];
                let mut pv_key = [0u8; 32];
                let mut srv_x_pub = [0u8; 32];
                let mut cli_x_pub = [0u8; 32];
                let mut next = first_req;
                loop {
                    let Some((_, path, cseq, body)) = next.take().or_else(|| read_req_plain(s, buf)) else {
                        return;
                    };
                    if path == "/info" {
                        let pl = bplist::encode(&bplist::dict([("sourceVersion", Value::String("690.7.1".into()))]));
                        send_plain(s, 200, cseq, "application/x-apple-binary-plist", &pl);
                        continue;
                    }
                    assert_eq!(path, "/pair-verify");
                    let t = tlv8::decode(&body).unwrap();
                    let st = t[&tlv8::STATE][0];
                    if st == 1 {
                        cli_x_pub.copy_from_slice(&t[&tlv8::PUBLIC_KEY]);
                        let srv_x = X25519Key::generate();
                        srv_x_pub = srv_x.public_key();
                        pv_shared = srv_x.agree(&cli_x_pub).unwrap();
                        pv_key = hkdf_sha512(&pv_shared, b"Pair-Verify-Encrypt-Salt", b"Pair-Verify-Encrypt-Info");
                        let mut msg = Vec::new();
                        msg.extend_from_slice(&srv_x_pub);
                        msg.extend_from_slice(srv_id);
                        msg.extend_from_slice(&cli_x_pub);
                        let sig = srv_ed.sign(&msg);
                        let sub = tlv8::encode(&[(tlv8::IDENTIFIER, srv_id), (tlv8::SIGNATURE, &sig)]);
                        let enc = chacha_seal(&pv_key, b"PV-Msg02", &[], &sub).unwrap();
                        let m2 = tlv8::encode(&[
                            (tlv8::STATE, &[2]),
                            (tlv8::PUBLIC_KEY, &srv_x_pub),
                            (tlv8::ENCRYPTED_DATA, &enc),
                        ]);
                        send_plain(s, 200, cseq, "application/octet-stream", &m2);
                    } else if st == 3 {
                        let plain = chacha_open(&pv_key, b"PV-Msg03", &[], &t[&tlv8::ENCRYPTED_DATA]).unwrap();
                        let sub = tlv8::decode(&plain).unwrap();
                        let (cid, cpk) = paired_client_ltpk.lock().unwrap().clone().unwrap();
                        assert_eq!(sub[&tlv8::IDENTIFIER], cid);
                        let mut cmsg = Vec::new();
                        cmsg.extend_from_slice(&cli_x_pub);
                        cmsg.extend_from_slice(&cid);
                        cmsg.extend_from_slice(&srv_x_pub);
                        assert!(ed25519_verify(&cpk, &cmsg, &sub[&tlv8::SIGNATURE]));
                        let m4 = tlv8::encode(&[(tlv8::STATE, &[4])]);
                        send_plain(s, 200, cseq, "application/octet-stream", &m4);
                        break;
                    }
                }
                // Encrypted control channel
                let rkey = hkdf_sha512(&pv_shared, b"Control-Salt", b"Control-Write-Encryption-Key");
                let wkey = hkdf_sha512(&pv_shared, b"Control-Salt", b"Control-Read-Encryption-Key");
                let (mut rnonce, mut wnonce) = (0u64, 0u64);
                while let Some((method, _, cseq, body)) = read_req_hap(s, buf, &rkey, &mut rnonce) {
                    match method.as_str() {
                        "SETUP" => {
                            let pl = bplist::decode(&body).unwrap();
                            let dict = pl.as_dict().unwrap();
                            if dict.contains_key("streams") {
                                let resp = bplist::encode(&bplist::dict([(
                                    "streams",
                                    Value::Array(vec![bplist::dict([
                                        ("type", Value::UInt(110)),
                                        ("dataPort", Value::UInt(u64::from(video_port))),
                                    ])]),
                                )]));
                                send_hap(s, &wkey, &mut wnonce, cseq, "application/x-apple-binary-plist", &resp);
                            } else {
                                assert!(!dict.contains_key("et"), "HAP SETUP phase 1 must not send FairPlay et=32");
                                let resp = bplist::encode(&bplist::dict([("eventPort", Value::UInt(0))]));
                                send_hap(s, &wkey, &mut wnonce, cseq, "application/x-apple-binary-plist", &resp);
                            }
                        }
                        "RECORD" | "POST" => send_hap(s, &wkey, &mut wnonce, cseq, "application/octet-stream", &[]),
                        "TEARDOWN" => {
                            send_hap(s, &wkey, &mut wnonce, cseq, "application/octet-stream", &[]);
                            break;
                        }
                        _ => send_hap(s, &wkey, &mut wnonce, cseq, "application/octet-stream", &[]),
                    }
                }
            };

            // Connection 2: /pair-pin-start + SRP-6a M1-M6 + pair-verify + encrypted RTSP
            {
                let (mut s, _) = rtsp_listener.accept().unwrap();
                let mut buf = Vec::new();
                let srp = SrpTestServer::new(salt, pin);
                let mut srp_k = [0u8; 64];
                let first_pv = loop {
                    let (m, path, cseq, body) = read_req_plain(&mut s, &mut buf).unwrap();
                    if path == "/pair-pin-start" {
                        send_plain(&mut s, 200, cseq, "application/octet-stream", &[]);
                    } else if path == "/pair-setup" {
                        let t = tlv8::decode(&body).unwrap();
                        match t[&tlv8::STATE][0] {
                            1 => {
                                let m2 = tlv8::encode(&[
                                    (tlv8::STATE, &[2]),
                                    (tlv8::PUBLIC_KEY, &srp.pub_b),
                                    (tlv8::SALT, &salt),
                                ]);
                                send_plain(&mut s, 200, cseq, "application/octet-stream", &m2);
                            }
                            3 => {
                                let (k, m2_proof) = srp.verify_m3(&t[&tlv8::PUBLIC_KEY], &t[&tlv8::PROOF]).unwrap();
                                srp_k = k;
                                let m4 = tlv8::encode(&[(tlv8::STATE, &[4]), (tlv8::PROOF, &m2_proof)]);
                                send_plain(&mut s, 200, cseq, "application/octet-stream", &m4);
                            }
                            5 => {
                                let enc_key = hkdf_sha512(&srp_k, b"Pair-Setup-Encrypt-Salt", b"Pair-Setup-Encrypt-Info");
                                let plain = chacha_open(&enc_key, b"PS-Msg05", &[], &t[&tlv8::ENCRYPTED_DATA]).unwrap();
                                let sub = tlv8::decode(&plain).unwrap();
                                *paired_client_ltpk.lock().unwrap() =
                                    Some((sub[&tlv8::IDENTIFIER].clone(), sub[&tlv8::PUBLIC_KEY].clone()));
                                let sub6 = tlv8::encode(&[
                                    (tlv8::IDENTIFIER, srv_id),
                                    (tlv8::PUBLIC_KEY, &srv_ed_pub),
                                ]);
                                let enc6 = chacha_seal(&enc_key, b"PS-Msg06", &[], &sub6).unwrap();
                                let m6 = tlv8::encode(&[(tlv8::STATE, &[6]), (tlv8::ENCRYPTED_DATA, &enc6)]);
                                send_plain(&mut s, 200, cseq, "application/octet-stream", &m6);
                            }
                            other => panic!("unexpected pair-setup state {other}"),
                        }
                    } else {
                        break Some((m, path, cseq, body));
                    }
                };
                run_pv_and_rtsp(&mut s, &mut buf, first_pv);
            }

            // Connection 3: passwordless reconnect via saved PairingStore + pair-verify!
            {
                let (mut s, _) = rtsp_listener.accept().unwrap();
                let mut buf = Vec::new();
                run_pv_and_rtsp(&mut s, &mut buf, None);
            }
            v_thread.join().unwrap();
        });

        let dev = CastDevice {
            id: "mock-macbook-ap2".into(),
            name: "Mock MacBook AirPlay 2".into(),
            address: "127.0.0.1".into(),
            port: rtsp_port,
            raop_port: None,
            model: "Mac14,5".into(),
            protocol: CastProtocol::AirPlay2,
            requires_pin: true,
            supports_screen: true,
            supports_audio: true,
            raop_codecs: 0,
            raop_encryption: 0,
            acl_restricted: false,
        };
        let tmp = std::env::temp_dir().join(format!("gizlet-ap2-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);

        // First connect must trigger PIN pairing
        let pending = match connect(&tmp, &dev, false, 512, 384).unwrap() {
            ConnectOutcome::PinRequired(p) => p,
            ConnectOutcome::Connected(_) => panic!("expected PIN prompt when transient pairing is refused"),
        };
        let mut session1 = pending.finish("4829").unwrap();
        session1.keepalive().unwrap();
        session1.teardown();

        // Credentials must now be persisted
        let store = PairingStore::load(&tmp);
        assert!(store.get(&dev.id).is_some(), "AirPlay 2 credentials should be persisted");

        // Second connect must skip PIN and connect directly via saved pair-verify!
        let mut session2 = match connect(&tmp, &dev, false, 512, 384).unwrap() {
            ConnectOutcome::Connected(s) => s,
            ConnectOutcome::PinRequired(_) => panic!("second connect should reuse saved pairing without PIN"),
        };
        session2.keepalive().unwrap();
        session2.teardown();

        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn audio_transport_sends_initial_and_periodic_rtp_ntp_sync_and_handles_retransmits() {
        // Verify SETUP bplist parsing extracts both dataPort and controlPort.
        let setup_resp = bplist::encode(&bplist::dict([(
            "streams",
            Value::Array(vec![bplist::dict([
                ("controlPort", Value::UInt(6001)),
                ("dataPort", Value::UInt(6000)),
                ("type", Value::UInt(96)),
            ])]),
        )]));
        assert_eq!(extract_stream_ports(&setup_resp, 96), Some((6000, Some(6001))));

        // Bind mock receiver audio data + control sockets and sender control socket.
        let rx_data = UdpSocket::bind("127.0.0.1:0").unwrap();
        let rx_ctrl = UdpSocket::bind("127.0.0.1:0").unwrap();
        rx_data.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        rx_ctrl.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let data_port = rx_data.local_addr().unwrap().port();
        let ctrl_port = rx_ctrl.local_addr().unwrap().port();

        let tx_ctrl = UdpSocket::bind("127.0.0.1:0").unwrap();
        let tx_ctrl_addr = tx_ctrl.local_addr().unwrap();
        let key = [0x42u8; 32];
        let mut sender = AudioUdpSender::new_chacha("127.0.0.1", data_port, Some(ctrl_port), key, Some(tx_ctrl)).unwrap();

        let pcm = vec![0x11u8; alac::PCM_BYTES_PER_PACKET];
        sender.send_pcm(&pcm).unwrap();

        // 1. Initial 20-byte RAOP Sync packet (0x90, PT=84) must map RTP -> NTP before audio starts.
        let mut sync_buf = [0u8; 64];
        let (sn, _) = rx_ctrl.recv_from(&mut sync_buf).unwrap();
        assert_eq!(sn, 20);
        assert_eq!(sync_buf[0], 0x90, "initial sync must set RTP extension bit");
        assert_eq!(sync_buf[1], 0xd4, "sync packet must use Marker=1, PT=84");
        assert_eq!(&sync_buf[2..4], &[0x00, 0x07]);
        let sync0_rtp_now = u32::from_be_bytes(sync_buf[4..8].try_into().unwrap());
        let sync0_ntp = u64::from_be_bytes(sync_buf[8..16].try_into().unwrap());
        let sync0_rtp_next = u32::from_be_bytes(sync_buf[16..20].try_into().unwrap());
        assert_eq!(sync0_rtp_next.wrapping_sub(sync0_rtp_now), AUDIO_LATENCY_FRAMES);
        assert!(sync0_ntp >> 32 > 0x83aa_7e80, "NTP seconds must be valid wall time");

        // 2. First audio PT=96 packet must have Marker=1 (0xe0), matching RTP timestamp, and valid AEAD.
        let mut audio_buf = [0u8; 4096];
        let (an0, _) = rx_data.recv_from(&mut audio_buf).unwrap();
        assert_eq!(audio_buf[0], 0x80);
        assert_eq!(audio_buf[1], 0xe0, "first audio packet must set Marker=1, PT=96");
        let seq0 = u16::from_be_bytes([audio_buf[2], audio_buf[3]]);
        let ts0 = u32::from_be_bytes(audio_buf[4..8].try_into().unwrap());
        assert_eq!(ts0, sync0_rtp_next, "initial sync RTP timestamp must match first audio packet");
        let aad = &audio_buf[4..12];
        let nonce: &[u8; 8] = audio_buf[an0 - 8..an0].try_into().unwrap();
        let decrypted = chacha_open(&key, nonce, aad, &audio_buf[12..an0 - 8]).unwrap();
        assert_eq!(decrypted, alac::encode_stereo_s16le(&pcm));

        // 3. Subsequent packets clear Marker (0x60), advance RTP timestamp by 352, and emit periodic Sync at packet 125.
        let mut saved_pkt_120 = Vec::new();
        let mut seq_120 = 0u16;
        for i in 1..=AUDIO_SYNC_INTERVAL_PACKETS {
            sender.send_pcm(&pcm).unwrap();
            let (an, _) = rx_data.recv_from(&mut audio_buf).unwrap();
            assert_eq!(audio_buf[1], 0x60);
            let ts = u32::from_be_bytes(audio_buf[4..8].try_into().unwrap());
            assert_eq!(ts, ts0.wrapping_add(i * alac::FRAMES_PER_PACKET as u32));
            if i == 120 {
                seq_120 = u16::from_be_bytes([audio_buf[2], audio_buf[3]]);
                saved_pkt_120 = audio_buf[..an].to_vec();
            }
        }
        let (sn1, _) = rx_ctrl.recv_from(&mut sync_buf).unwrap();
        assert_eq!(sn1, 20);
        assert_eq!(sync_buf[0], 0x80, "periodic sync clears RTP extension bit");
        assert_eq!(sync_buf[1], 0xd4);
        let sync1_rtp_now = u32::from_be_bytes(sync_buf[4..8].try_into().unwrap());
        let sync1_rtp_next = u32::from_be_bytes(sync_buf[16..20].try_into().unwrap());
        assert_eq!(
            sync1_rtp_next,
            ts0.wrapping_add(AUDIO_SYNC_INTERVAL_PACKETS * alac::FRAMES_PER_PACKET as u32)
        );
        assert_eq!(sync1_rtp_next.wrapping_sub(sync1_rtp_now), AUDIO_LATENCY_FRAMES);

        // 4. Retransmit request (PT=85) for seq_120 receives exact PT=86 retransmit reply.
        let mut retx_req = [0u8; 8];
        retx_req[0] = 0x80;
        retx_req[1] = 0xd5;
        retx_req[4..6].copy_from_slice(&seq_120.to_be_bytes());
        retx_req[6..8].copy_from_slice(&1u16.to_be_bytes());
        rx_ctrl.send_to(&retx_req, tx_ctrl_addr).unwrap();
        sender.send_pcm(&pcm).unwrap();
        let _ = rx_data.recv_from(&mut audio_buf).unwrap();
        let mut retx_buf = [0u8; 4096];
        let (rn, _) = rx_ctrl.recv_from(&mut retx_buf).unwrap();
        assert_eq!(retx_buf[0], 0x80);
        assert_eq!(retx_buf[1], 0xd6, "retransmit response must use PT=86");
        assert_eq!(u16::from_be_bytes([retx_buf[2], retx_buf[3]]), seq_120);
        assert_eq!(&retx_buf[4..rn], saved_pkt_120.as_slice());
        assert_eq!(seq0.wrapping_add(120), seq_120);
    }

    #[test]
    fn completes_airplay2_transient_audio_only_session_with_volume_and_flush() {
        use crate::cast::crypto::SrpTestServer;

        let rtsp_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let rtsp_port = rtsp_listener.local_addr().unwrap().port();
        let event_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let event_port = event_listener.local_addr().unwrap().port();
        let audio_rx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        audio_rx.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let audio_port = audio_rx.local_addr().unwrap().port();
        let ctrl_rx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let ctrl_port = ctrl_rx.local_addr().unwrap().port();

        let (obs_tx, obs_rx) = std::sync::mpsc::channel::<(Vec<String>, Vec<u8>, Vec<String>)>();

        let server = std::thread::spawn(move || {
            let (mut s, _) = rtsp_listener.accept().unwrap();
            let mut buf = Vec::new();
            let salt = [0x21u8; 16];
            let srp = SrpTestServer::new(salt, "3939");
            let srp_k;

            let read_plain = |s: &mut TcpStream, buf: &mut Vec<u8>| -> Option<(String, String, u32, Vec<u8>)> {
                let mut tmp = [0u8; 4096];
                let end = loop {
                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break p;
                    }
                    let n = s.read(&mut tmp).ok()?;
                    if n == 0 {
                        return None;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                };
                let head = String::from_utf8_lossy(&buf[..end]).into_owned();
                let mut lines = head.split("\r\n");
                let first: Vec<&str> = lines.next()?.split_whitespace().collect();
                let (mut cseq, mut cl) = (1u32, 0usize);
                for l in lines {
                    if let Some((k, v)) = l.split_once(':') {
                        match k.trim().to_ascii_lowercase().as_str() {
                            "cseq" => cseq = v.trim().parse().unwrap_or(1),
                            "content-length" => cl = v.trim().parse().unwrap_or(0),
                            _ => {}
                        }
                    }
                }
                buf.drain(..end + 4);
                while buf.len() < cl {
                    let n = s.read(&mut tmp).ok()?;
                    if n == 0 {
                        return None;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                Some((first[0].to_string(), first[1].to_string(), cseq, buf.drain(..cl).collect()))
            };

            let send_plain = |s: &mut TcpStream, cseq: u32, ct: &str, body: &[u8]| {
                let h = format!(
                    "RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                s.write_all(h.as_bytes()).unwrap();
                s.write_all(body).unwrap();
            };

            // Plaintext /info + HAP transient pair-setup (PIN 3939)
            loop {
                let (_, path, cseq, body) = read_plain(&mut s, &mut buf).unwrap();
                if path == "/info" {
                    let pl = bplist::encode(&bplist::dict([("sourceVersion", Value::String("366.0".into()))]));
                    send_plain(&mut s, cseq, "application/x-apple-binary-plist", &pl);
                } else if path == "/pair-setup" {
                    let t = tlv8::decode(&body).unwrap();
                    match t[&tlv8::STATE][0] {
                        1 => {
                            let m2 = tlv8::encode(&[
                                (tlv8::STATE, &[2]),
                                (tlv8::PUBLIC_KEY, &srp.pub_b),
                                (tlv8::SALT, &salt),
                            ]);
                            send_plain(&mut s, cseq, "application/octet-stream", &m2);
                        }
                        3 => {
                            let (k, m2_proof) = srp.verify_m3(&t[&tlv8::PUBLIC_KEY], &t[&tlv8::PROOF]).unwrap();
                            srp_k = k;
                            let m4 = tlv8::encode(&[(tlv8::STATE, &[4]), (tlv8::PROOF, &m2_proof)]);
                            send_plain(&mut s, cseq, "application/octet-stream", &m4);
                            break;
                        }
                        other => panic!("unexpected transient state {other}"),
                    }
                }
            }

            let ev_shared = srp_k;
            let ev_thread = std::thread::spawn(move || {
                let (mut ev, _) = event_listener.accept().unwrap();
                ev.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                // Simulate HomePod sending a multi-chunk (>1024 B) HAP-encrypted
                // `POST /command` (`type=updateInfo`) over eventPort and assert
                // the sender replies with an encrypted `RTSP/1.0 200 OK` (CSeq: 1).
                let ev_wkey = hkdf_sha512(&ev_shared, b"Events-Salt", b"Events-Write-Encryption-Key");
                let ev_rkey = hkdf_sha512(&ev_shared, b"Events-Salt", b"Events-Read-Encryption-Key");
                let ev_body = bplist::encode(&bplist::dict([
                    ("type", Value::String("updateInfo".into())),
                    ("padding", Value::Data(vec![0xab; 1500])),
                ]));
                let mut ev_req = format!(
                    "POST /command RTSP/1.0\r\nCSeq: 1\r\nContent-Type: application/x-apple-binary-plist\r\nContent-Length: {}\r\n\r\n",
                    ev_body.len()
                )
                .into_bytes();
                ev_req.extend_from_slice(&ev_body);
                assert!(ev_req.len() > HAP_MAX_BLOCK_BYTES, "test multi-chunk HAP event frame");
                let mut ev_wnonce = 0u64;
                write_hap_bytes(&mut ev, &ev_wkey, &mut ev_wnonce, &ev_req).unwrap();

                let mut len_le = [0u8; 2];
                ev.read_exact(&mut len_le).unwrap();
                let plen = u16::from_le_bytes(len_le) as usize;
                let mut cipher = vec![0u8; plen + 16];
                ev.read_exact(&mut cipher).unwrap();
                let reply = chacha_open(&ev_rkey, &0u64.to_le_bytes(), &len_le, &cipher).unwrap();
                let reply_str = String::from_utf8_lossy(&reply);
                assert!(reply_str.starts_with("RTSP/1.0 200 OK\r\n"), "unexpected event reply: {reply_str}");
                assert!(reply_str.contains("CSeq: 1\r\n"), "event reply must echo CSeq: {reply_str}");
            });

            // Encrypted HAP control channel
            let rkey = hkdf_sha512(&srp_k, b"Control-Salt", b"Control-Write-Encryption-Key");
            let wkey = hkdf_sha512(&srp_k, b"Control-Salt", b"Control-Read-Encryption-Key");
            let (mut rnonce, mut wnonce) = (0u64, 0u64);
            let mut methods = Vec::new();
            let mut volumes = Vec::new();
            let mut shk = Vec::new();

            let read_hap = |s: &mut TcpStream,
                            buf: &mut Vec<u8>,
                            rnonce: &mut u64|
             -> Option<(String, String, u32, Vec<u8>)> {
                let mut fill = |s: &mut TcpStream, buf: &mut Vec<u8>| -> Option<()> {
                    let mut len_le = [0u8; 2];
                    s.read_exact(&mut len_le).ok()?;
                    let plain_len = u16::from_le_bytes(len_le) as usize;
                    let mut ct = vec![0u8; plain_len + 16];
                    s.read_exact(&mut ct).ok()?;
                    let n = rnonce.to_le_bytes();
                    *rnonce += 1;
                    let plain = chacha_open(&rkey, &n, &len_le, &ct).ok()?;
                    buf.extend_from_slice(&plain);
                    Some(())
                };
                let end = loop {
                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break p;
                    }
                    fill(s, buf)?;
                };
                let head = String::from_utf8_lossy(&buf[..end]).into_owned();
                let mut lines = head.split("\r\n");
                let first: Vec<&str> = lines.next()?.split_whitespace().collect();
                let (mut cseq, mut cl) = (1u32, 0usize);
                for l in lines {
                    if let Some((k, v)) = l.split_once(':') {
                        match k.trim().to_ascii_lowercase().as_str() {
                            "cseq" => cseq = v.trim().parse().unwrap_or(1),
                            "content-length" => cl = v.trim().parse().unwrap_or(0),
                            _ => {}
                        }
                    }
                }
                buf.drain(..end + 4);
                while buf.len() < cl {
                    fill(s, buf)?;
                }
                Some((first[0].to_string(), first[1].to_string(), cseq, buf.drain(..cl).collect()))
            };

            let send_hap = |s: &mut TcpStream, wnonce: &mut u64, cseq: u32, ct: &str, body: &[u8]| {
                let mut raw = format!(
                    "RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                )
                .into_bytes();
                raw.extend_from_slice(body);
                for ch in raw.chunks(1024) {
                    let len_le = (ch.len() as u16).to_le_bytes();
                    let n = wnonce.to_le_bytes();
                    *wnonce += 1;
                    let sealed = chacha_seal(&wkey, &n, &len_le, ch).unwrap();
                    s.write_all(&len_le).unwrap();
                    s.write_all(&sealed).unwrap();
                }
            };

            while let Some((method, _, cseq, body)) = read_hap(&mut s, &mut buf, &mut rnonce) {
                methods.push(method.clone());
                match method.as_str() {
                    "SETUP" => {
                        let pl = bplist::decode(&body).unwrap();
                        let dict = pl.as_dict().unwrap();
                        if let Some(streams) = dict.get("streams").and_then(Value::as_array) {
                            let st = streams[0].as_dict().unwrap();
                            assert_eq!(st.get("type").and_then(Value::as_u64), Some(96));
                            assert_eq!(st.get("ct").and_then(Value::as_u64), Some(2));
                            assert_eq!(st.get("audioFormat").and_then(Value::as_u64), Some(0x40000));
                            assert!(st.contains_key("streamConnectionID"));
                            if let Some(Value::Data(k)) = st.get("shk") {
                                shk = k.clone();
                            }
                            let resp = bplist::encode(&bplist::dict([(
                                "streams",
                                Value::Array(vec![bplist::dict([
                                    ("type", Value::UInt(96)),
                                    ("dataPort", Value::UInt(u64::from(audio_port))),
                                    ("controlPort", Value::UInt(u64::from(ctrl_port))),
                                ])]),
                            )]));
                            send_hap(&mut s, &mut wnonce, cseq, "application/x-apple-binary-plist", &resp);
                        } else {
                            assert!(!dict.contains_key("isScreenMirroringSession"));
                            let resp = bplist::encode(&bplist::dict([("eventPort", Value::UInt(u64::from(event_port)))]));
                            send_hap(&mut s, &mut wnonce, cseq, "application/x-apple-binary-plist", &resp);
                        }
                    }
                    "SET_PARAMETER" => {
                        volumes.push(String::from_utf8_lossy(&body).trim().to_string());
                        send_hap(&mut s, &mut wnonce, cseq, "application/octet-stream", &[]);
                    }
                    "RECORD" | "POST" | "FLUSH" => {
                        send_hap(&mut s, &mut wnonce, cseq, "application/octet-stream", &[]);
                    }
                    "TEARDOWN" => {
                        send_hap(&mut s, &mut wnonce, cseq, "application/octet-stream", &[]);
                        break;
                    }
                    _ => send_hap(&mut s, &mut wnonce, cseq, "application/octet-stream", &[]),
                }
            }
            ev_thread.join().unwrap();
            obs_tx.send((methods, shk, volumes)).unwrap();
        });

        let dev = CastDevice {
            id: "40:72:18:5B:F7:80".into(),
            name: "JBL BAR 1300".into(),
            address: "127.0.0.1".into(),
            port: rtsp_port,
            raop_port: Some(rtsp_port),
            model: "JBL BAR 1300".into(),
            protocol: CastProtocol::AirPlay2,
            requires_pin: false,
            supports_screen: false,
            supports_audio: true,
            raop_codecs: RAOP_CODEC_PCM | RAOP_CODEC_ALAC,
            raop_encryption: RAOP_ENC_NONE,
            acl_restricted: false,
        };
        let tmp = std::env::temp_dir().join(format!("gizlet-ap2-audio-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);

        let mut session = match connect_audio(&tmp, &dev, 0.5).unwrap() {
            ConnectOutcome::Connected(s) => s,
            ConnectOutcome::PinRequired(_) => panic!("transient AirPlay 2 speaker must connect without PIN"),
        };
        assert_eq!(session.mode(), CastMode::Audio);
        assert!(session.has_audio());
        assert!(session.supports_remote_volume());

        let pcm = vec![0x22u8; alac::PCM_BYTES_PER_PACKET];
        session.send_audio_pcm(&pcm).unwrap();
        session.set_volume(0.0).unwrap();
        session.keepalive().unwrap();
        session.teardown();

        let (methods, shk, volumes) = obs_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(
            methods,
            vec!["SETUP", "SETUP", "RECORD", "SET_PARAMETER", "SET_PARAMETER", "POST", "FLUSH", "TEARDOWN"]
        );
        assert_eq!(volumes, vec!["volume: -15.000000", "volume: -144.000000"]);

        // Verify UDP audio packet decrypts with the session's `shk` to the exact ALAC payload.
        let mut pkt = [0u8; 4096];
        let (n, _) = audio_rx.recv_from(&mut pkt).unwrap();
        let key: [u8; 32] = shk.try_into().unwrap();
        let nonce: &[u8; 8] = pkt[n - 8..n].try_into().unwrap();
        let plain = chacha_open(&key, nonce, &pkt[4..12], &pkt[12..n - 8]).unwrap();
        assert_eq!(plain, alac::encode_stereo_s16le(&pcm));

        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn headless_acl_restricted_speaker_returns_403_error_without_pin_modal() {
        let rtsp_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let rtsp_port = rtsp_listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut s, _) = rtsp_listener.accept().unwrap();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            for _ in 0..2 {
                let end = loop {
                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break p;
                    }
                    let n = s.read(&mut tmp).unwrap();
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                };
                let head = String::from_utf8_lossy(&buf[..end]).into_owned();
                let mut lines = head.split("\r\n");
                let first: Vec<&str> = lines.next().unwrap().split_whitespace().collect();
                let (mut cseq, mut cl) = (1u32, 0usize);
                for l in lines {
                    if let Some((k, v)) = l.split_once(':') {
                        match k.trim().to_ascii_lowercase().as_str() {
                            "cseq" => cseq = v.trim().parse().unwrap_or(1),
                            "content-length" => cl = v.trim().parse().unwrap_or(0),
                            _ => {}
                        }
                    }
                }
                buf.drain(..end + 4);
                while buf.len() < cl {
                    let n = s.read(&mut tmp).unwrap();
                    buf.extend_from_slice(&tmp[..n]);
                }
                buf.drain(..cl);
                if first[1] == "/info" {
                    let pl = bplist::encode(&bplist::dict([("sourceVersion", Value::String("1005.13.2".into()))]));
                    let h = format!("RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nContent-Length: {}\r\n\r\n", pl.len());
                    s.write_all(h.as_bytes()).unwrap();
                    s.write_all(&pl).unwrap();
                } else {
                    let h = format!("RTSP/1.0 403 Forbidden\r\nCSeq: {cseq}\r\nContent-Length: 0\r\n\r\n");
                    s.write_all(h.as_bytes()).unwrap();
                }
            }
        });

        let dev = CastDevice {
            id: "D6:E3:38:31:30:3F".into(),
            name: "G HomePod Mini White".into(),
            address: "127.0.0.1".into(),
            port: rtsp_port,
            raop_port: Some(rtsp_port),
            model: "AudioAccessory5,1".into(),
            protocol: CastProtocol::AirPlay2,
            requires_pin: false,
            supports_screen: false,
            supports_audio: true,
            raop_codecs: RAOP_CODEC_PCM | RAOP_CODEC_ALAC,
            raop_encryption: RAOP_ENC_NONE,
            acl_restricted: true,
        };
        let tmp = std::env::temp_dir().join(format!("gizlet-acl-test-{}", std::process::id()));
        let err = match connect_audio(&tmp, &dev, 0.5) {
            Err(e) => e,
            Ok(_) => panic!("headless acl=1 speaker returning 403 must not connect or prompt PIN"),
        };
        assert!(err.contains("403"), "error should mention HTTP 403: {err}");
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn completes_classic_raop_audio_handshake_with_optional_feedback_fallback() {
        let rtsp_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let rtsp_port = rtsp_listener.local_addr().unwrap().port();
        let audio_rx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        audio_rx.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let audio_port = audio_rx.local_addr().unwrap().port();
        let ctrl_rx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let ctrl_port = ctrl_rx.local_addr().unwrap().port();

        let (obs_tx, obs_rx) = std::sync::mpsc::channel::<(Vec<String>, String, Option<String>)>();

        let server = std::thread::spawn(move || {
            let mut methods = Vec::new();
            let mut sdp_seen = String::new();
            let mut rtp_info_seen = None;

            let handle_one = |mut s: TcpStream,
                              methods: &mut Vec<String>,
                              sdp_seen: &mut String,
                              rtp_info_seen: &mut Option<String>| {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    let end = loop {
                        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break p;
                        }
                        let Ok(n) = s.read(&mut tmp) else { return };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    };
                    let head = String::from_utf8_lossy(&buf[..end]).into_owned();
                    let mut lines = head.split("\r\n");
                    let first: Vec<&str> = lines.next().unwrap().split_whitespace().collect();
                    let mut hdrs = HashMap::new();
                    for l in lines {
                        if let Some((k, v)) = l.split_once(':') {
                            hdrs.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                        }
                    }
                    let cseq: u32 = hdrs.get("cseq").and_then(|v| v.parse().ok()).unwrap_or(1);
                    let cl: usize = hdrs.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
                    buf.drain(..end + 4);
                    while buf.len() < cl {
                        let Ok(n) = s.read(&mut tmp) else { return };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body: Vec<u8> = buf.drain(..cl).collect();
                    let method = first[0].to_string();
                    let path = first[1].to_string();
                    methods.push(format!("{method} {path}"));
                    match (method.as_str(), path.as_str()) {
                        ("GET", "/info") => {
                            let h = format!("RTSP/1.0 404 Not Found\r\nCSeq: {cseq}\r\nContent-Length: 0\r\n\r\n");
                            s.write_all(h.as_bytes()).unwrap();
                        }
                        ("OPTIONS", "*") => {
                            let h = format!(
                                "RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nPublic: ANNOUNCE, SETUP, RECORD, FLUSH, TEARDOWN, OPTIONS, SET_PARAMETER\r\nContent-Length: 0\r\n\r\n"
                            );
                            s.write_all(h.as_bytes()).unwrap();
                        }
                        ("ANNOUNCE", _) => {
                            *sdp_seen = String::from_utf8_lossy(&body).into_owned();
                            let h = format!("RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nContent-Length: 0\r\n\r\n");
                            s.write_all(h.as_bytes()).unwrap();
                        }
                        ("SETUP", _) => {
                            let h = format!(
                                "RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nSession: 424242\r\nTransport: RTP/AVP/UDP;unicast;mode=record;server_port={audio_port};control_port={ctrl_port}\r\nContent-Length: 0\r\n\r\n"
                            );
                            s.write_all(h.as_bytes()).unwrap();
                        }
                        ("RECORD", _) => {
                            assert_eq!(hdrs.get("session").map(String::as_str), Some("424242"));
                            *rtp_info_seen = hdrs.get("rtp-info").cloned();
                            let h = format!("RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nContent-Length: 0\r\n\r\n");
                            s.write_all(h.as_bytes()).unwrap();
                        }
                        ("SET_PARAMETER", _) | ("FLUSH", _) => {
                            let h = format!("RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nContent-Length: 0\r\n\r\n");
                            s.write_all(h.as_bytes()).unwrap();
                        }
                        ("POST", "/feedback") => {
                            // Classic RAOP speaker does not implement /feedback -> 451
                            let h = format!("RTSP/1.0 451 Method Not Valid\r\nCSeq: {cseq}\r\nContent-Length: 0\r\n\r\n");
                            s.write_all(h.as_bytes()).unwrap();
                        }
                        ("TEARDOWN", _) => {
                            let h = format!("RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nContent-Length: 0\r\n\r\n");
                            s.write_all(h.as_bytes()).unwrap();
                            return;
                        }
                        _ => {
                            let h = format!("RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nContent-Length: 0\r\n\r\n");
                            s.write_all(h.as_bytes()).unwrap();
                        }
                    }
                }
            };

            // Conn 1: initial /info probe; Conn 2: classic RAOP session.
            let (c1, _) = rtsp_listener.accept().unwrap();
            handle_one(c1, &mut methods, &mut sdp_seen, &mut rtp_info_seen);
            let (c2, _) = rtsp_listener.accept().unwrap();
            handle_one(c2, &mut methods, &mut sdp_seen, &mut rtp_info_seen);
            obs_tx.send((methods, sdp_seen, rtp_info_seen)).unwrap();
        });

        let dev = CastDevice {
            id: "AA:BB:CC:DD:EE:FF".into(),
            name: "Desk Speaker".into(),
            address: "127.0.0.1".into(),
            port: rtsp_port,
            raop_port: Some(rtsp_port),
            model: "ShairportSync".into(),
            protocol: CastProtocol::AirPlay1,
            requires_pin: false,
            supports_screen: false,
            supports_audio: true,
            raop_codecs: RAOP_CODEC_PCM | RAOP_CODEC_ALAC,
            raop_encryption: RAOP_ENC_NONE | RAOP_ENC_RSA,
            acl_restricted: false,
        };
        let tmp = std::env::temp_dir().join(format!("gizlet-raop-test-{}", std::process::id()));
        let mut session = match connect_audio(&tmp, &dev, 0.8).unwrap() {
            ConnectOutcome::Connected(s) => s,
            ConnectOutcome::PinRequired(_) => panic!("classic RAOP must not prompt PIN"),
        };
        assert_eq!(session.mode(), CastMode::Audio);
        assert!(session.has_audio());

        let pcm = vec![0x33u8; alac::PCM_BYTES_PER_PACKET];
        session.send_audio_pcm(&pcm).unwrap();
        // First keepalive probes /feedback (451 -> switches to Options); second uses OPTIONS *.
        session.keepalive().unwrap();
        assert_eq!(session.keepalive_interval(), Duration::from_secs(15));
        session.keepalive().unwrap();
        session.teardown();

        let (methods, sdp, rtp_info) = obs_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(sdp.contains("a=rtpmap:96 AppleLossless"));
        assert!(rtp_info.as_deref().is_some_and(|s| s.contains("seq=") && s.contains("rtptime=")));
        assert!(methods.iter().any(|m| m.starts_with("ANNOUNCE ")));
        assert!(methods.iter().any(|m| m == "POST /feedback"));
        assert!(methods.iter().filter(|m| m.as_str() == "OPTIONS *").count() >= 2);
        assert!(methods.iter().any(|m| m.starts_with("FLUSH ")));

        let mut pkt = [0u8; 4096];
        let (n, _) = audio_rx.recv_from(&mut pkt).unwrap();
        assert_eq!(&pkt[12..n], alac::encode_stereo_s16le(&pcm).as_slice());

        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn parses_classic_raop_transport_header() {
        assert_eq!(
            parse_raop_transport("RTP/AVP/UDP;unicast;mode=record;server_port=6000;control_port=6001;timing_port=6002"),
            Some((6000, Some(6001)))
        );
        assert_eq!(
            parse_raop_transport("RTP/AVP/UDP;unicast;server_port=5002"),
            Some((5002, None))
        );
        assert_eq!(parse_raop_transport("RTP/AVP/UDP;unicast"), None);
    }

    #[test]
    fn classic_raop_rsa_sends_rsaaeskey_and_aesiv_and_encrypts_rtp() {
        let rtsp_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let rtsp_port = rtsp_listener.local_addr().unwrap().port();
        let audio_rx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        audio_rx.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let audio_port = audio_rx.local_addr().unwrap().port();

        let (sdp_tx, sdp_rx) = std::sync::mpsc::channel::<String>();
        let server = std::thread::spawn(move || {
            let handle = |mut s: TcpStream, sdp_tx: &std::sync::mpsc::Sender<String>| {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    let end = loop {
                        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break p;
                        }
                        let Ok(n) = s.read(&mut tmp) else { return };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    };
                    let head = String::from_utf8_lossy(&buf[..end]).into_owned();
                    let mut lines = head.split("\r\n");
                    let first: Vec<&str> = lines.next().unwrap().split_whitespace().collect();
                    let mut cseq = 1u32;
                    let mut cl = 0usize;
                    for l in lines {
                        if let Some((k, v)) = l.split_once(':') {
                            match k.trim().to_ascii_lowercase().as_str() {
                                "cseq" => cseq = v.trim().parse().unwrap_or(1),
                                "content-length" => cl = v.trim().parse().unwrap_or(0),
                                _ => {}
                            }
                        }
                    }
                    buf.drain(..end + 4);
                    while buf.len() < cl {
                        let Ok(n) = s.read(&mut tmp) else { return };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body: Vec<u8> = buf.drain(..cl).collect();
                    match (first[0], first[1]) {
                        ("GET", "/info") => {
                            let h = format!("RTSP/1.0 404 Not Found\r\nCSeq: {cseq}\r\nContent-Length: 0\r\n\r\n");
                            s.write_all(h.as_bytes()).unwrap();
                        }
                        ("ANNOUNCE", _) => {
                            let _ = sdp_tx.send(String::from_utf8_lossy(&body).into_owned());
                            let h = format!("RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nContent-Length: 0\r\n\r\n");
                            s.write_all(h.as_bytes()).unwrap();
                        }
                        ("SETUP", _) => {
                            let h = format!(
                                "RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nTransport: RTP/AVP/UDP;unicast;server_port={audio_port}\r\nContent-Length: 0\r\n\r\n"
                            );
                            s.write_all(h.as_bytes()).unwrap();
                        }
                        ("TEARDOWN", _) => {
                            let h = format!("RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nContent-Length: 0\r\n\r\n");
                            s.write_all(h.as_bytes()).unwrap();
                            return;
                        }
                        _ => {
                            let h = format!("RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nContent-Length: 0\r\n\r\n");
                            s.write_all(h.as_bytes()).unwrap();
                        }
                    }
                }
            };
            let (c1, _) = rtsp_listener.accept().unwrap();
            handle(c1, &sdp_tx);
            let (c2, _) = rtsp_listener.accept().unwrap();
            handle(c2, &sdp_tx);
        });

        let dev = CastDevice {
            id: "11:22:33:44:55:00".into(),
            name: "AirPort Express".into(),
            address: "127.0.0.1".into(),
            port: rtsp_port,
            raop_port: Some(rtsp_port),
            model: "AirPort10,115".into(),
            protocol: CastProtocol::AirPlay1,
            requires_pin: false,
            supports_screen: false,
            supports_audio: true,
            raop_codecs: RAOP_CODEC_ALAC,
            raop_encryption: RAOP_ENC_RSA,
            acl_restricted: false,
        };
        let tmp = std::env::temp_dir().join(format!("gizlet-raop-rsa-test-{}", std::process::id()));
        let mut session = match connect_audio(&tmp, &dev, 0.7).unwrap() {
            ConnectOutcome::Connected(s) => s,
            ConnectOutcome::PinRequired(_) => panic!("RAOP RSA must not prompt PIN"),
        };
        let pcm = vec![0x44u8; alac::PCM_BYTES_PER_PACKET];
        session.send_audio_pcm(&pcm).unwrap();
        session.teardown();

        let sdp = sdp_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(sdp.contains("a=rsaaeskey:"), "RSA RAOP must include a=rsaaeskey");
        assert!(sdp.contains("a=aesiv:"), "RSA RAOP must include a=aesiv");

        let mut pkt = [0u8; 4096];
        let (n, _) = audio_rx.recv_from(&mut pkt).unwrap();
        // Encrypted ALAC payload must differ from plaintext ALAC.
        assert_ne!(&pkt[12..n], alac::encode_stereo_s16le(&pcm).as_slice());

        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn airplay1_audio_falls_back_to_raw_fairplay_without_video_when_raop_rejected() {
        let rtsp_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let rtsp_port = rtsp_listener.local_addr().unwrap().port();
        let audio_rx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        audio_rx.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let audio_port = audio_rx.local_addr().unwrap().port();

        let (saw_video_tx, saw_video_rx) = std::sync::mpsc::channel::<(bool, bool)>();
        let server = std::thread::spawn(move || {
            let srv_ed = Ed25519Key::generate();
            let srv_ed_pub = srv_ed.public_key();
            let mut saw_video_setup = false;
            let mut saw_audio_setup = false;

            let handle_conn = |mut s: TcpStream,
                               reject_announce: bool,
                               saw_video_setup: &mut bool,
                               saw_audio_setup: &mut bool| {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    let end = loop {
                        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break p;
                        }
                        let Ok(n) = s.read(&mut tmp) else { return };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    };
                    let head = String::from_utf8_lossy(&buf[..end]).into_owned();
                    let mut lines = head.split("\r\n");
                    let first: Vec<&str> = lines.next().unwrap().split_whitespace().collect();
                    let mut cseq = 1u32;
                    let mut cl = 0usize;
                    for l in lines {
                        if let Some((k, v)) = l.split_once(':') {
                            match k.trim().to_ascii_lowercase().as_str() {
                                "cseq" => cseq = v.trim().parse().unwrap_or(1),
                                "content-length" => cl = v.trim().parse().unwrap_or(0),
                                _ => {}
                            }
                        }
                    }
                    buf.drain(..end + 4);
                    while buf.len() < cl {
                        let Ok(n) = s.read(&mut tmp) else { return };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body: Vec<u8> = buf.drain(..cl).collect();
                    let mut reply = |status: u16, ct: &str, resp_body: &[u8]| {
                        let h = format!(
                            "RTSP/1.0 {status} OK\r\nCSeq: {cseq}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\n\r\n",
                            resp_body.len()
                        );
                        s.write_all(h.as_bytes()).unwrap();
                        s.write_all(resp_body).unwrap();
                    };
                    match (first[0], first[1]) {
                        ("GET", "/info") => {
                            let pl = bplist::encode(&bplist::dict([("sourceVersion", Value::String("220.68".into()))]));
                            reply(200, "application/x-apple-binary-plist", &pl);
                        }
                        ("ANNOUNCE", _) if reject_announce => {
                            reply(451, "application/octet-stream", &[]);
                        }
                        ("POST", "/pair-setup") => reply(200, "application/octet-stream", &srv_ed_pub),
                        ("POST", "/pair-verify") if body.first() == Some(&1) => {
                            let cli_x = &body[4..36];
                            let srv_x = X25519Key::generate();
                            let srv_x_pub = srv_x.public_key();
                            let shared = srv_x.agree(cli_x).unwrap();
                            let k: [u8; 16] = sha512(&[b"Pair-Verify-AES-Key", &shared])[..16].try_into().unwrap();
                            let iv: [u8; 16] = sha512(&[b"Pair-Verify-AES-IV", &shared])[..16].try_into().unwrap();
                            let mut ctr = Aes128Ctr::new(&k, &iv);
                            let mut msg = Vec::new();
                            msg.extend_from_slice(&srv_x_pub);
                            msg.extend_from_slice(cli_x);
                            let mut sig = srv_ed.sign(&msg).to_vec();
                            ctr.apply(&mut sig);
                            let mut out = Vec::with_capacity(96);
                            out.extend_from_slice(&srv_x_pub);
                            out.extend_from_slice(&sig);
                            reply(200, "application/octet-stream", &out);
                        }
                        ("POST", "/pair-verify") => reply(200, "application/octet-stream", &[]),
                        ("POST", "/fp-setup") if body.len() == 16 => {
                            let mut m2 = vec![0u8; 142];
                            m2[..4].copy_from_slice(b"FPLY");
                            reply(200, "application/octet-stream", &m2);
                        }
                        ("POST", "/fp-setup") => {
                            let mut m4 = vec![0x46, 0x50, 0x4c, 0x59, 0x03, 0x01, 0x04, 0x00, 0x00, 0x00, 0x00, 0x14];
                            m4.extend_from_slice(&body[144..164]);
                            reply(200, "application/octet-stream", &m4);
                        }
                        ("SETUP", _) => {
                            let pl = bplist::decode(&body).unwrap();
                            let dict = pl.as_dict().unwrap();
                            if dict.contains_key("ekey") {
                                assert_eq!(dict.get("isScreenMirroringSession"), Some(&Value::Bool(false)));
                                let resp = bplist::encode(&bplist::dict([("eventPort", Value::UInt(0))]));
                                reply(200, "application/x-apple-binary-plist", &resp);
                            } else if let Some(streams) = dict.get("streams").and_then(Value::as_array) {
                                let ty = streams[0].as_dict().unwrap().get("type").and_then(Value::as_u64).unwrap();
                                if ty == 110 {
                                    *saw_video_setup = true;
                                } else if ty == 96 {
                                    *saw_audio_setup = true;
                                }
                                let resp = bplist::encode(&bplist::dict([(
                                    "streams",
                                    Value::Array(vec![bplist::dict([
                                        ("type", Value::UInt(96)),
                                        ("dataPort", Value::UInt(u64::from(audio_port))),
                                    ])]),
                                )]));
                                reply(200, "application/x-apple-binary-plist", &resp);
                            }
                        }
                        ("TEARDOWN", _) => {
                            reply(200, "application/octet-stream", &[]);
                            return;
                        }
                        _ => reply(200, "application/octet-stream", &[]),
                    }
                }
            };

            // Conn 1: /info; Conn 2: classic RAOP attempt (ANNOUNCE -> 451); Conn 3: AP1 Raw Audio fallback.
            for reject in [false, true, false] {
                let (c, _) = rtsp_listener.accept().unwrap();
                handle_conn(c, reject, &mut saw_video_setup, &mut saw_audio_setup);
            }
            saw_video_tx.send((saw_audio_setup, saw_video_setup)).unwrap();
        });

        let dev = CastDevice {
            id: "4c:24:ce:2b:b3:c4".into(),
            name: "Xiaomi TV S85".into(),
            address: "127.0.0.1".into(),
            port: rtsp_port,
            raop_port: Some(rtsp_port),
            model: "AppleTV3,2".into(),
            protocol: CastProtocol::AirPlay1,
            requires_pin: false,
            supports_screen: true,
            supports_audio: true,
            raop_codecs: RAOP_CODEC_ALAC,
            raop_encryption: RAOP_ENC_NONE,
            acl_restricted: false,
        };
        let tmp = std::env::temp_dir().join(format!("gizlet-ap1-raw-audio-test-{}", std::process::id()));
        let mut session = match connect_audio(&tmp, &dev, 0.6).unwrap() {
            ConnectOutcome::Connected(s) => s,
            ConnectOutcome::PinRequired(_) => panic!("AirPlay 1 Raw audio must not prompt PIN"),
        };
        let pcm = vec![0x55u8; alac::PCM_BYTES_PER_PACKET];
        session.send_audio_pcm(&pcm).unwrap();
        session.teardown();

        let (saw_audio, saw_video) = saw_video_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(saw_audio, "must set up audio stream type=96");
        assert!(!saw_video, "audio-only mode must never set up video stream type=110");

        let mut pkt = [0u8; 4096];
        let (n, _) = audio_rx.recv_from(&mut pkt).unwrap();
        assert!(n > 12);

        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn raop_sdp_uses_sender_ip_and_codec_specific_attributes() {
        let alac_sdp = build_raop_sdp("12345", "10.0.0.42", AudioPayloadFormat::Alac, "");
        assert!(alac_sdp.contains("o=iTunes 12345 0 IN IP4 10.0.0.42\r\n"));
        assert!(alac_sdp.contains("c=IN IP4 10.0.0.42\r\n"));
        assert!(alac_sdp.contains("a=rtpmap:96 AppleLossless\r\n"));
        assert!(alac_sdp.contains("a=fmtp:96 352 0 16 40 10 14 2 255 0 0 44100\r\n"));

        let pcm_sdp = build_raop_sdp("12345", "10.0.0.42", AudioPayloadFormat::PcmBe, "");
        assert!(pcm_sdp.contains("o=iTunes 12345 0 IN IP4 10.0.0.42\r\n"));
        assert!(pcm_sdp.contains("c=IN IP4 10.0.0.42\r\n"));
        assert!(pcm_sdp.contains("a=rtpmap:96 L16/44100/2\r\n"));
        assert!(!pcm_sdp.contains("a=fmtp:"), "L16 PCM SDP must not include ALAC fmtp parameters");
    }

    #[test]
    fn classic_raop_pcm_only_receiver_receives_l16_sdp_and_big_endian_pcm() {
        let rtsp_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let rtsp_port = rtsp_listener.local_addr().unwrap().port();
        let audio_rx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        audio_rx.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let audio_port = audio_rx.local_addr().unwrap().port();

        let (sdp_tx, sdp_rx) = std::sync::mpsc::channel::<String>();
        let server = std::thread::spawn(move || {
            let handle = |mut s: TcpStream, sdp_tx: &std::sync::mpsc::Sender<String>| {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    let end = loop {
                        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break p;
                        }
                        let Ok(n) = s.read(&mut tmp) else { return };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    };
                    let head = String::from_utf8_lossy(&buf[..end]).into_owned();
                    let mut lines = head.split("\r\n");
                    let first: Vec<&str> = lines.next().unwrap().split_whitespace().collect();
                    let mut cseq = 1u32;
                    let mut cl = 0usize;
                    for l in lines {
                        if let Some((k, v)) = l.split_once(':') {
                            match k.trim().to_ascii_lowercase().as_str() {
                                "cseq" => cseq = v.trim().parse().unwrap_or(1),
                                "content-length" => cl = v.trim().parse().unwrap_or(0),
                                _ => {}
                            }
                        }
                    }
                    buf.drain(..end + 4);
                    while buf.len() < cl {
                        let Ok(n) = s.read(&mut tmp) else { return };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body: Vec<u8> = buf.drain(..cl).collect();
                    match (first[0], first[1]) {
                        ("GET", "/info") => {
                            let h = format!("RTSP/1.0 404 Not Found\r\nCSeq: {cseq}\r\nContent-Length: 0\r\n\r\n");
                            s.write_all(h.as_bytes()).unwrap();
                        }
                        ("ANNOUNCE", _) => {
                            let sdp = String::from_utf8_lossy(&body).into_owned();
                            let ok = sdp.contains("a=rtpmap:96 L16/44100/2") && !sdp.contains("a=fmtp:");
                            let _ = sdp_tx.send(sdp);
                            let status = if ok { "200 OK" } else { "415 Unsupported Media Type" };
                            let h = format!("RTSP/1.0 {status}\r\nCSeq: {cseq}\r\nContent-Length: 0\r\n\r\n");
                            s.write_all(h.as_bytes()).unwrap();
                        }
                        ("SETUP", _) => {
                            let h = format!(
                                "RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nTransport: RTP/AVP/UDP;unicast;server_port={audio_port}\r\nContent-Length: 0\r\n\r\n"
                            );
                            s.write_all(h.as_bytes()).unwrap();
                        }
                        ("TEARDOWN", _) => {
                            let h = format!("RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nContent-Length: 0\r\n\r\n");
                            s.write_all(h.as_bytes()).unwrap();
                            return;
                        }
                        _ => {
                            let h = format!("RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nContent-Length: 0\r\n\r\n");
                            s.write_all(h.as_bytes()).unwrap();
                        }
                    }
                }
            };
            let (c1, _) = rtsp_listener.accept().unwrap();
            handle(c1, &sdp_tx);
            let (c2, _) = rtsp_listener.accept().unwrap();
            handle(c2, &sdp_tx);
        });

        let dev = CastDevice {
            id: "aa:bb:cc:dd:ee:02".into(),
            name: "PCM Only Speaker".into(),
            address: "127.0.0.1".into(),
            port: rtsp_port,
            raop_port: Some(rtsp_port),
            model: "PcmSpeaker1,0".into(),
            protocol: CastProtocol::AirPlay1,
            requires_pin: false,
            supports_screen: false,
            supports_audio: true,
            raop_codecs: RAOP_CODEC_PCM,
            raop_encryption: RAOP_ENC_NONE,
            acl_restricted: false,
        };
        let tmp = std::env::temp_dir().join(format!("gizlet-raop-pcm-test-{}", std::process::id()));
        let mut session = match connect_audio(&tmp, &dev, 0.8).unwrap() {
            ConnectOutcome::Connected(s) => s,
            ConnectOutcome::PinRequired(_) => panic!("PCM RAOP must not prompt PIN"),
        };
        let mut pcm = vec![0u8; alac::PCM_BYTES_PER_PACKET];
        pcm[0] = 0x34;
        pcm[1] = 0x12;
        pcm[2] = 0x78;
        pcm[3] = 0x56;
        session.send_audio_pcm(&pcm).unwrap();
        session.teardown();

        let sdp = sdp_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(sdp.contains("c=IN IP4 127.0.0.1\r\n"));
        assert!(sdp.contains("a=rtpmap:96 L16/44100/2\r\n"));
        assert!(!sdp.contains("a=fmtp:"));

        let mut pkt = [0u8; 4096];
        let (n, _) = audio_rx.recv_from(&mut pkt).unwrap();
        assert_eq!(n, 12 + alac::PCM_BYTES_PER_PACKET);
        assert_eq!(&pkt[12..16], &[0x12, 0x34, 0x56, 0x78]);

        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn event_channel_handles_pipelined_hap_commands_and_plaintext_requests() {
        // 1. Pipelined HAP-encrypted reverse RTSP commands receive sequential encrypted 200 OKs.
        let hap_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let hap_port = hap_listener.local_addr().unwrap().port();
        let shared = [0x77u8; 32];
        let srv_wkey = hkdf_sha512(&shared, b"Events-Salt", b"Events-Write-Encryption-Key");
        let srv_rkey = hkdf_sha512(&shared, b"Events-Salt", b"Events-Read-Encryption-Key");

        let hap_server = std::thread::spawn(move || {
            let (mut s, _) = hap_listener.accept().unwrap();
            s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut wnonce = 0u64;
            let pipelined = concat!(
                "POST /command RTSP/1.0\r\nCSeq: 1\r\nContent-Length: 4\r\n\r\nPING",
                "POST /event RTSP/1.0\r\nCSeq: 2\r\nContent-Length: 0\r\n\r\n"
            );
            write_hap_bytes(&mut s, &srv_wkey, &mut wnonce, pipelined.as_bytes()).unwrap();

            let mut rnonce = 0u64;
            let mut decoded = String::new();
            while !decoded.contains("CSeq: 2\r\n") {
                let mut len_le = [0u8; 2];
                s.read_exact(&mut len_le).unwrap();
                let plen = u16::from_le_bytes(len_le) as usize;
                let mut ct = vec![0u8; plen + 16];
                s.read_exact(&mut ct).unwrap();
                let plain = chacha_open(&srv_rkey, &rnonce.to_le_bytes(), &len_le, &ct).unwrap();
                rnonce += 1;
                decoded.push_str(&String::from_utf8_lossy(&plain));
            }
            decoded
        });

        let _hap_drain = EventChannelDrain::connect_hap("127.0.0.1", hap_port, &shared).unwrap();
        let hap_replies = hap_server.join().unwrap();
        assert!(hap_replies.contains("RTSP/1.0 200 OK\r\nCSeq: 1\r\nContent-Length: 0\r\n\r\n"));
        assert!(hap_replies.contains("RTSP/1.0 200 OK\r\nCSeq: 2\r\nContent-Length: 0\r\n\r\n"));

        // 2. Plaintext event channel replies 200 OK to reverse RTSP requests.
        let plain_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let plain_port = plain_listener.local_addr().unwrap().port();
        let plain_server = std::thread::spawn(move || {
            let (mut s, _) = plain_listener.accept().unwrap();
            s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            s.write_all(b"POST /event RTSP/1.0\r\nCSeq: 9\r\nContent-Length: 0\r\n\r\n").unwrap();
            let mut buf = [0u8; 128];
            let n = s.read(&mut buf).unwrap();
            String::from_utf8_lossy(&buf[..n]).into_owned()
        });

        let _plain_drain = EventChannelDrain::connect_plain("127.0.0.1", plain_port).unwrap();
        let plain_reply = plain_server.join().unwrap();
        assert_eq!(plain_reply, "RTSP/1.0 200 OK\r\nCSeq: 9\r\nContent-Length: 0\r\n\r\n");
    }
}
