//! IPP messages (RFC 8010): what the print service needs to talk to CUPS on
//! the device and to printers on the network.

use std::fmt;

pub const OP_PRINT_JOB: u16 = 0x0002;
pub const OP_CANCEL_JOB: u16 = 0x0008;
pub const OP_GET_JOB_ATTRIBUTES: u16 = 0x0009;
pub const OP_GET_JOBS: u16 = 0x000A;
pub const OP_GET_PRINTER_ATTRIBUTES: u16 = 0x000B;
pub const OP_CUPS_GET_PRINTERS: u16 = 0x4002;

pub const GROUP_OPERATION: u8 = 0x01;
pub const GROUP_JOB: u8 = 0x02;
const GROUP_END: u8 = 0x03;
pub const GROUP_PRINTER: u8 = 0x04;

pub const TAG_INTEGER: u8 = 0x21;
pub const TAG_BOOLEAN: u8 = 0x22;
pub const TAG_ENUM: u8 = 0x23;
const TAG_OCTETS: u8 = 0x30;
const TAG_RESOLUTION: u8 = 0x32;
const TAG_RANGE: u8 = 0x33;
const TAG_BEGIN_COLLECTION: u8 = 0x34;
const TAG_TEXT_WITH_LANGUAGE: u8 = 0x35;
const TAG_NAME_WITH_LANGUAGE: u8 = 0x36;
const TAG_END_COLLECTION: u8 = 0x37;
pub const TAG_TEXT: u8 = 0x41;
pub const TAG_NAME: u8 = 0x42;
pub const TAG_KEYWORD: u8 = 0x44;
pub const TAG_URI: u8 = 0x45;
pub const TAG_CHARSET: u8 = 0x47;
pub const TAG_LANGUAGE: u8 = 0x48;
pub const TAG_MIME: u8 = 0x49;
const TAG_MEMBER_NAME: u8 = 0x4A;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Integer(i32),
    Boolean(bool),
    /// Text, names, keywords, URIs, MIME types and the other string syntaxes.
    Text(String),
    Resolution(i32, i32, u8),
    Range(i32, i32),
    Collection(Vec<Attribute>),
    /// Octet strings, dates and the out-of-band values, kept as they came.
    Other(Vec<u8>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Attribute {
    pub name: String,
    pub tag: u8,
    pub values: Vec<Value>,
}

impl Attribute {
    pub fn new(tag: u8, name: &str, values: Vec<Value>) -> Attribute {
        Attribute { name: name.into(), tag, values }
    }

    pub fn text(&self) -> Option<&str> {
        self.texts().next()
    }

    pub fn texts(&self) -> impl Iterator<Item = &str> {
        self.values.iter().filter_map(|v| match v {
            Value::Text(s) => Some(s.as_str()),
            _ => None,
        })
    }

    pub fn int(&self) -> Option<i32> {
        self.values.iter().find_map(|v| match v {
            Value::Integer(n) => Some(*n),
            _ => None,
        })
    }

    pub fn boolean(&self) -> Option<bool> {
        self.values.iter().find_map(|v| match v {
            Value::Boolean(b) => Some(*b),
            _ => None,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub tag: u8,
    pub attributes: Vec<Attribute>,
}

/// A request or a response: `code` is the operation or the status.
#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub version: (u8, u8),
    pub code: u16,
    pub request_id: u32,
    pub groups: Vec<Group>,
}

#[derive(Debug, PartialEq)]
pub struct Malformed(&'static str);

impl fmt::Display for Malformed {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "malformed IPP message: {}", self.0)
    }
}

impl Message {
    /// A request with the operation attributes every request starts with.
    pub fn request(operation: u16, uri_name: &str, uri: &str) -> Message {
        let mut message = Message { version: (2, 0), code: operation, request_id: 1, groups: Vec::new() };
        message.add(GROUP_OPERATION, TAG_CHARSET, "attributes-charset", vec![Value::Text("utf-8".into())]);
        message.add(GROUP_OPERATION, TAG_LANGUAGE, "attributes-natural-language", vec![Value::Text("en".into())]);
        message.add(GROUP_OPERATION, TAG_URI, uri_name, vec![Value::Text(uri.into())]);
        message
    }

    /// Adds the attribute to the last group with `group`, or to a new one.
    pub fn add(&mut self, group: u8, tag: u8, name: &str, values: Vec<Value>) {
        let attribute = Attribute::new(tag, name, values);
        match self.groups.iter_mut().rev().find(|g| g.tag == group) {
            Some(g) => g.attributes.push(attribute),
            None => self.groups.push(Group { tag: group, attributes: vec![attribute] }),
        }
    }

    pub fn add_text(&mut self, group: u8, tag: u8, name: &str, value: &str) {
        self.add(group, tag, name, vec![Value::Text(value.into())]);
    }

    pub fn add_keywords(&mut self, group: u8, name: &str, values: &[&str]) {
        self.add(group, TAG_KEYWORD, name, values.iter().map(|v| Value::Text((*v).into())).collect());
    }

    pub fn add_int(&mut self, group: u8, tag: u8, name: &str, value: i32) {
        self.add(group, tag, name, vec![Value::Integer(value)]);
    }

    /// Whether the status is one of the successful ones.
    pub fn ok(&self) -> bool {
        self.code < 0x0100
    }

    /// The first attribute called `name` in any group.
    pub fn find(&self, name: &str) -> Option<&Attribute> {
        self.groups.iter().flat_map(|g| &g.attributes).find(|a| a.name == name)
    }

    /// The groups with `tag`, one for each printer or job in a list.
    pub fn each(&self, tag: u8) -> impl Iterator<Item = &Group> {
        self.groups.iter().filter(move |g| g.tag == tag)
    }

    /// The status message, or the status code's name.
    pub fn status_text(&self) -> String {
        if let Some(message) = self.find("status-message").and_then(|a| a.text()) {
            return message.to_string();
        }
        match self.code {
            0x0400 => "bad request".into(),
            0x0401 => "forbidden".into(),
            0x0402 | 0x0403 => "not authorized".into(),
            0x0406 => "not found".into(),
            0x040A => "document format not supported".into(),
            0x0500 => "internal error".into(),
            0x0506 => "not accepting jobs".into(),
            0x0507 => "busy".into(),
            code => format!("IPP status 0x{code:04x}"),
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = vec![self.version.0, self.version.1];
        out.extend_from_slice(&self.code.to_be_bytes());
        out.extend_from_slice(&self.request_id.to_be_bytes());
        for group in &self.groups {
            out.push(group.tag);
            for attribute in &group.attributes {
                encode_attribute(&mut out, &attribute.name, attribute.tag, &attribute.values);
            }
        }
        out.push(GROUP_END);
        out
    }

    /// Reads a message and returns it with the data after it, such as a document.
    pub fn decode(data: &[u8]) -> Result<(Message, &[u8]), Malformed> {
        let mut r = Reader { data, at: 0 };
        let version = (r.u8()?, r.u8()?);
        let code = r.u16()?;
        let request_id = r.u32()?;
        let mut groups: Vec<Group> = Vec::new();
        loop {
            let tag = r.u8()?;
            if tag == GROUP_END {
                break;
            }
            if tag < 0x10 {
                groups.push(Group { tag, attributes: Vec::new() });
                continue;
            }
            let group = groups.last_mut().ok_or(Malformed("value before a group"))?;
            let name = r.string()?;
            let value = r.value(tag)?;
            if name.is_empty() {
                let last = group.attributes.last_mut().ok_or(Malformed("additional value without an attribute"))?;
                last.values.push(value);
            } else {
                group.attributes.push(Attribute { name, tag, values: vec![value] });
            }
        }
        Ok((Message { version, code, request_id, groups }, &data[r.at..]))
    }
}

fn encode_attribute(out: &mut Vec<u8>, name: &str, tag: u8, values: &[Value]) {
    for (index, value) in values.iter().enumerate() {
        let tag = match value {
            Value::Collection(_) => TAG_BEGIN_COLLECTION,
            _ => tag,
        };
        out.push(tag);
        let name = if index == 0 { name } else { "" };
        out.extend_from_slice(&(name.len() as u16).to_be_bytes());
        out.extend_from_slice(name.as_bytes());
        let mut bytes = Vec::new();
        match value {
            Value::Integer(n) => bytes.extend_from_slice(&n.to_be_bytes()),
            Value::Boolean(b) => bytes.push(*b as u8),
            Value::Text(s) => bytes.extend_from_slice(s.as_bytes()),
            Value::Resolution(x, y, units) => {
                bytes.extend_from_slice(&x.to_be_bytes());
                bytes.extend_from_slice(&y.to_be_bytes());
                bytes.push(*units);
            }
            Value::Range(low, high) => {
                bytes.extend_from_slice(&low.to_be_bytes());
                bytes.extend_from_slice(&high.to_be_bytes());
            }
            Value::Other(raw) => bytes.extend_from_slice(raw),
            Value::Collection(members) => {
                out.extend_from_slice(&0u16.to_be_bytes());
                for member in members {
                    out.push(TAG_MEMBER_NAME);
                    out.extend_from_slice(&0u16.to_be_bytes());
                    out.extend_from_slice(&(member.name.len() as u16).to_be_bytes());
                    out.extend_from_slice(member.name.as_bytes());
                    let mut values = Vec::new();
                    encode_attribute(&mut values, "", member.tag, &member.values);
                    out.extend_from_slice(&values);
                }
                out.push(TAG_END_COLLECTION);
                out.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
        }
        out.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
        out.extend_from_slice(&bytes);
    }
}

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8], Malformed> {
        let end = self.at.checked_add(n).filter(|&end| end <= self.data.len()).ok_or(Malformed("truncated"))?;
        let bytes = &self.data[self.at..end];
        self.at = end;
        Ok(bytes)
    }

    fn u8(&mut self) -> Result<u8, Malformed> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, Malformed> {
        let b = self.take(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> Result<u32, Malformed> {
        let b = self.take(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn string(&mut self) -> Result<String, Malformed> {
        let len = self.u16()? as usize;
        Ok(String::from_utf8_lossy(self.take(len)?).into_owned())
    }

    fn value(&mut self, tag: u8) -> Result<Value, Malformed> {
        if tag == TAG_BEGIN_COLLECTION {
            let skip = self.u16()? as usize;
            self.take(skip)?;
            return self.collection();
        }
        let len = self.u16()? as usize;
        let raw = self.take(len)?;
        let int = |b: &[u8]| i32::from_be_bytes([b[0], b[1], b[2], b[3]]);
        Ok(match tag {
            TAG_INTEGER | TAG_ENUM if len == 4 => Value::Integer(int(raw)),
            TAG_BOOLEAN if len == 1 => Value::Boolean(raw[0] != 0),
            TAG_RESOLUTION if len == 9 => Value::Resolution(int(raw), int(&raw[4..]), raw[8]),
            TAG_RANGE if len == 8 => Value::Range(int(raw), int(&raw[4..])),
            TAG_TEXT_WITH_LANGUAGE | TAG_NAME_WITH_LANGUAGE if len >= 4 => {
                let lang = u16::from_be_bytes([raw[0], raw[1]]) as usize;
                let rest = raw.get(2 + lang..).ok_or(Malformed("text with language"))?;
                let text = rest.get(2..).ok_or(Malformed("text with language"))?;
                Value::Text(String::from_utf8_lossy(text).into_owned())
            }
            0x40..=0x5F => Value::Text(String::from_utf8_lossy(raw).into_owned()),
            TAG_OCTETS => Value::Other(raw.to_vec()),
            _ => Value::Other(raw.to_vec()),
        })
    }

    fn collection(&mut self) -> Result<Value, Malformed> {
        let mut members: Vec<Attribute> = Vec::new();
        loop {
            let tag = self.u8()?;
            let name_len = self.u16()? as usize;
            self.take(name_len)?;
            match tag {
                TAG_END_COLLECTION => {
                    let skip = self.u16()? as usize;
                    self.take(skip)?;
                    return Ok(Value::Collection(members));
                }
                TAG_MEMBER_NAME => {
                    let name = self.string()?;
                    let tag = self.u8()?;
                    let skip = self.u16()? as usize;
                    self.take(skip)?;
                    let value = self.value(tag)?;
                    members.push(Attribute { name, tag, values: vec![value] });
                }
                _ => {
                    let value = self.value(tag)?;
                    members.last_mut().ok_or(Malformed("collection value without a member"))?.values.push(value);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_survives_a_round_trip_with_its_document() {
        let mut request = Message::request(OP_PRINT_JOB, "printer-uri", "ipp://localhost/printers/Office");
        request.add_text(GROUP_OPERATION, TAG_NAME, "requesting-user-name", "root");
        request.add_text(GROUP_OPERATION, TAG_MIME, "document-format", "application/pdf");
        request.add_int(GROUP_JOB, TAG_INTEGER, "copies", 2);
        request.add_keywords(GROUP_JOB, "sides", &["two-sided-long-edge"]);
        request.add_keywords(GROUP_OPERATION, "requested-attributes", &["job-id", "job-state"]);
        let mut bytes = request.encode();
        bytes.extend_from_slice(b"%PDF-1.4");
        let (decoded, rest) = Message::decode(&bytes).unwrap();
        assert_eq!(rest, b"%PDF-1.4");
        assert_eq!(decoded.code, OP_PRINT_JOB);
        assert_eq!(decoded.find("copies").and_then(|a| a.int()), Some(2));
        assert_eq!(decoded.find("requested-attributes").unwrap().texts().collect::<Vec<_>>(), ["job-id", "job-state"]);
        assert_eq!(decoded.find("printer-uri").and_then(|a| a.text()), Some("ipp://localhost/printers/Office"));
        assert_eq!(decoded.groups.len(), 2);
    }

    #[test]
    fn collections_and_languages_decode() {
        let media_col = Value::Collection(vec![
            Attribute::new(TAG_KEYWORD, "media-source", vec![Value::Text("main".into())]),
            Attribute::new(TAG_BEGIN_COLLECTION, "media-size", vec![Value::Collection(vec![
                Attribute::new(TAG_INTEGER, "x-dimension", vec![Value::Integer(21000)]),
                Attribute::new(TAG_INTEGER, "y-dimension", vec![Value::Integer(29700)]),
            ])]),
        ]);
        let mut response = Message { version: (2, 0), code: 0, request_id: 7, groups: Vec::new() };
        response.add(GROUP_PRINTER, TAG_BEGIN_COLLECTION, "media-col-default", vec![media_col.clone()]);
        response.add(GROUP_PRINTER, TAG_KEYWORD, "printer-state-reasons", vec![Value::Text("media-empty-error".into()), Value::Text("toner-low-warning".into())]);
        let mut bytes = response.encode();
        // printer-info as textWithLanguage, as some printers send it.
        bytes.pop();
        bytes.extend_from_slice(&[TAG_TEXT_WITH_LANGUAGE, 0, 12]);
        bytes.extend_from_slice(b"printer-info");
        bytes.extend_from_slice(&[0, 12, 0, 5]);
        bytes.extend_from_slice(b"zh-CN");
        bytes.extend_from_slice(&[0, 3]);
        bytes.extend_from_slice(b"Lab");
        bytes.push(GROUP_END);
        let (decoded, rest) = Message::decode(&bytes).unwrap();
        assert!(rest.is_empty());
        assert!(decoded.ok());
        assert_eq!(decoded.find("media-col-default").unwrap().values, vec![media_col]);
        assert_eq!(decoded.find("printer-state-reasons").unwrap().texts().collect::<Vec<_>>(), ["media-empty-error", "toner-low-warning"]);
        assert_eq!(decoded.find("printer-info").and_then(|a| a.text()), Some("Lab"));
    }

    #[test]
    fn truncated_messages_are_refused() {
        let bytes = Message::request(OP_GET_JOBS, "printer-uri", "ipp://localhost/").encode();
        for end in 0..bytes.len() {
            assert!(Message::decode(&bytes[..end]).is_err(), "accepted {end} bytes");
        }
    }
}
