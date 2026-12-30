//! Clean-room Apple Binary Property List (`bplist00`) encoder and decoder
//! supporting the subset used by AirPlay `/info`, `SETUP`, `POST /feedback`
//! and RTSP responses.

use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Bool(bool),
    Int(i64),
    UInt(u64),
    Real(f64),
    Data(Vec<u8>),
    String(String),
    Array(Vec<Value>),
    Dict(BTreeMap<String, Value>),
}

impl Value {
    pub fn as_dict(&self) -> Option<&BTreeMap<String, Value>> {
        match self {
            Value::Dict(m) => Some(m),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Value::Data(d) => Some(d),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Value::UInt(v) => Some(*v),
            Value::Int(v) if *v >= 0 => Some(*v as u64),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Value::Array(a) => Some(a),
            _ => None,
        }
    }
}

pub fn dict(entries: impl IntoIterator<Item = (&'static str, Value)>) -> Value {
    let mut map = BTreeMap::new();
    for (k, v) in entries {
        map.insert(k.to_string(), v);
    }
    Value::Dict(map)
}

/// Encodes `root` into an Apple `bplist00` binary property list.
pub fn encode(root: &Value) -> Vec<u8> {
    let mut objects: Vec<FlatObj> = Vec::new();
    let root_idx = flatten(root, &mut objects);
    let obj_count = objects.len();
    let ref_size: usize = if obj_count <= 0xff { 1 } else if obj_count <= 0xffff { 2 } else { 4 };

    let mut out = Vec::with_capacity(256);
    out.extend_from_slice(b"bplist00");
    let mut offsets = Vec::with_capacity(obj_count);

    for obj in &objects {
        offsets.push(out.len() as u64);
        match obj {
            FlatObj::Bool(false) => out.push(0x08),
            FlatObj::Bool(true) => out.push(0x09),
            FlatObj::Int(v) => encode_int(&mut out, *v),
            FlatObj::UInt(v) => encode_uint(&mut out, *v),
            FlatObj::Real(v) => {
                out.push(0x23);
                out.extend_from_slice(&v.to_bits().to_be_bytes());
            }
            FlatObj::Data(bytes) => {
                write_tag_len(&mut out, 0x40, bytes.len());
                out.extend_from_slice(bytes);
            }
            FlatObj::String(s) => {
                if s.is_ascii() {
                    write_tag_len(&mut out, 0x50, s.len());
                    out.extend_from_slice(s.as_bytes());
                } else {
                    let utf16: Vec<u16> = s.encode_utf16().collect();
                    write_tag_len(&mut out, 0x60, utf16.len());
                    for unit in utf16 {
                        out.extend_from_slice(&unit.to_be_bytes());
                    }
                }
            }
            FlatObj::Array(refs) => {
                write_tag_len(&mut out, 0xA0, refs.len());
                for &r in refs {
                    write_ref(&mut out, r, ref_size);
                }
            }
            FlatObj::Dict(keys, vals) => {
                write_tag_len(&mut out, 0xD0, keys.len());
                for &k in keys {
                    write_ref(&mut out, k, ref_size);
                }
                for &v in vals {
                    write_ref(&mut out, v, ref_size);
                }
            }
        }
    }

    let offset_table_offset = out.len() as u64;
    let offset_size: usize = if offset_table_offset <= 0xff {
        1
    } else if offset_table_offset <= 0xffff {
        2
    } else if offset_table_offset <= 0xffff_ffff {
        4
    } else {
        8
    };
    for off in offsets {
        write_be_sized(&mut out, off, offset_size);
    }

    // 32-byte trailer: 6 unused, offset_size, ref_size, num_objects, top_object, offset_table_offset.
    out.extend_from_slice(&[0u8; 6]);
    out.push(offset_size as u8);
    out.push(ref_size as u8);
    out.extend_from_slice(&(obj_count as u64).to_be_bytes());
    out.extend_from_slice(&(root_idx as u64).to_be_bytes());
    out.extend_from_slice(&offset_table_offset.to_be_bytes());
    out
}

enum FlatObj {
    Bool(bool),
    Int(i64),
    UInt(u64),
    Real(f64),
    Data(Vec<u8>),
    String(String),
    Array(Vec<usize>),
    Dict(Vec<usize>, Vec<usize>),
}

fn flatten(value: &Value, out: &mut Vec<FlatObj>) -> usize {
    let idx = out.len();
    match value {
        Value::Bool(b) => out.push(FlatObj::Bool(*b)),
        Value::Int(v) => out.push(FlatObj::Int(*v)),
        Value::UInt(v) => out.push(FlatObj::UInt(*v)),
        Value::Real(v) => out.push(FlatObj::Real(*v)),
        Value::Data(b) => out.push(FlatObj::Data(b.clone())),
        Value::String(s) => out.push(FlatObj::String(s.clone())),
        Value::Array(items) => {
            out.push(FlatObj::Array(Vec::new()));
            let refs = items.iter().map(|it| flatten(it, out)).collect();
            out[idx] = FlatObj::Array(refs);
        }
        Value::Dict(map) => {
            out.push(FlatObj::Dict(Vec::new(), Vec::new()));
            let mut keys = Vec::with_capacity(map.len());
            let mut vals = Vec::with_capacity(map.len());
            for (k, v) in map {
                keys.push(flatten(&Value::String(k.clone()), out));
                vals.push(flatten(v, out));
            }
            out[idx] = FlatObj::Dict(keys, vals);
        }
    }
    idx
}

fn encode_int(out: &mut Vec<u8>, v: i64) {
    if v < 0 {
        // Negative integers in bplist00 are always 8-byte signed two's complement.
        out.push(0x13);
        out.extend_from_slice(&v.to_be_bytes());
    } else {
        encode_uint(out, v as u64);
    }
}

fn encode_uint(out: &mut Vec<u8>, v: u64) {
    if v <= 0xff {
        out.push(0x10);
        out.push(v as u8);
    } else if v <= 0xffff {
        out.push(0x11);
        out.extend_from_slice(&(v as u16).to_be_bytes());
    } else if v <= 0xffff_ffff {
        out.push(0x12);
        out.extend_from_slice(&(v as u32).to_be_bytes());
    } else {
        out.push(0x13);
        out.extend_from_slice(&v.to_be_bytes());
    }
}

fn write_tag_len(out: &mut Vec<u8>, high_nibble: u8, len: usize) {
    if len < 0x0f {
        out.push(high_nibble | (len as u8));
    } else {
        out.push(high_nibble | 0x0f);
        encode_uint(out, len as u64);
    }
}

fn write_ref(out: &mut Vec<u8>, r: usize, size: usize) {
    write_be_sized(out, r as u64, size);
}

fn write_be_sized(out: &mut Vec<u8>, val: u64, size: usize) {
    let bytes = val.to_be_bytes();
    out.extend_from_slice(&bytes[8 - size..]);
}

/// Decodes a `bplist00` binary property list.
pub fn decode(data: &[u8]) -> Result<Value, String> {
    if data.len() < 40 || &data[..8] != b"bplist00" {
        return Err("not a bplist00 payload".into());
    }
    let trailer = &data[data.len() - 32..];
    let offset_size = trailer[6] as usize;
    let ref_size = trailer[7] as usize;
    if !matches!(offset_size, 1 | 2 | 4 | 8) || !matches!(ref_size, 1 | 2 | 4 | 8) {
        return Err("invalid bplist00 trailer sizes".into());
    }
    let num_objects = u64::from_be_bytes(trailer[8..16].try_into().unwrap()) as usize;
    let top_object = u64::from_be_bytes(trailer[16..24].try_into().unwrap()) as usize;
    let offset_table = u64::from_be_bytes(trailer[24..32].try_into().unwrap()) as usize;

    let table_bytes = num_objects.checked_mul(offset_size).ok_or("bplist00 offset table overflow")?;
    let table_end = offset_table.checked_add(table_bytes).ok_or("bplist00 offset table overflow")?;
    if table_end > data.len() - 32 || top_object >= num_objects {
        return Err("bplist00 offset table out of range".into());
    }
    if num_objects > MAX_DECODED_NODES {
        return Err("bplist exceeds maximum object count".into());
    }

    let mut offsets = Vec::with_capacity(num_objects);
    for i in 0..num_objects {
        let start = offset_table + i * offset_size;
        offsets.push(read_be_sized(&data[start..start + offset_size]) as usize);
    }

    let mut budget = DecodeBudget::new();
    decode_object(data, &offsets, ref_size, top_object, 0, &mut budget)
}

fn read_be_sized(bytes: &[u8]) -> u64 {
    let mut v = 0u64;
    for &b in bytes {
        v = (v << 8) | u64::from(b);
    }
    v
}

fn read_len(data: &[u8], pos: usize, low: u8) -> Result<(usize, usize), String> {
    if low != 0x0f {
        return Ok((low as usize, pos));
    }
    let marker = *data.get(pos).ok_or("truncated bplist length")?;
    if marker & 0xf0 != 0x10 {
        return Err("expected integer length in bplist".into());
    }
    let byte_len = 1usize << (marker & 0x0f);
    let start = pos + 1;
    let end = start.checked_add(byte_len).ok_or("length overflow")?;
    let slice = data.get(start..end).ok_or("truncated bplist int length")?;
    if slice.len() > 8 {
        return Err("oversized bplist length".into());
    }
    Ok((read_be_sized(slice) as usize, end))
}

const MAX_DECODED_NODES: usize = 16_384;
const MAX_DECODED_BYTES: usize = 4 * 1024 * 1024;

struct DecodeBudget {
    nodes_left: usize,
    bytes_left: usize,
}

impl DecodeBudget {
    fn new() -> Self {
        DecodeBudget {
            nodes_left: MAX_DECODED_NODES,
            bytes_left: MAX_DECODED_BYTES,
        }
    }

    fn take_node(&mut self) -> Result<(), String> {
        if self.nodes_left == 0 {
            return Err("bplist exceeds maximum decoded node budget".into());
        }
        self.nodes_left -= 1;
        Ok(())
    }

    fn take_bytes(&mut self, n: usize) -> Result<(), String> {
        if n > self.bytes_left {
            return Err("bplist exceeds maximum decoded byte budget".into());
        }
        self.bytes_left -= n;
        Ok(())
    }
}

fn decode_object(
    data: &[u8],
    offsets: &[usize],
    ref_size: usize,
    idx: usize,
    depth: usize,
    budget: &mut DecodeBudget,
) -> Result<Value, String> {
    if depth > 64 {
        return Err("bplist nesting too deep".into());
    }
    budget.take_node()?;
    let off = *offsets.get(idx).ok_or("bplist object ref out of range")?;
    let marker = *data.get(off).ok_or("bplist object offset out of range")?;
    let high = marker & 0xf0;
    let low = marker & 0x0f;
    let pos = off + 1;

    match high {
        0x00 => match low {
            0x08 => Ok(Value::Bool(false)),
            0x09 => Ok(Value::Bool(true)),
            _ => Ok(Value::Bool(false)),
        },
        0x10 => {
            let byte_len = 1usize << low;
            let slice = data.get(pos..pos + byte_len).ok_or("truncated bplist int")?;
            match byte_len {
                1 | 2 | 4 => Ok(Value::UInt(read_be_sized(slice))),
                8 => {
                    let raw = u64::from_be_bytes(slice.try_into().unwrap());
                    if raw <= i64::MAX as u64 {
                        Ok(Value::UInt(raw))
                    } else {
                        Ok(Value::Int(raw as i64))
                    }
                }
                16 => {
                    // 128-bit integer: take low 64 bits if high 64 bits are zero.
                    let hi = u64::from_be_bytes(slice[..8].try_into().unwrap());
                    let lo = u64::from_be_bytes(slice[8..16].try_into().unwrap());
                    if hi == 0 { Ok(Value::UInt(lo)) } else { Ok(Value::Int(lo as i64)) }
                }
                _ => Err("unsupported bplist int size".into()),
            }
        }
        0x20 => {
            let byte_len = 1usize << low;
            let slice = data.get(pos..pos + byte_len).ok_or("truncated bplist real")?;
            match byte_len {
                4 => Ok(Value::Real(f32::from_bits(u32::from_be_bytes(slice.try_into().unwrap())) as f64)),
                8 => Ok(Value::Real(f64::from_bits(u64::from_be_bytes(slice.try_into().unwrap())))),
                _ => Err("unsupported bplist real size".into()),
            }
        }
        0x30 => {
            // Date: 8-byte f64 seconds since 2001-01-01.
            let slice = data.get(pos..pos + 8).ok_or("truncated bplist date")?;
            Ok(Value::Real(f64::from_bits(u64::from_be_bytes(slice.try_into().unwrap()))))
        }
        0x40 => {
            let (len, start) = read_len(data, pos, low)?;
            budget.take_bytes(len)?;
            let slice = data.get(start..start.checked_add(len).ok_or("data len overflow")?).ok_or("truncated bplist data")?;
            Ok(Value::Data(slice.to_vec()))
        }
        0x50 => {
            let (len, start) = read_len(data, pos, low)?;
            budget.take_bytes(len)?;
            let slice = data.get(start..start.checked_add(len).ok_or("string len overflow")?).ok_or("truncated bplist ascii string")?;
            Ok(Value::String(String::from_utf8_lossy(slice).into_owned()))
        }
        0x60 => {
            let (units, start) = read_len(data, pos, low)?;
            let byte_len = units.checked_mul(2).ok_or("utf16 length overflow")?;
            budget.take_bytes(byte_len)?;
            let slice = data.get(start..start.checked_add(byte_len).ok_or("utf16 end overflow")?).ok_or("truncated bplist utf16 string")?;
            let code_units: Vec<u16> = slice.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
            Ok(Value::String(String::from_utf16_lossy(&code_units)))
        }
        0x80 => {
            let byte_len = (low as usize) + 1;
            let slice = data.get(pos..pos + byte_len).ok_or("truncated bplist uid")?;
            Ok(Value::UInt(read_be_sized(slice)))
        }
        0xA0 | 0xC0 => {
            let (count, start) = read_len(data, pos, low)?;
            let mut items = Vec::with_capacity(count.min(1024));
            for i in 0..count {
                let r_off = start.checked_add(i.checked_mul(ref_size).ok_or("array ref overflow")?).ok_or("array ref overflow")?;
                let r_slice = data.get(r_off..r_off + ref_size).ok_or("truncated bplist array ref")?;
                let child = read_be_sized(r_slice) as usize;
                items.push(decode_object(data, offsets, ref_size, child, depth + 1, budget)?);
            }
            Ok(Value::Array(items))
        }
        0xD0 => {
            let (count, start) = read_len(data, pos, low)?;
            let keys_bytes = count.checked_mul(ref_size).ok_or("dict keys overflow")?;
            let vals_start = start.checked_add(keys_bytes).ok_or("dict vals overflow")?;
            let mut map = BTreeMap::new();
            for i in 0..count {
                let off_delta = i.checked_mul(ref_size).ok_or("dict ref overflow")?;
                let k_off = start.checked_add(off_delta).ok_or("dict key ref overflow")?;
                let v_off = vals_start.checked_add(off_delta).ok_or("dict val ref overflow")?;
                let k_slice = data.get(k_off..k_off + ref_size).ok_or("truncated bplist dict key ref")?;
                let v_slice = data.get(v_off..v_off + ref_size).ok_or("truncated bplist dict val ref")?;
                let k_val = decode_object(data, offsets, ref_size, read_be_sized(k_slice) as usize, depth + 1, budget)?;
                let v_val = decode_object(data, offsets, ref_size, read_be_sized(v_slice) as usize, depth + 1, budget)?;
                if let Value::String(k) = k_val {
                    map.insert(k, v_val);
                }
            }
            Ok(Value::Dict(map))
        }
        _ => Err(format!("unsupported bplist marker 0x{marker:02x}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_airplay_setup_plist() {
        let setup = dict([
            ("deviceID", Value::String("AA:BB:CC:DD:EE:FF".into())),
            ("name", Value::String("质子掌机".into())),
            ("ekey", Value::Data(vec![0x42; 72])),
            ("eiv", Value::Data(vec![0x11; 16])),
            ("timingPort", Value::UInt(51234)),
            ("isScreen", Value::Bool(true)),
            ("negative", Value::Int(-42)),
            (
                "streams",
                Value::Array(vec![dict([
                    ("type", Value::UInt(110)),
                    ("streamConnectionID", Value::UInt(12345678901234)),
                ])]),
            ),
        ]);
        let encoded = encode(&setup);
        assert_eq!(&encoded[..8], b"bplist00");
        let decoded = decode(&encoded).unwrap();
        assert_eq!(decoded, setup);
    }

    #[test]
    fn handles_large_object_count_and_long_arrays() {
        let mut items = Vec::new();
        for i in 0..300u64 {
            items.push(Value::UInt(i * 1000));
        }
        let val = dict([("items", Value::Array(items)), ("payload", Value::Data(vec![7u8; 500]))]);
        let encoded = encode(&val);
        let decoded = decode(&encoded).unwrap();
        assert_eq!(decoded, val);
    }

    #[test]
    fn rejects_dag_reference_amplification_bomb() {
        // Construct a 31-object bplist where obj[i] = [obj[i+1], obj[i+1]] for i in 0..30,
        // and obj[30] = true: only ~162 bytes on the wire, but 2^31 - 1 expanded nodes!
        let mut out = b"bplist00".to_vec();
        let mut offsets = Vec::new();
        for i in 0..30u8 {
            offsets.push(out.len() as u8);
            out.push(0xA2); // Array of 2 items
            out.push(i + 1);
            out.push(i + 1);
        }
        offsets.push(out.len() as u8);
        out.push(0x09); // Bool(true)
        let offset_table_start = out.len() as u64;
        out.extend_from_slice(&offsets);
        // 32-byte trailer: 6 unused, off_size=1, ref_size=1, num_objs=31, top_obj=0, off_table_start
        out.extend_from_slice(&[0u8; 6]);
        out.push(1);
        out.push(1);
        out.extend_from_slice(&(offsets.len() as u64).to_be_bytes());
        out.extend_from_slice(&0u64.to_be_bytes());
        out.extend_from_slice(&offset_table_start.to_be_bytes());

        assert!(out.len() < 200);
        let err = decode(&out).expect_err("amplification DAG bomb must be rejected");
        assert!(err.contains("budget"), "unexpected error: {err}");
    }
}
