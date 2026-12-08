//! Clean-room HAP TLV8 encoder and decoder (RFC-style Type-Length-Value with
//! 1-byte type, 1-byte length, and automatic fragmentation for payloads > 255 B).

use std::collections::BTreeMap;

pub const METHOD: u8 = 0x00;
pub const IDENTIFIER: u8 = 0x01;
pub const SALT: u8 = 0x02;
pub const PUBLIC_KEY: u8 = 0x03;
pub const PROOF: u8 = 0x04;
pub const ENCRYPTED_DATA: u8 = 0x05;
pub const STATE: u8 = 0x06;
pub const ERROR: u8 = 0x07;
pub const FLAGS: u8 = 0x13;
pub const SIGNATURE: u8 = 0x0A;

pub fn encode(items: &[(u8, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for &(tag, data) in items {
        if data.is_empty() {
            out.push(tag);
            out.push(0);
            continue;
        }
        for chunk in data.chunks(255) {
            out.push(tag);
            out.push(chunk.len() as u8);
            out.extend_from_slice(chunk);
        }
    }
    out
}

pub fn decode(mut bytes: &[u8]) -> Result<BTreeMap<u8, Vec<u8>>, String> {
    let mut map: BTreeMap<u8, Vec<u8>> = BTreeMap::new();
    while !bytes.is_empty() {
        if bytes.len() < 2 {
            return Err("truncated TLV8 header".into());
        }
        let tag = bytes[0];
        let len = bytes[1] as usize;
        if bytes.len() < 2 + len {
            return Err("truncated TLV8 value".into());
        }
        let val = &bytes[2..2 + len];
        map.entry(tag).or_default().extend_from_slice(val);
        bytes = &bytes[2 + len..];
    }
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fragments_and_reassembles_large_values() {
        let big = vec![0xAB; 384];
        let enc = encode(&[(STATE, &[1]), (PUBLIC_KEY, &big), (FLAGS, &[0x10, 0, 0, 0])]);
        let dec = decode(&enc).unwrap();
        assert_eq!(dec.get(&STATE).unwrap(), &[1]);
        assert_eq!(dec.get(&PUBLIC_KEY).unwrap(), &big);
        assert_eq!(dec.get(&FLAGS).unwrap(), &[0x10, 0, 0, 0]);
    }
}
