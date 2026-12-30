//! Offline IP-to-region lookup backed by the embedded RIR allocation table.
//!
//! The table is built from the five Regional Internet Registries' delegated
//! statistics (AFRINIC, APNIC, ARIN, LACNIC, RIPE NCC) by
//! `devops/scripts/update_rir_geoip.py` and compressed with zlib into
//! `launcher/crates/base/assets/rir-geoip.bin`.

use flate2::read::ZlibDecoder;
use std::io::Read;
use std::net::IpAddr;
use std::sync::OnceLock;

const RIR_GEOIP_ZLIB: &[u8] = include_bytes!("../assets/rir-geoip.bin");
const MAGIC: &[u8; 4] = b"GZIR";
const VERSION: u8 = 1;

struct RirTable {
    snapshot_date: u32,
    countries: Vec<&'static str>,
    v4_start: Vec<u32>,
    v4_end: Vec<u32>,
    v4_cc: Vec<u8>,
    v6_start: Vec<u64>,
    v6_end: Vec<u64>,
    v6_cc: Vec<u8>,
}

static TABLE: OnceLock<RirTable> = OnceLock::new();

fn table() -> &'static RirTable {
    TABLE.get_or_init(|| decode_table(RIR_GEOIP_ZLIB).expect("embedded RIR GeoIP table is valid"))
}

/// Returns the 2-letter lowercase ISO territory code for a public IP address,
/// or `None` when the IP is private, reserved, or unallocated in the RIR table.
pub fn lookup(ip: IpAddr) -> Option<&'static str> {
    let table = table();
    match ip {
        IpAddr::V4(v4) => lookup_v4(table, u32::from(v4)),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                lookup_v4(table, u32::from(v4))
            } else {
                lookup_v6(table, (u128::from(v6) >> 64) as u64)
            }
        }
    }
}

/// Returns the YYYYMMDD snapshot date recorded in the embedded RIR table header.
pub fn snapshot_date() -> u32 {
    table().snapshot_date
}

fn lookup_v4(table: &RirTable, addr: u32) -> Option<&'static str> {
    let idx = table.v4_start.partition_point(|&start| start <= addr);
    if idx == 0 {
        return None;
    }
    let i = idx - 1;
    if addr <= table.v4_end[i] {
        table.countries.get(table.v4_cc[i] as usize).copied()
    } else {
        None
    }
}

fn lookup_v6(table: &RirTable, addr_hi: u64) -> Option<&'static str> {
    let idx = table.v6_start.partition_point(|&start| start <= addr_hi);
    if idx == 0 {
        return None;
    }
    let i = idx - 1;
    if addr_hi <= table.v6_end[i] {
        table.countries.get(table.v6_cc[i] as usize).copied()
    } else {
        None
    }
}

struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn read_bytes(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(len)?;
        let slice = self.bytes.get(self.pos..end)?;
        self.pos = end;
        Some(slice)
    }

    fn read_u8(&mut self) -> Option<u8> {
        Some(self.read_bytes(1)?[0])
    }

    fn read_u16(&mut self) -> Option<u16> {
        let b: [u8; 2] = self.read_bytes(2)?.try_into().ok()?;
        Some(u16::from_le_bytes(b))
    }

    fn read_u32(&mut self) -> Option<u32> {
        let b: [u8; 4] = self.read_bytes(4)?.try_into().ok()?;
        Some(u32::from_le_bytes(b))
    }

    fn read_uvarint_u64(&mut self) -> Option<u64> {
        let mut out = 0u64;
        let mut shift = 0u32;
        loop {
            let byte = self.read_u8()?;
            let low = (byte & 0x7f) as u64;
            if shift >= 64 || (shift == 63 && low > 1) {
                return None;
            }
            out |= low << shift;
            if (byte & 0x80) == 0 {
                return Some(out);
            }
            shift += 7;
        }
    }
}

fn decode_table(compressed: &[u8]) -> Option<RirTable> {
    let mut decoder = ZlibDecoder::new(compressed);
    let mut raw = Vec::new();
    decoder.read_to_end(&mut raw).ok()?;

    let mut cur = Cursor::new(&raw);
    if cur.read_bytes(4)? != MAGIC {
        return None;
    }
    if cur.read_u8()? != VERSION {
        return None;
    }
    let snapshot_date = cur.read_u32()?;
    let cc_count = cur.read_u16()? as usize;
    if cc_count == 0 || cc_count > 255 {
        return None;
    }

    let cc_raw = cur.read_bytes(cc_count * 2)?;
    let mut countries = Vec::with_capacity(cc_count);
    for pair in cc_raw.chunks_exact(2) {
        if !pair.iter().all(|b| b.is_ascii_lowercase()) {
            return None;
        }
        // Leak once inside OnceLock so lookups return `&'static str` with zero allocation.
        let code = std::str::from_utf8(pair).ok()?.to_owned();
        countries.push(Box::leak(code.into_boxed_str()) as &'static str);
    }

    let v4_count = cur.read_u32()? as usize;
    let v6_count = cur.read_u32()? as usize;

    let mut v4_start = Vec::with_capacity(v4_count);
    let mut v4_end = Vec::with_capacity(v4_count);
    let mut v4_cc = Vec::with_capacity(v4_count);
    let mut prev4: u64 = 0;
    for _ in 0..v4_count {
        let gap = cur.read_uvarint_u64()?;
        let span = cur.read_uvarint_u64()?;
        let cc = cur.read_u8()?;
        if (cc as usize) >= cc_count {
            return None;
        }
        let start = prev4.checked_add(gap)?;
        let end = start.checked_add(span)?;
        if end > u32::MAX as u64 {
            return None;
        }
        v4_start.push(start as u32);
        v4_end.push(end as u32);
        v4_cc.push(cc);
        prev4 = end.checked_add(1)?;
    }

    let mut v6_start = Vec::with_capacity(v6_count);
    let mut v6_end = Vec::with_capacity(v6_count);
    let mut v6_cc = Vec::with_capacity(v6_count);
    let mut prev6: u128 = 0;
    for _ in 0..v6_count {
        let gap = cur.read_uvarint_u64()? as u128;
        let span = cur.read_uvarint_u64()? as u128;
        let cc = cur.read_u8()?;
        if (cc as usize) >= cc_count {
            return None;
        }
        let start = prev6.checked_add(gap)?;
        let end = start.checked_add(span)?;
        if end > u64::MAX as u128 {
            return None;
        }
        v6_start.push(start as u64);
        v6_end.push(end as u64);
        v6_cc.push(cc);
        prev6 = end.checked_add(1)?;
    }

    if cur.pos != raw.len() {
        return None;
    }

    Some(RirTable {
        snapshot_date,
        countries,
        v4_start,
        v4_end,
        v4_cc,
        v6_start,
        v6_end,
        v6_cc,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn embedded_rir_table_is_valid_sorted_and_matches_known_regions() {
        let t = table();
        assert!(t.snapshot_date >= 20260101, "snapshot_date={}", t.snapshot_date);
        assert!(t.v4_start.len() > 50_000, "unexpectedly small v4 table: {}", t.v4_start.len());
        assert!(t.v6_start.len() > 10_000, "unexpectedly small v6 table: {}", t.v6_start.len());

        // Strict non-overlapping ascending order.
        for i in 0..t.v4_start.len() {
            assert!(t.v4_start[i] <= t.v4_end[i]);
            if i > 0 {
                assert!(t.v4_end[i - 1] < t.v4_start[i]);
            }
        }
        for i in 0..t.v6_start.len() {
            assert!(t.v6_start[i] <= t.v6_end[i]);
            if i > 0 {
                assert!(t.v6_end[i - 1] < t.v6_start[i]);
            }
        }

        // Every country code must be known to territories.tsv.
        let known: HashSet<_> = crate::sites::regions().map(|(c, _, _)| c.to_ascii_lowercase()).collect();
        for &code in &t.countries {
            assert!(known.contains(code), "RIR table code {code} missing from territories.tsv");
        }

        // Well-known RIR-allocated IPv4 and IPv6 addresses.
        for (ip, expected) in [
            ("114.114.114.114", Some("cn")),
            ("223.5.5.5", Some("cn")),
            ("2400:3200::1", Some("cn")),
            ("202.12.27.33", Some("jp")),
            ("1.0.16.1", Some("jp")),
            ("1.34.0.1", Some("tw")),
            ("168.95.1.1", Some("tw")),
            ("202.45.84.58", Some("hk")),
            ("8.8.8.8", Some("us")),
            ("2001:4860:4860::8888", Some("us")),
            ("193.99.144.80", Some("de")),
            ("::ffff:114.114.114.114", Some("cn")),
            ("127.0.0.1", None),
            ("10.0.0.1", None),
            ("172.16.0.1", None),
            ("192.168.1.1", None),
            ("192.0.2.1", None),
            ("::1", None),
            ("fe80::1", None),
        ] {
            let addr: IpAddr = ip.parse().unwrap();
            assert_eq!(lookup(addr), expected, "ip={ip}");
        }
    }

    #[test]
    fn decoder_rejects_corrupt_data() {
        assert!(decode_table(b"").is_none());
        assert!(decode_table(b"not-zlib").is_none());
    }
}
