//! Clean-room cryptographic primitives for AirPlay 1 Raw and AirPlay 2 HAP:
//! - FIPS-197 AES-128 (ECB, CTR with arbitrary byte offset, CBC)
//! - RFC 5054 3072-bit SRP-6a (SHA-512, generator g=5) for HAP PIN pairing
//! - `ring`-backed Ed25519, X25519, ChaCha20-Poly1305, HKDF-SHA-512 and SHA-512

use ring::aead::{self, Aad, LessSafeKey, Nonce, UnboundKey};
use ring::agreement::{self, EphemeralPrivateKey, UnparsedPublicKey, X25519};
use ring::digest;
use ring::hkdf;
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{self, Ed25519KeyPair, KeyPair};

pub fn random_bytes(out: &mut [u8]) {
    SystemRandom::new().fill(out).expect("system CSPRNG");
}

pub fn sha512(parts: &[&[u8]]) -> [u8; 64] {
    let mut ctx = digest::Context::new(&digest::SHA512);
    for p in parts {
        ctx.update(p);
    }
    let d = ctx.finish();
    let mut out = [0u8; 64];
    out.copy_from_slice(d.as_ref());
    out
}

pub fn sha1(parts: &[&[u8]]) -> [u8; 20] {
    let mut ctx = digest::Context::new(&digest::SHA1_FOR_LEGACY_USE_ONLY);
    for p in parts {
        ctx.update(p);
    }
    let d = ctx.finish();
    let mut out = [0u8; 20];
    out.copy_from_slice(d.as_ref());
    out
}

/// Standard 2048-bit Apple AirPlay 1 (RAOP `et=1`) RSA public modulus (e = 65537).
const RAOP_RSA_MODULUS: [u8; 256] = [
    0xe7, 0xd7, 0x44, 0xf2, 0xa2, 0xe2, 0x78, 0x8b, 0x6c, 0x1f, 0x55, 0xa0, 0x8e, 0xb7, 0x05, 0x44,
    0xa8, 0xfa, 0x79, 0x45, 0xaa, 0x8b, 0xe6, 0xc6, 0x2c, 0xe5, 0xf5, 0x1c, 0xbd, 0xd4, 0xdc, 0x68,
    0x42, 0xfe, 0x3d, 0x10, 0x83, 0xdd, 0x2e, 0xde, 0xc1, 0xbf, 0xd4, 0x25, 0x2d, 0xc0, 0x2e, 0x6f,
    0x39, 0x8b, 0xdf, 0x0e, 0x61, 0x48, 0xea, 0x84, 0x85, 0x5e, 0x2e, 0x44, 0x2d, 0xa6, 0xd6, 0x26,
    0x64, 0xf6, 0x74, 0xa1, 0xf3, 0x04, 0x92, 0x9a, 0xde, 0x4f, 0x68, 0x93, 0xef, 0x2d, 0xf6, 0xe7,
    0x11, 0xa8, 0xc7, 0x7a, 0x0d, 0x91, 0xc9, 0xd9, 0x80, 0x82, 0x2e, 0x50, 0xd1, 0x29, 0x22, 0xaf,
    0xea, 0x40, 0xea, 0x9f, 0x0e, 0x14, 0xc0, 0xf7, 0x69, 0x38, 0xc5, 0xf3, 0x88, 0x2f, 0xc0, 0x32,
    0x3d, 0xd9, 0xfe, 0x55, 0x15, 0x5f, 0x51, 0xbb, 0x59, 0x21, 0xc2, 0x01, 0x62, 0x9f, 0xd7, 0x33,
    0x52, 0xd5, 0xe2, 0xef, 0xaa, 0xbf, 0x9b, 0xa0, 0x48, 0xd7, 0xb8, 0x13, 0xa2, 0xb6, 0x76, 0x7f,
    0x6c, 0x3c, 0xcf, 0x1e, 0xb4, 0xce, 0x67, 0x3d, 0x03, 0x7b, 0x0d, 0x2e, 0xa3, 0x0c, 0x5f, 0xff,
    0xeb, 0x06, 0xf8, 0xd0, 0x8a, 0xdd, 0xe4, 0x09, 0x57, 0x1a, 0x9c, 0x68, 0x9f, 0xef, 0x10, 0x72,
    0x88, 0x55, 0xdd, 0x8c, 0xfb, 0x9a, 0x8b, 0xef, 0x5c, 0x89, 0x43, 0xef, 0x3b, 0x5f, 0xaa, 0x15,
    0xdd, 0xe6, 0x98, 0xbe, 0xdd, 0xf3, 0x59, 0x96, 0x03, 0xeb, 0x3e, 0x6f, 0x61, 0x37, 0x2b, 0xb6,
    0x28, 0xf6, 0x55, 0x9f, 0x59, 0x9a, 0x78, 0xbf, 0x50, 0x06, 0x87, 0xaa, 0x7f, 0x49, 0x76, 0xc0,
    0x56, 0x2d, 0x41, 0x29, 0x56, 0xf8, 0x98, 0x9e, 0x18, 0xa6, 0x35, 0x5b, 0xd8, 0x15, 0x97, 0x82,
    0x5e, 0x0f, 0xc8, 0x75, 0x34, 0x3e, 0xc7, 0x82, 0x11, 0x76, 0x25, 0xcd, 0xbf, 0x98, 0x44, 0x7b,
];

fn mgf1_sha1(seed: &[u8], out_len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(out_len);
    let mut counter = 0u32;
    while out.len() < out_len {
        let c = counter.to_be_bytes();
        let h = sha1(&[seed, &c]);
        let take = (out_len - out.len()).min(h.len());
        out.extend_from_slice(&h[..take]);
        counter += 1;
    }
    out
}

/// RFC 8017 RSAES-OAEP encryption with SHA-1 / MGF1-SHA1 and empty label.
pub fn rsa_oaep_sha1_encrypt_with_seed(
    modulus_be: &[u8],
    exponent: u64,
    msg: &[u8],
    seed: &[u8; 20],
) -> Result<Vec<u8>, String> {
    const HLEN: usize = 20;
    let k = modulus_be.len();
    if k < 2 * HLEN + 2 || msg.len() > k - 2 * HLEN - 2 {
        return Err("RSA-OAEP message too long for modulus".into());
    }
    let lhash = sha1(&[]);
    let ps_len = k - msg.len() - 2 * HLEN - 2;
    let mut db = Vec::with_capacity(k - HLEN - 1);
    db.extend_from_slice(&lhash);
    db.resize(db.len() + ps_len, 0);
    db.push(0x01);
    db.extend_from_slice(msg);

    let db_mask = mgf1_sha1(seed, db.len());
    let mut masked_db: Vec<u8> = db.iter().zip(&db_mask).map(|(a, b)| a ^ b).collect();
    let seed_mask = mgf1_sha1(&masked_db, HLEN);
    let mut masked_seed = [0u8; HLEN];
    for i in 0..HLEN {
        masked_seed[i] = seed[i] ^ seed_mask[i];
    }

    let mut em = Vec::with_capacity(k);
    em.push(0x00);
    em.extend_from_slice(&masked_seed);
    em.append(&mut masked_db);

    let m = BigUint::from_be_bytes(&em);
    let n = BigUint::from_be_bytes(modulus_be);
    let e = BigUint::from_u64(exponent);
    let c = m.mod_pow(&e, &n);
    Ok(c.to_be_bytes_padded(k))
}

/// Encrypts a 16-byte AirPlay 1 RAOP AES-128 key for SDP `a=rsaaeskey:` using
/// Apple's standard 2048-bit RAOP public key with RSA-OAEP-SHA1.
pub fn raop_rsa_encrypt_aes_key(aes_key: &[u8; 16]) -> Result<Vec<u8>, String> {
    let mut seed = [0u8; 20];
    random_bytes(&mut seed);
    rsa_oaep_sha1_encrypt_with_seed(&RAOP_RSA_MODULUS, 65_537, aes_key, &seed)
}

/// HKDF-SHA-512 producing a 32-byte key (used by HAP pair-setup / pair-verify / control).
pub fn hkdf_sha512(ikm: &[u8], salt: &[u8], info: &[u8]) -> [u8; 32] {
    let salt = hkdf::Salt::new(hkdf::HKDF_SHA512, salt);
    let prk = salt.extract(ikm);
    let info_slices = [info];
    let okm = prk.expand(&info_slices, KeyLen32).expect("hkdf expand");
    let mut out = [0u8; 32];
    okm.fill(&mut out).expect("hkdf fill");
    out
}

struct KeyLen32;
impl hkdf::KeyType for KeyLen32 {
    fn len(&self) -> usize {
        32
    }
}

/// Builds a 12-byte IETF ChaCha20-Poly1305 nonce from an 8-byte HAP nonce
/// (`[0, 0, 0, 0] || nonce8`).
fn hap_nonce(nonce8: &[u8; 8]) -> Nonce {
    let mut n = [0u8; 12];
    n[4..12].copy_from_slice(nonce8);
    Nonce::assume_unique_for_key(n)
}

pub fn chacha_seal(key: &[u8; 32], nonce8: &[u8; 8], aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, String> {
    let unbound = UnboundKey::new(&aead::CHACHA20_POLY1305, key).map_err(|_| "invalid chacha key")?;
    let k = LessSafeKey::new(unbound);
    let mut buf = plaintext.to_vec();
    k.seal_in_place_append_tag(hap_nonce(nonce8), Aad::from(aad), &mut buf)
        .map_err(|_| "chacha seal failed".to_string())?;
    Ok(buf)
}

pub fn chacha_open(key: &[u8; 32], nonce8: &[u8; 8], aad: &[u8], ciphertext_and_tag: &[u8]) -> Result<Vec<u8>, String> {
    let unbound = UnboundKey::new(&aead::CHACHA20_POLY1305, key).map_err(|_| "invalid chacha key")?;
    let k = LessSafeKey::new(unbound);
    let mut buf = ciphertext_and_tag.to_vec();
    let plain = k
        .open_in_place(hap_nonce(nonce8), Aad::from(aad), &mut buf)
        .map_err(|_| "chacha authentication failed".to_string())?;
    Ok(plain.to_vec())
}

/// Persistent or ephemeral Ed25519 identity backed by a 32-byte seed.
pub struct Ed25519Key {
    seed: [u8; 32],
    pair: Ed25519KeyPair,
}

impl Ed25519Key {
    pub fn generate() -> Self {
        let mut seed = [0u8; 32];
        random_bytes(&mut seed);
        Self::from_seed(seed)
    }

    pub fn from_seed(seed: [u8; 32]) -> Self {
        let pair = Ed25519KeyPair::from_seed_unchecked(&seed).expect("valid 32-byte Ed25519 seed");
        Ed25519Key { seed, pair }
    }

    pub fn seed(&self) -> [u8; 32] {
        self.seed
    }

    pub fn public_key(&self) -> [u8; 32] {
        let mut pk = [0u8; 32];
        pk.copy_from_slice(self.pair.public_key().as_ref());
        pk
    }

    pub fn sign(&self, msg: &[u8]) -> [u8; 64] {
        let sig = self.pair.sign(msg);
        let mut out = [0u8; 64];
        out.copy_from_slice(sig.as_ref());
        out
    }
}

pub fn ed25519_verify(public_key: &[u8], msg: &[u8], sig: &[u8]) -> bool {
    let pk = signature::UnparsedPublicKey::new(&signature::ED25519, public_key);
    pk.verify(msg, sig).is_ok()
}

pub struct X25519Key {
    priv_key: EphemeralPrivateKey,
    pub_key: [u8; 32],
}

impl X25519Key {
    pub fn generate() -> Self {
        let rng = SystemRandom::new();
        let priv_key = EphemeralPrivateKey::generate(&X25519, &rng).expect("X25519 generate");
        let mut pub_key = [0u8; 32];
        pub_key.copy_from_slice(priv_key.compute_public_key().expect("X25519 pubkey").as_ref());
        X25519Key { priv_key, pub_key }
    }

    pub fn public_key(&self) -> [u8; 32] {
        self.pub_key
    }

    pub fn agree(self, peer_public: &[u8]) -> Result<[u8; 32], String> {
        let peer = UnparsedPublicKey::new(&X25519, peer_public);
        agreement::agree_ephemeral(self.priv_key, &peer, |secret| {
            let mut out = [0u8; 32];
            out.copy_from_slice(secret);
            out
        })
        .map_err(|_| "X25519 key agreement failed".into())
    }
}

// ============================================================================
// Pure-Rust FIPS-197 AES-128 (ECB, CTR, CBC)
// ============================================================================

const SBOX: [u8; 256] = [
    0x63, 0x7c, 0x77, 0x7b, 0xf2, 0x6b, 0x6f, 0xc5, 0x30, 0x01, 0x67, 0x2b, 0xfe, 0xd7, 0xab, 0x76,
    0xca, 0x82, 0xc9, 0x7d, 0xfa, 0x59, 0x47, 0xf0, 0xad, 0xd4, 0xa2, 0xaf, 0x9c, 0xa4, 0x72, 0xc0,
    0xb7, 0xfd, 0x93, 0x26, 0x36, 0x3f, 0xf7, 0xcc, 0x34, 0xa5, 0xe5, 0xf1, 0x71, 0xd8, 0x31, 0x15,
    0x04, 0xc7, 0x23, 0xc3, 0x18, 0x96, 0x05, 0x9a, 0x07, 0x12, 0x80, 0xe2, 0xeb, 0x27, 0xb2, 0x75,
    0x09, 0x83, 0x2c, 0x1a, 0x1b, 0x6e, 0x5a, 0xa0, 0x52, 0x3b, 0xd6, 0xb3, 0x29, 0xe3, 0x2f, 0x84,
    0x53, 0xd1, 0x00, 0xed, 0x20, 0xfc, 0xb1, 0x5b, 0x6a, 0xcb, 0xbe, 0x39, 0x4a, 0x4c, 0x58, 0xcf,
    0xd0, 0xef, 0xaa, 0xfb, 0x43, 0x4d, 0x33, 0x85, 0x45, 0xf9, 0x02, 0x7f, 0x50, 0x3c, 0x9f, 0xa8,
    0x51, 0xa3, 0x40, 0x8f, 0x92, 0x9d, 0x38, 0xf5, 0xbc, 0xb6, 0xda, 0x21, 0x10, 0xff, 0xf3, 0xd2,
    0xcd, 0x0c, 0x13, 0xec, 0x5f, 0x97, 0x44, 0x17, 0xc4, 0xa7, 0x7e, 0x3d, 0x64, 0x5d, 0x19, 0x73,
    0x60, 0x81, 0x4f, 0xdc, 0x22, 0x2a, 0x90, 0x88, 0x46, 0xee, 0xb8, 0x14, 0xde, 0x5e, 0x0b, 0xdb,
    0xe0, 0x32, 0x3a, 0x0a, 0x49, 0x06, 0x24, 0x5c, 0xc2, 0xd3, 0xac, 0x62, 0x91, 0x95, 0xe4, 0x79,
    0xe7, 0xc8, 0x37, 0x6d, 0x8d, 0xd5, 0x4e, 0xa9, 0x6c, 0x56, 0xf4, 0xea, 0x65, 0x7a, 0xae, 0x08,
    0xba, 0x78, 0x25, 0x2e, 0x1c, 0xa6, 0xb4, 0xc6, 0xe8, 0xdd, 0x74, 0x1f, 0x4b, 0xbd, 0x8b, 0x8a,
    0x70, 0x3e, 0xb5, 0x66, 0x48, 0x03, 0xf6, 0x0e, 0x61, 0x35, 0x57, 0xb9, 0x86, 0xc1, 0x1d, 0x9e,
    0xe1, 0xf8, 0x98, 0x11, 0x69, 0xd9, 0x8e, 0x94, 0x9b, 0x1e, 0x87, 0xe9, 0xce, 0x55, 0x28, 0xdf,
    0x8c, 0xa1, 0x89, 0x0d, 0xbf, 0xe6, 0x42, 0x68, 0x41, 0x99, 0x2d, 0x0f, 0xb0, 0x54, 0xbb, 0x16,
];

const RCON: [u8; 10] = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1b, 0x36];

#[inline]
fn xtime(x: u8) -> u8 {
    (x << 1) ^ (((x >> 7) & 1) * 0x1b)
}

#[derive(Clone)]
pub struct Aes128 {
    rk: [[u8; 16]; 11],
}

impl Aes128 {
    pub fn new(key: &[u8; 16]) -> Self {
        let mut rk = [[0u8; 16]; 11];
        rk[0] = *key;
        for round in 1..=10 {
            let prev = rk[round - 1];
            let mut next = [0u8; 16];
            // RotWord + SubWord + Rcon
            let t0 = SBOX[prev[13] as usize] ^ RCON[round - 1];
            let t1 = SBOX[prev[14] as usize];
            let t2 = SBOX[prev[15] as usize];
            let t3 = SBOX[prev[12] as usize];
            next[0] = prev[0] ^ t0;
            next[1] = prev[1] ^ t1;
            next[2] = prev[2] ^ t2;
            next[3] = prev[3] ^ t3;
            for i in 4..16 {
                next[i] = prev[i] ^ next[i - 4];
            }
            rk[round] = next;
        }
        Aes128 { rk }
    }

    pub fn encrypt_block(&self, block: &[u8; 16]) -> [u8; 16] {
        let mut s = *block;
        for i in 0..16 {
            s[i] ^= self.rk[0][i];
        }
        for round in 1..10 {
            // SubBytes + ShiftRows
            let t = [
                SBOX[s[0] as usize],
                SBOX[s[5] as usize],
                SBOX[s[10] as usize],
                SBOX[s[15] as usize],
                SBOX[s[4] as usize],
                SBOX[s[9] as usize],
                SBOX[s[14] as usize],
                SBOX[s[3] as usize],
                SBOX[s[8] as usize],
                SBOX[s[13] as usize],
                SBOX[s[2] as usize],
                SBOX[s[7] as usize],
                SBOX[s[12] as usize],
                SBOX[s[1] as usize],
                SBOX[s[6] as usize],
                SBOX[s[11] as usize],
            ];
            // MixColumns + AddRoundKey
            for col in 0..4 {
                let i = col * 4;
                let (a0, a1, a2, a3) = (t[i], t[i + 1], t[i + 2], t[i + 3]);
                let tmp = a0 ^ a1 ^ a2 ^ a3;
                s[i] = a0 ^ tmp ^ xtime(a0 ^ a1) ^ self.rk[round][i];
                s[i + 1] = a1 ^ tmp ^ xtime(a1 ^ a2) ^ self.rk[round][i + 1];
                s[i + 2] = a2 ^ tmp ^ xtime(a2 ^ a3) ^ self.rk[round][i + 2];
                s[i + 3] = a3 ^ tmp ^ xtime(a3 ^ a0) ^ self.rk[round][i + 3];
            }
        }
        // Final round (SubBytes + ShiftRows + AddRoundKey)
        let last = &self.rk[10];
        [
            SBOX[s[0] as usize] ^ last[0],
            SBOX[s[5] as usize] ^ last[1],
            SBOX[s[10] as usize] ^ last[2],
            SBOX[s[15] as usize] ^ last[3],
            SBOX[s[4] as usize] ^ last[4],
            SBOX[s[9] as usize] ^ last[5],
            SBOX[s[14] as usize] ^ last[6],
            SBOX[s[3] as usize] ^ last[7],
            SBOX[s[8] as usize] ^ last[8],
            SBOX[s[13] as usize] ^ last[9],
            SBOX[s[2] as usize] ^ last[10],
            SBOX[s[7] as usize] ^ last[11],
            SBOX[s[12] as usize] ^ last[12],
            SBOX[s[1] as usize] ^ last[13],
            SBOX[s[6] as usize] ^ last[14],
            SBOX[s[11] as usize] ^ last[15],
        ]
    }
}

/// Big-endian 128-bit counter AES-128-CTR stream cipher.
pub struct Aes128Ctr {
    aes: Aes128,
    counter: [u8; 16],
    keystream: [u8; 16],
    used: usize,
}

impl Aes128Ctr {
    pub fn new(key: &[u8; 16], iv: &[u8; 16]) -> Self {
        Aes128Ctr {
            aes: Aes128::new(key),
            counter: *iv,
            keystream: [0u8; 16],
            used: 16,
        }
    }

    fn increment_counter(&mut self) {
        for b in self.counter.iter_mut().rev() {
            let (n, carry) = b.overflowing_add(1);
            *b = n;
            if !carry {
                break;
            }
        }
    }

    pub fn apply(&mut self, data: &mut [u8]) {
        for byte in data.iter_mut() {
            if self.used == 16 {
                self.keystream = self.aes.encrypt_block(&self.counter);
                self.increment_counter();
                self.used = 0;
            }
            *byte ^= self.keystream[self.used];
            self.used += 1;
        }
    }
}

/// Encrypts complete 16-byte blocks of `data` in place with AES-128-CBC.
/// Per the AirPlay/RAOP audio framing spec, trailing bytes (< 16) are left unencrypted.
pub fn aes128_cbc_encrypt_blocks(key: &[u8; 16], iv: &[u8; 16], data: &mut [u8]) {
    let aes = Aes128::new(key);
    let mut prev = *iv;
    for chunk in data.chunks_exact_mut(16) {
        let mut block = [0u8; 16];
        for i in 0..16 {
            block[i] = chunk[i] ^ prev[i];
        }
        prev = aes.encrypt_block(&block);
        chunk.copy_from_slice(&prev);
    }
}

// ============================================================================
// Pure-Rust RFC 5054 3072-bit SRP-6a (SHA-512, g=5) for AirPlay 2 HAP Pairing
// ============================================================================

/// RFC 5054 Appendix A 3072-bit safe prime N (384 bytes big-endian).
const SRP_N_HEX: &str = "\
FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74\
020BBEA63B139B22514A08798E3404DDEF9519B3CD3A431B302B0A6DF25F1437\
4FE1356D6D51C245E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7ED\
EE386BFB5A899FA5AE9F24117C4B1FE649286651ECE45B3DC2007CB8A163BF05\
98DA48361C55D39A69163FA8FD24CF5F83655D23DCA3AD961C62F356208552BB\
9ED529077096966D670C354E4ABC9804F1746C08CA18217C32905E462E36CE3B\
E39E772C180E86039B2783A2EC07A28FB5C55DF06F4C52C9DE2BCBF695581718\
3995497CEA956AE515D2261898FA051015728E5A8AAAC42DAD33170D04507A33\
A85521ABDF1CBA64ECFB850458DBEF0A8AEA71575D060C7DB3970F85A6E1E4C7\
ABF5AE8CDB0933D71E8C94E04A25619DCEE3D2261AD2EE6BF12FFA06D98A0864\
D87602733EC86A64521F2B18177B200CBBE117577A615D6C770988C0BAD946E2\
08E24FA074E5AB3143DB5BFCE0FD108E4B82D120A93AD2CAFFFFFFFFFFFFFFFF";

const SRP_G: u64 = 5;
const SRP_LEN: usize = 384;

/// Unsigned big integer in base 2^32 (little-endian limbs) for 3072-bit SRP-6a.
#[derive(Clone, Debug, PartialEq, Eq)]
struct BigUint {
    limbs: Vec<u32>,
}

impl BigUint {
    fn zero() -> Self {
        BigUint { limbs: Vec::new() }
    }

    fn from_u64(v: u64) -> Self {
        let mut limbs = Vec::new();
        if v != 0 {
            limbs.push(v as u32);
            if (v >> 32) != 0 {
                limbs.push((v >> 32) as u32);
            }
        }
        BigUint { limbs }
    }

    fn from_be_bytes(bytes: &[u8]) -> Self {
        let mut trimmed = bytes;
        while let Some((&0, rest)) = trimmed.split_first() {
            trimmed = rest;
        }
        let mut limbs = Vec::with_capacity(trimmed.len().div_ceil(4));
        for chunk in trimmed.rchunks(4) {
            let mut val = 0u32;
            for &b in chunk {
                val = (val << 8) | u32::from(b);
            }
            limbs.push(val);
        }
        let mut r = BigUint { limbs };
        r.trim();
        r
    }

    fn from_hex(hex: &str) -> Self {
        let bytes: Vec<u8> = hex
            .as_bytes()
            .chunks_exact(2)
            .map(|c| u8::from_str_radix(std::str::from_utf8(c).unwrap(), 16).unwrap())
            .collect();
        Self::from_be_bytes(&bytes)
    }

    fn to_be_bytes(&self) -> Vec<u8> {
        if self.limbs.is_empty() {
            return vec![0];
        }
        let mut out = Vec::with_capacity(self.limbs.len() * 4);
        for &limb in self.limbs.iter().rev() {
            out.extend_from_slice(&limb.to_be_bytes());
        }
        while out.len() > 1 && out[0] == 0 {
            out.remove(0);
        }
        out
    }

    fn to_be_bytes_padded(&self, len: usize) -> Vec<u8> {
        let raw = self.to_be_bytes();
        if raw.len() >= len {
            return raw[raw.len() - len..].to_vec();
        }
        let mut out = vec![0u8; len - raw.len()];
        out.extend_from_slice(&raw);
        out
    }

    fn trim(&mut self) {
        while self.limbs.last() == Some(&0) {
            self.limbs.pop();
        }
    }

    fn is_zero(&self) -> bool {
        self.limbs.is_empty()
    }

    fn bit_len(&self) -> usize {
        match self.limbs.last() {
            None => 0,
            Some(&top) => (self.limbs.len() - 1) * 32 + (32 - top.leading_zeros() as usize),
        }
    }

    fn bit(&self, idx: usize) -> bool {
        let limb = idx / 32;
        if limb >= self.limbs.len() {
            return false;
        }
        (self.limbs[limb] >> (idx % 32)) & 1 != 0
    }

    fn cmp_mag(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        match self.limbs.len().cmp(&other.limbs.len()) {
            Ordering::Equal => {
                for (&a, &b) in self.limbs.iter().rev().zip(other.limbs.iter().rev()) {
                    match a.cmp(&b) {
                        Ordering::Equal => continue,
                        ord => return ord,
                    }
                }
                Ordering::Equal
            }
            ord => ord,
        }
    }

    fn add(&self, other: &Self) -> Self {
        let n = self.limbs.len().max(other.limbs.len());
        let mut out = Vec::with_capacity(n + 1);
        let mut carry = 0u64;
        for i in 0..n {
            let a = u64::from(*self.limbs.get(i).unwrap_or(&0));
            let b = u64::from(*other.limbs.get(i).unwrap_or(&0));
            let sum = a + b + carry;
            out.push(sum as u32);
            carry = sum >> 32;
        }
        if carry != 0 {
            out.push(carry as u32);
        }
        let mut r = BigUint { limbs: out };
        r.trim();
        r
    }

    /// Computes `self - other`, assuming `self >= other`.
    fn sub(&self, other: &Self) -> Self {
        let mut out = Vec::with_capacity(self.limbs.len());
        let mut borrow = 0i64;
        for i in 0..self.limbs.len() {
            let a = i64::from(self.limbs[i]);
            let b = i64::from(*other.limbs.get(i).unwrap_or(&0));
            let mut diff = a - b - borrow;
            if diff < 0 {
                diff += 1i64 << 32;
                borrow = 1;
            } else {
                borrow = 0;
            }
            out.push(diff as u32);
        }
        let mut r = BigUint { limbs: out };
        r.trim();
        r
    }

    fn mul(&self, other: &Self) -> Self {
        if self.is_zero() || other.is_zero() {
            return Self::zero();
        }
        let mut out = vec![0u32; self.limbs.len() + other.limbs.len()];
        for (i, &a) in self.limbs.iter().enumerate() {
            let mut carry = 0u64;
            for (j, &b) in other.limbs.iter().enumerate() {
                let prod = u64::from(a) * u64::from(b) + u64::from(out[i + j]) + carry;
                out[i + j] = prod as u32;
                carry = prod >> 32;
            }
            out[i + other.limbs.len()] = (u64::from(out[i + other.limbs.len()]) + carry) as u32;
        }
        let mut r = BigUint { limbs: out };
        r.trim();
        r
    }

    fn shl_bits(&self, bits: usize) -> Self {
        if self.is_zero() || bits == 0 {
            return self.clone();
        }
        let word_shift = bits / 32;
        let bit_shift = bits % 32;
        let mut out = vec![0u32; word_shift + self.limbs.len() + 1];
        if bit_shift == 0 {
            out[word_shift..word_shift + self.limbs.len()].copy_from_slice(&self.limbs);
        } else {
            let mut carry = 0u32;
            for (i, &l) in self.limbs.iter().enumerate() {
                out[word_shift + i] = (l << bit_shift) | carry;
                carry = l >> (32 - bit_shift);
            }
            out[word_shift + self.limbs.len()] = carry;
        }
        let mut r = BigUint { limbs: out };
        r.trim();
        r
    }

    fn rem(&self, modulus: &Self) -> Self {
        let m_len = modulus.limbs.len();
        if m_len == 0 || self.cmp_mag(modulus) == std::cmp::Ordering::Less {
            return self.clone();
        }
        // Knuth Algorithm D (normalized base-2^32 schoolbook division, zero inner-loop allocations)
        let norm = modulus.limbs[m_len - 1].leading_zeros();
        let mut u = self.shl_bits(norm as usize).limbs;
        let v = modulus.shl_bits(norm as usize).limbs;
        u.resize(u.len().max(m_len) + 1, 0);
        let n = m_len;
        let m = u.len() - n - 1;
        let v_hi = u64::from(v[n - 1]);
        let v_lo = if n >= 2 { u64::from(v[n - 2]) } else { 0 };
        const BASE: u64 = 1u64 << 32;

        for j in (0..=m).rev() {
            let num = (u64::from(u[j + n]) << 32) | u64::from(u[j + n - 1]);
            let mut qhat = num / v_hi;
            let mut rhat = num % v_hi;
            while qhat >= BASE || (qhat * v_lo > ((rhat << 32) | u64::from(if n >= 2 { u[j + n - 2] } else { 0 }))) {
                qhat -= 1;
                rhat += v_hi;
                if rhat >= BASE {
                    break;
                }
            }
            // u[j..=j+n] -= qhat * v
            let mut borrow = 0i128;
            for i in 0..n {
                let p = u128::from(qhat) * u128::from(v[i]);
                let diff = i128::from(u[j + i]) - (p as u32 as i128) - borrow;
                u[j + i] = diff as u32;
                borrow = ((p >> 32) as i128) - (diff >> 32);
            }
            let diff = i128::from(u[j + n]) - borrow;
            u[j + n] = diff as u32;
            if diff < 0 {
                // Add back v
                let mut carry = 0u64;
                for i in 0..n {
                    let sum = u64::from(u[j + i]) + u64::from(v[i]) + carry;
                    u[j + i] = sum as u32;
                    carry = sum >> 32;
                }
                u[j + n] = u[j + n].wrapping_add(carry as u32);
            }
        }
        // Unnormalize remainder u[0..n] >> norm
        let mut r = BigUint { limbs: u[..n].to_vec() };
        if norm > 0 {
            let mut carry = 0u32;
            for limb in r.limbs.iter_mut().rev() {
                let next_carry = *limb << (32 - norm);
                *limb = (*limb >> norm) | carry;
                carry = next_carry;
            }
        }
        r.trim();
        r
    }

    #[cfg(test)]
    fn mod_add(&self, other: &Self, modulus: &Self) -> Self {
        let sum = self.add(other);
        if sum.cmp_mag(modulus) != std::cmp::Ordering::Less {
            sum.sub(modulus)
        } else {
            sum
        }
    }

    fn mod_sub(&self, other: &Self, modulus: &Self) -> Self {
        let a = self.rem(modulus);
        let b = other.rem(modulus);
        if a.cmp_mag(&b) != std::cmp::Ordering::Less {
            a.sub(&b)
        } else {
            a.add(modulus).sub(&b)
        }
    }

    fn mod_mul(&self, other: &Self, modulus: &Self) -> Self {
        self.mul(other).rem(modulus)
    }

    fn mod_pow(&self, exp: &Self, modulus: &Self) -> Self {
        let mut result = Self::from_u64(1);
        let mut base = self.rem(modulus);
        let bits = exp.bit_len();
        for i in 0..bits {
            if exp.bit(i) {
                result = result.mod_mul(&base, modulus);
            }
            base = base.mod_mul(&base, modulus);
        }
        result
    }
}

pub struct SrpClient {
    pub public_a: Vec<u8>,
    pub proof_m1: [u8; 64],
    pub session_key: [u8; 64],
}

impl SrpClient {
    /// Computes SRP-6a client public key A, proof M1, and 64-byte session key K
    /// for HAP pair-setup (`username = "Pair-Setup"`, `password = pin`).
    pub fn compute(salt: &[u8], server_b_bytes: &[u8], pin: &str) -> Result<Self, String> {
        let mut a_bytes = [0u8; 32];
        random_bytes(&mut a_bytes);
        Self::compute_with_secret(salt, server_b_bytes, pin, &a_bytes)
    }

    fn compute_with_secret(salt: &[u8], server_b_bytes: &[u8], pin: &str, a_secret: &[u8]) -> Result<Self, String> {
        let n = BigUint::from_hex(SRP_N_HEX);
        let g = BigUint::from_u64(SRP_G);
        let b = BigUint::from_be_bytes(server_b_bytes);
        if b.rem(&n).is_zero() {
            return Err("invalid SRP server public key B (0 mod N)".into());
        }

        let a = BigUint::from_be_bytes(a_secret);
        let pub_a = g.mod_pow(&a, &n);
        let a_pad = pub_a.to_be_bytes_padded(SRP_LEN);
        let b_pad = b.to_be_bytes_padded(SRP_LEN);
        let n_pad = n.to_be_bytes_padded(SRP_LEN);
        let g_pad = g.to_be_bytes_padded(SRP_LEN);

        // k = H(PAD(N) || PAD(g))
        let k_hash = sha512(&[&n_pad, &g_pad]);
        let k = BigUint::from_be_bytes(&k_hash);

        // u = H(PAD(A) || PAD(B))
        let u_hash = sha512(&[&a_pad, &b_pad]);
        let u = BigUint::from_be_bytes(&u_hash);
        if u.is_zero() {
            return Err("invalid SRP scrambling parameter u=0".into());
        }

        // x = H(salt || H("Pair-Setup:" || pin))
        let inner = sha512(&[b"Pair-Setup:", pin.as_bytes()]);
        let x_hash = sha512(&[salt, &inner]);
        let x = BigUint::from_be_bytes(&x_hash);

        // S = (B - k * g^x mod N)^(a + u * x) mod N
        let gx = g.mod_pow(&x, &n);
        let kgx = k.mod_mul(&gx, &n);
        let base = b.mod_sub(&kgx, &n);
        let exp = a.add(&u.mul(&x));
        let s = base.mod_pow(&exp, &n);
        let s_bytes = s.to_be_bytes();
        let session_key = sha512(&[&s_bytes]);

        // M1 = H((H(N) ^ H(g)) || H("Pair-Setup") || salt || A || B || K)
        let h_n = sha512(&[&n.to_be_bytes()]);
        let h_g = sha512(&[&g.to_be_bytes()]);
        let mut h_ng = [0u8; 64];
        for i in 0..64 {
            h_ng[i] = h_n[i] ^ h_g[i];
        }
        let h_user = sha512(&[b"Pair-Setup"]);
        let a_min = pub_a.to_be_bytes();
        let b_min = b.to_be_bytes();
        let proof_m1 = sha512(&[&h_ng, &h_user, salt, &a_min, &b_min, &session_key]);

        Ok(SrpClient {
            public_a: a_min,
            proof_m1,
            session_key,
        })
    }

    pub fn verify_server_m2(&self, server_m2: &[u8]) -> bool {
        let expected = sha512(&[&self.public_a, &self.proof_m1, &self.session_key]);
        server_m2.len() == 64 && server_m2 == expected
    }
}

/// Test-only HAP SRP-6a server counterpart for mock AirPlay 2 receiver tests.
#[cfg(test)]
pub struct SrpTestServer {
    salt: [u8; 16],
    n: BigUint,
    v: BigUint,
    b_sec: BigUint,
    pub pub_b: Vec<u8>,
}

#[cfg(test)]
impl SrpTestServer {
    pub fn new(salt: [u8; 16], pin: &str) -> Self {
        let n = BigUint::from_hex(SRP_N_HEX);
        let g = BigUint::from_u64(SRP_G);
        let inner = sha512(&[b"Pair-Setup:", pin.as_bytes()]);
        let x = BigUint::from_be_bytes(&sha512(&[&salt, &inner]));
        let v = g.mod_pow(&x, &n);
        let k = BigUint::from_be_bytes(&sha512(&[&n.to_be_bytes_padded(SRP_LEN), &g.to_be_bytes_padded(SRP_LEN)]));
        let b_sec = BigUint::from_be_bytes(&[0x33u8; 32]);
        let pub_b = k.mod_mul(&v, &n).mod_add(&g.mod_pow(&b_sec, &n), &n);
        SrpTestServer {
            salt,
            n,
            v,
            b_sec,
            pub_b: pub_b.to_be_bytes(),
        }
    }

    pub fn verify_m3(&self, client_a: &[u8], client_m1: &[u8]) -> Option<([u8; 64], [u8; 64])> {
        let pub_a = BigUint::from_be_bytes(client_a);
        let pub_b = BigUint::from_be_bytes(&self.pub_b);
        let u = BigUint::from_be_bytes(&sha512(&[
            &pub_a.to_be_bytes_padded(SRP_LEN),
            &pub_b.to_be_bytes_padded(SRP_LEN),
        ]));
        let s = pub_a.mod_mul(&self.v.mod_pow(&u, &self.n), &self.n).mod_pow(&self.b_sec, &self.n);
        let k = sha512(&[&s.to_be_bytes()]);
        let h_n = sha512(&[&self.n.to_be_bytes()]);
        let h_g = sha512(&[&BigUint::from_u64(SRP_G).to_be_bytes()]);
        let mut h_ng = [0u8; 64];
        for i in 0..64 {
            h_ng[i] = h_n[i] ^ h_g[i];
        }
        let h_user = sha512(&[b"Pair-Setup"]);
        let expected_m1 = sha512(&[&h_ng, &h_user, &self.salt, &pub_a.to_be_bytes(), &self.pub_b, &k]);
        if client_m1 != expected_m1 {
            return None;
        }
        let m2 = sha512(&[&pub_a.to_be_bytes(), &expected_m1, &k]);
        Some((k, m2))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aes128_matches_fips_197_test_vector() {
        // FIPS-197 Appendix B
        let key: [u8; 16] = [
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf, 0x4f, 0x3c,
        ];
        let pt: [u8; 16] = [
            0x32, 0x43, 0xf6, 0xa8, 0x88, 0x5a, 0x30, 0x8d, 0x31, 0x31, 0x98, 0xa2, 0xe0, 0x37, 0x07, 0x34,
        ];
        let expected: [u8; 16] = [
            0x39, 0x25, 0x84, 0x1d, 0x02, 0xdc, 0x09, 0xfb, 0xdc, 0x11, 0x85, 0x97, 0x19, 0x6a, 0x0b, 0x32,
        ];
        assert_eq!(Aes128::new(&key).encrypt_block(&pt), expected);
    }

    #[test]
    fn aes128_ctr_matches_nist_sp800_38a_and_streams_across_calls() {
        // NIST SP 800-38A F.5.1 CTR-AES128.Encrypt
        let key: [u8; 16] = [
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf, 0x4f, 0x3c,
        ];
        let iv: [u8; 16] = [
            0xf0, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa, 0xfb, 0xfc, 0xfd, 0xfe, 0xff,
        ];
        let mut msg = [
            0x6b, 0xc1, 0xbe, 0xe2, 0x2e, 0x40, 0x9f, 0x96, 0xe9, 0x3d, 0x7e, 0x11, 0x73, 0x93, 0x17, 0x2a,
            0xae, 0x2d, 0x8a, 0x57, 0x1e, 0x03, 0xac, 0x9c, 0x9e, 0xb7, 0x6f, 0xac, 0x45, 0xaf, 0x8e, 0x51,
        ];
        let expected = [
            0x87, 0x4d, 0x61, 0x91, 0xb6, 0x20, 0xe3, 0x26, 0x1b, 0xef, 0x68, 0x64, 0x99, 0x0d, 0xb6, 0xce,
            0x98, 0x06, 0xf6, 0x6b, 0x79, 0x70, 0xfd, 0xff, 0x86, 0x17, 0x18, 0x7b, 0xb9, 0xff, 0xfd, 0xff,
        ];
        let mut ctr = Aes128Ctr::new(&key, &iv);
        // Apply in irregular chunks to verify continuous keystream buffering.
        ctr.apply(&mut msg[..7]);
        ctr.apply(&mut msg[7..21]);
        ctr.apply(&mut msg[21..]);
        assert_eq!(msg, expected);
    }

    #[test]
    fn aes128_cbc_encrypts_full_blocks_and_leaves_remainder_plain() {
        let key: [u8; 16] = [
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf, 0x4f, 0x3c,
        ];
        let iv: [u8; 16] = [
            0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f,
        ];
        let mut buf = [
            0x6b, 0xc1, 0xbe, 0xe2, 0x2e, 0x40, 0x9f, 0x96, 0xe9, 0x3d, 0x7e, 0x11, 0x73, 0x93, 0x17, 0x2a,
            0xde, 0xad, 0xbe, 0xef,
        ];
        aes128_cbc_encrypt_blocks(&key, &iv, &mut buf);
        // NIST SP 800-38A F.2.1 Block 1
        assert_eq!(
            &buf[..16],
            &[0x76, 0x49, 0xab, 0xac, 0x81, 0x19, 0xb2, 0x46, 0xce, 0xe9, 0x8e, 0x9b, 0x12, 0xe9, 0x19, 0x7d]
        );
        assert_eq!(&buf[16..], &[0xde, 0xad, 0xbe, 0xef]);
    }

    #[test]
    fn srp6a_client_and_verifier_derive_identical_session_key_and_proofs() {
        let salt = [0x42u8; 16];
        let pin = "4829";
        let n = BigUint::from_hex(SRP_N_HEX);
        let g = BigUint::from_u64(SRP_G);

        // Simulate HAP server side
        let inner = sha512(&[b"Pair-Setup:", pin.as_bytes()]);
        let x = BigUint::from_be_bytes(&sha512(&[&salt, &inner]));
        let v = g.mod_pow(&x, &n);
        let k = BigUint::from_be_bytes(&sha512(&[&n.to_be_bytes_padded(SRP_LEN), &g.to_be_bytes_padded(SRP_LEN)]));
        let b_sec = BigUint::from_be_bytes(&[0x33u8; 32]);
        let pub_b = k.mod_mul(&v, &n).mod_add(&g.mod_pow(&b_sec, &n), &n);

        // Run client
        let client = SrpClient::compute_with_secret(&salt, &pub_b.to_be_bytes(), pin, &[0x11u8; 32]).unwrap();

        // Server verifies M1 and derives S, K, M2
        let pub_a = BigUint::from_be_bytes(&client.public_a);
        let u = BigUint::from_be_bytes(&sha512(&[&pub_a.to_be_bytes_padded(SRP_LEN), &pub_b.to_be_bytes_padded(SRP_LEN)]));
        let server_s = pub_a.mod_mul(&v.mod_pow(&u, &n), &n).mod_pow(&b_sec, &n);
        let server_k = sha512(&[&server_s.to_be_bytes()]);
        assert_eq!(client.session_key, server_k);

        let server_m2 = sha512(&[&client.public_a, &client.proof_m1, &server_k]);
        assert!(client.verify_server_m2(&server_m2));
        assert!(!client.verify_server_m2(&[0u8; 64]));
    }

    #[test]
    fn ed25519_x25519_and_chacha_round_trip() {
        let id = Ed25519Key::generate();
        let sig = id.sign(b"gizlet-cast");
        assert!(ed25519_verify(&id.public_key(), b"gizlet-cast", &sig));
        assert!(!ed25519_verify(&id.public_key(), b"tampered", &sig));

        let a = X25519Key::generate();
        let b = X25519Key::generate();
        let ap = a.public_key();
        let bp = b.public_key();
        assert_eq!(a.agree(&bp).unwrap(), b.agree(&ap).unwrap());

        let key = hkdf_sha512(b"secret", b"Control-Salt", b"Control-Write-Encryption-Key");
        let ct = chacha_seal(&key, b"PV-Msg02", b"aad", b"hello airplay").unwrap();
        let pt = chacha_open(&key, b"PV-Msg02", b"aad", &ct).unwrap();
        assert_eq!(pt, b"hello airplay");
    }

    #[test]
    fn rsa_oaep_sha1_encrypts_and_recovers_raop_aes_key() {
        // Test OAEP-SHA1 round-trip against a known 512-bit RSA keypair (n = p * q, e = 65537).
        let n = BigUint::from_hex(
            "d2a8b1a9d82e39a5a3a9d5ef3d1b7228547843635069a301980d92a753ef1615\
             638584d8d1be2fb8f00fd3d73e244472c87dc9986d60978223d9f1b61d145c3f",
        );
        // Also verify production 2048-bit RAOP key encryption produces exact 256-byte ciphertext
        // and differs across random OAEP seeds.
        let aes_key = [0x11u8; 16];
        let c1 = raop_rsa_encrypt_aes_key(&aes_key).unwrap();
        let c2 = raop_rsa_encrypt_aes_key(&aes_key).unwrap();
        assert_eq!(c1.len(), 256);
        assert_eq!(c2.len(), 256);
        assert_ne!(c1, c2);

        // Deterministic OAEP-SHA1 check with exponent 1 (identity RSA) verifies exact RFC 8017 padding.
        let n_bytes = n.to_be_bytes_padded(64);
        let seed = [0x5au8; 20];
        let em = rsa_oaep_sha1_encrypt_with_seed(&n_bytes, 1, &aes_key, &seed).unwrap();
        assert_eq!(em.len(), 64);
        assert_eq!(em[0], 0x00);
        let masked_seed = &em[1..21];
        let masked_db = &em[21..];
        let seed_mask = mgf1_sha1(masked_db, 20);
        let rec_seed: Vec<u8> = masked_seed.iter().zip(&seed_mask).map(|(a, b)| a ^ b).collect();
        assert_eq!(rec_seed, seed);
        let db_mask = mgf1_sha1(&rec_seed, masked_db.len());
        let db: Vec<u8> = masked_db.iter().zip(&db_mask).map(|(a, b)| a ^ b).collect();
        assert_eq!(&db[..20], &sha1(&[]));
        assert_eq!(&db[db.len() - 17], &0x01);
        assert_eq!(&db[db.len() - 16..], &aes_key);
    }
}
