//! Minimal pure-Rust D-Bus wire client/dispatcher over a Unix domain socket.
//!
//! Used for BlueZ system-bus operations that need capabilities `bluetoothctl`
//! lacks: `org.bluez.Agent1` (`DisplayOnly` 6-digit passkey prompts) and BlueZ
//! GATT `AcquireNotify` (`SCM_RIGHTS` file descriptor transfer for ATVV audio).

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

pub const DEFAULT_SYSTEM_BUS_SOCKET: &str = "/run/dbus/system_bus_socket";
const PROTOCOL_VERSION: u8 = 1;
const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
/// A call's header flag: the bus must not start the service it is for.
pub const NO_AUTO_START: u8 = 0x2;
const MAX_SIG_DEPTH: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum MsgType {
    MethodCall = 1,
    MethodReturn = 2,
    Error = 3,
    Signal = 4,
}

impl MsgType {
    fn from_u8(v: u8) -> io::Result<Self> {
        match v {
            1 => Ok(Self::MethodCall),
            2 => Ok(Self::MethodReturn),
            3 => Ok(Self::Error),
            4 => Ok(Self::Signal),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unknown D-Bus message type {other}"),
            )),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Byte(u8),
    Bool(bool),
    Int16(i16),
    Uint16(u16),
    Int32(i32),
    Uint32(u32),
    Int64(i64),
    Uint64(u64),
    Double(f64),
    String(String),
    ObjectPath(String),
    Signature(String),
    UnixFd(u32),
    Array(String, Vec<Value>),
    Struct(Vec<Value>),
    DictEntry(Box<Value>, Box<Value>),
    Variant(Box<Value>),
}

impl Value {
    pub fn signature(&self) -> String {
        match self {
            Self::Byte(_) => "y".into(),
            Self::Bool(_) => "b".into(),
            Self::Int16(_) => "n".into(),
            Self::Uint16(_) => "q".into(),
            Self::Int32(_) => "i".into(),
            Self::Uint32(_) => "u".into(),
            Self::Int64(_) => "x".into(),
            Self::Uint64(_) => "t".into(),
            Self::Double(_) => "d".into(),
            Self::String(_) => "s".into(),
            Self::ObjectPath(_) => "o".into(),
            Self::Signature(_) => "g".into(),
            Self::UnixFd(_) => "h".into(),
            Self::Array(elem, _) => format!("a{elem}"),
            Self::Struct(fields) => {
                let mut s = std::string::String::from("(");
                for f in fields {
                    s.push_str(&f.signature());
                }
                s.push(')');
                s
            }
            Self::DictEntry(k, v) => format!("{{{}{}}}", k.signature(), v.signature()),
            Self::Variant(_) => "v".into(),
        }
    }

    pub fn unwrap_variant(&self) -> &Self {
        let mut cur = self;
        while let Self::Variant(inner) = cur {
            cur = inner;
        }
        cur
    }

    pub fn as_str(&self) -> Option<&str> {
        match self.unwrap_variant() {
            Self::String(s) | Self::ObjectPath(s) | Self::Signature(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self.unwrap_variant() {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_u8(&self) -> Option<u8> {
        match self.unwrap_variant() {
            Self::Byte(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_u16(&self) -> Option<u16> {
        match self.unwrap_variant() {
            Self::Uint16(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_u32(&self) -> Option<u32> {
        match self.unwrap_variant() {
            Self::Uint32(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_bytes(&self) -> Option<Vec<u8>> {
        let Self::Array(_, items) = self.unwrap_variant() else {
            return None;
        };
        items.iter().map(Self::as_u8).collect()
    }

    pub fn as_fd_index(&self) -> Option<u32> {
        match self.unwrap_variant() {
            Self::UnixFd(idx) => Some(*idx),
            _ => None,
        }
    }

    pub fn as_dict_entries(&self) -> Option<Vec<(&Value, &Value)>> {
        let Self::Array(_, items) = self.unwrap_variant() else {
            return None;
        };
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            let Self::DictEntry(k, v) = item else {
                return None;
            };
            out.push((k.as_ref(), v.as_ref()));
        }
        Some(out)
    }

    pub fn dict_get(&self, key: &str) -> Option<&Value> {
        self.as_dict_entries()?
            .into_iter()
            .find(|(k, _)| k.as_str() == Some(key))
            .map(|(_, v)| v.unwrap_variant())
    }

    pub fn dict_bytes(entries: Vec<(&str, Value)>) -> Self {
        Self::Array(
            "{sv}".into(),
            entries
                .into_iter()
                .map(|(k, v)| {
                    Self::DictEntry(
                        Box::new(Self::String(k.to_string())),
                        Box::new(Self::Variant(Box::new(v))),
                    )
                })
                .collect(),
        )
    }

    pub fn byte_array(bytes: &[u8]) -> Self {
        Self::Array("y".into(), bytes.iter().copied().map(Self::Byte).collect())
    }
}

#[derive(Debug)]
pub struct Message {
    pub msg_type: MsgType,
    pub flags: u8,
    pub serial: u32,
    pub path: Option<String>,
    pub interface: Option<String>,
    pub member: Option<String>,
    pub error_name: Option<String>,
    pub reply_serial: Option<u32>,
    pub destination: Option<String>,
    pub sender: Option<String>,
    pub body: Vec<Value>,
    pub fds: Vec<OwnedFd>,
}

impl Message {
    pub fn into_result(self) -> io::Result<Self> {
        if self.msg_type == MsgType::Error {
            let name = self.error_name.as_deref().unwrap_or("org.freedesktop.DBus.Error.Failed");
            let detail = self
                .body
                .first()
                .and_then(Value::as_str)
                .unwrap_or("D-Bus call failed");
            return Err(io::Error::other(format!("{name}: {detail}")));
        }
        Ok(self)
    }

    pub fn take_fd(&mut self, index: u32) -> io::Result<OwnedFd> {
        let idx = usize::try_from(index)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "fd index overflow"))?;
        if idx >= self.fds.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("fd index {idx} out of range ({})", self.fds.len()),
            ));
        }
        // Swap with a dummy /dev/null or extract via Vec swap_remove carefully when needed;
        // typically only 1 FD is attached, so remove(idx) when idx == 0 preserves others if unused.
        Ok(self.fds.remove(idx))
    }
}

/// Returns the system bus socket path from `DBUS_SYSTEM_BUS_ADDRESS` or default.
pub fn system_bus_socket_path() -> PathBuf {
    if let Ok(addr) = std::env::var("DBUS_SYSTEM_BUS_ADDRESS") {
        for part in addr.split(';') {
            if let Some(rest) = part.strip_prefix("unix:") {
                for kv in rest.split(',') {
                    if let Some(path) = kv.strip_prefix("path=") {
                        if !path.is_empty() {
                            return PathBuf::from(path);
                        }
                    }
                }
            }
        }
    }
    PathBuf::from(DEFAULT_SYSTEM_BUS_SOCKET)
}

pub struct Connection {
    stream: UnixStream,
    unique_name: String,
    next_serial: u32,
    unix_fd_enabled: bool,
    read_buf: Vec<u8>,
    fd_queue: VecDeque<OwnedFd>,
    pending_incoming: VecDeque<Message>,
}

const SYSTEM_BUS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

impl Connection {
    pub fn connect_system(negotiate_unix_fd: bool) -> io::Result<Self> {
        let path = system_bus_socket_path();
        let stream = UnixStream::connect(&path)?;
        let _ = stream.set_read_timeout(Some(SYSTEM_BUS_TIMEOUT));
        let _ = stream.set_write_timeout(Some(SYSTEM_BUS_TIMEOUT));
        Self::from_stream(stream, negotiate_unix_fd)
    }

    pub fn from_stream(mut stream: UnixStream, negotiate_unix_fd: bool) -> io::Result<Self> {
        let (read_buf, unix_fd_enabled) = perform_sasl_auth(&mut stream, negotiate_unix_fd)?;
        let mut conn = Self {
            stream,
            unique_name: String::new(),
            next_serial: 1,
            unix_fd_enabled,
            read_buf,
            fd_queue: VecDeque::new(),
            pending_incoming: VecDeque::new(),
        };
        let hello = conn.call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "Hello",
            Vec::new(),
        )?;
        conn.unique_name = hello
            .body
            .first()
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        Ok(conn)
    }

    pub fn unique_name(&self) -> &str {
        &self.unique_name
    }

    pub fn unix_fd_enabled(&self) -> bool {
        self.unix_fd_enabled
    }

    pub fn raw_fd(&self) -> RawFd {
        self.stream.as_raw_fd()
    }

    pub fn alloc_serial(&mut self) -> u32 {
        let s = self.next_serial;
        self.next_serial = self.next_serial.wrapping_add(1).max(1);
        s
    }

    pub fn send_call(
        &mut self,
        dest: &str,
        path: &str,
        iface: &str,
        member: &str,
        args: Vec<Value>,
    ) -> io::Result<u32> {
        self.send_call_with_flags(0, dest, path, iface, member, args)
    }

    /// [`Connection::send_call`] with header FLAGS, such as [`NO_AUTO_START`].
    pub fn send_call_with_flags(
        &mut self,
        flags: u8,
        dest: &str,
        path: &str,
        iface: &str,
        member: &str,
        args: Vec<Value>,
    ) -> io::Result<u32> {
        let serial = self.alloc_serial();
        let bytes = encode_message(
            MsgType::MethodCall,
            flags,
            serial,
            Some(path),
            Some(iface),
            Some(member),
            None,
            None,
            Some(dest),
            &args,
            0,
        )?;
        self.stream.write_all(&bytes)?;
        Ok(serial)
    }

    pub fn call(
        &mut self,
        dest: &str,
        path: &str,
        iface: &str,
        member: &str,
        args: Vec<Value>,
    ) -> io::Result<Message> {
        let serial = self.send_call(dest, path, iface, member, args)?;
        self.wait_reply(serial, None)
    }

    /// Waits for a reply to `serial`. Messages not matching `reply_serial == Some(serial)`
    /// are queued into `pending_incoming` unless `on_incoming` returns `true` (consumed).
    pub fn wait_reply(
        &mut self,
        serial: u32,
        mut on_incoming: Option<&mut dyn FnMut(&mut Self, &Message) -> io::Result<bool>>,
    ) -> io::Result<Message> {
        loop {
            let msg = self.read_raw_message()?;
            if matches!(msg.msg_type, MsgType::MethodReturn | MsgType::Error)
                && msg.reply_serial == Some(serial)
            {
                return msg.into_result();
            }
            if let Some(cb) = on_incoming.as_deref_mut() {
                if cb(self, &msg)? {
                    continue;
                }
            }
            self.pending_incoming.push_back(msg);
        }
    }

    pub fn reply_method_return(
        &mut self,
        reply_to: u32,
        dest: Option<&str>,
        args: Vec<Value>,
    ) -> io::Result<()> {
        let serial = self.alloc_serial();
        let bytes = encode_message(
            MsgType::MethodReturn,
            1, // NO_REPLY_EXPECTED
            serial,
            None,
            None,
            None,
            None,
            Some(reply_to),
            dest,
            &args,
            0,
        )?;
        self.stream.write_all(&bytes)
    }

    pub fn reply_error(
        &mut self,
        reply_to: u32,
        dest: Option<&str>,
        error_name: &str,
        message: &str,
    ) -> io::Result<()> {
        let serial = self.alloc_serial();
        let bytes = encode_message(
            MsgType::Error,
            1,
            serial,
            None,
            None,
            None,
            Some(error_name),
            Some(reply_to),
            dest,
            &[Value::String(message.to_string())],
            0,
        )?;
        self.stream.write_all(&bytes)
    }

    /// Emits signal IFACE.MEMBER from the object at PATH.
    pub fn send_signal(&mut self, path: &str, iface: &str, member: &str, args: Vec<Value>) -> io::Result<()> {
        let serial = self.alloc_serial();
        let bytes = encode_message(
            MsgType::Signal,
            1, // NO_REPLY_EXPECTED
            serial,
            Some(path),
            Some(iface),
            Some(member),
            None,
            None,
            None,
            &args,
            0,
        )?;
        self.stream.write_all(&bytes)
    }

    pub fn add_match(&mut self, rule: &str) -> io::Result<()> {
        self.call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "AddMatch",
            vec![Value::String(rule.to_string())],
        )?;
        Ok(())
    }

    /// Returns true if a queued message is already available or the underlying socket
    /// becomes readable within `timeout_ms` (`< 0` waits indefinitely).
    pub fn poll_readable(&self, timeout_ms: i32) -> io::Result<bool> {
        if !self.pending_incoming.is_empty() || frame_ready(&self.read_buf)? {
            return Ok(true);
        }
        let mut pfd = libc::pollfd {
            fd: self.stream.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        loop {
            let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
            if rc < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            return Ok(rc > 0 && (pfd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0);
        }
    }

    pub fn next_message(&mut self) -> io::Result<Message> {
        if let Some(msg) = self.pending_incoming.pop_front() {
            return Ok(msg);
        }
        self.read_raw_message()
    }

    pub fn try_next_message(&mut self, timeout_ms: i32) -> io::Result<Option<Message>> {
        if let Some(msg) = self.pending_incoming.pop_front() {
            return Ok(Some(msg));
        }
        if !self.poll_readable(timeout_ms)? {
            return Ok(None);
        }
        Ok(Some(self.read_raw_message()?))
    }

    fn read_raw_message(&mut self) -> io::Result<Message> {
        loop {
            if let Some((total_len, unix_fds)) = parse_frame_sizes(&self.read_buf)? {
                if self.read_buf.len() >= total_len && self.fd_queue.len() >= unix_fds {
                    let frame: Vec<u8> = self.read_buf.drain(..total_len).collect();
                    let mut fds = Vec::with_capacity(unix_fds);
                    for _ in 0..unix_fds {
                        if let Some(fd) = self.fd_queue.pop_front() {
                            fds.push(fd);
                        }
                    }
                    return decode_message(&frame, fds);
                }
            }
            self.recv_chunk()?;
        }
    }

    fn recv_chunk(&mut self) -> io::Result<()> {
        let mut buf = [0u8; 8192];
        #[repr(C)]
        union CmsgSpace {
            _align: libc::cmsghdr,
            buf: [u8; 512],
        }
        let mut cmsg = CmsgSpace { buf: [0u8; 512] };
        let mut iov = libc::iovec {
            iov_base: buf.as_mut_ptr().cast(),
            iov_len: buf.len(),
        };
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = unsafe { cmsg.buf.as_mut_ptr().cast() };
        msg.msg_controllen = std::mem::size_of::<CmsgSpace>() as _;
        #[cfg(target_os = "linux")]
        let flags = libc::MSG_CMSG_CLOEXEC;
        #[cfg(not(target_os = "linux"))]
        let flags = 0;

        let n = loop {
            let n = unsafe { libc::recvmsg(self.stream.as_raw_fd(), &mut msg, flags) };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            break n as usize;
        };
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "D-Bus connection closed",
            ));
        }
        self.read_buf.extend_from_slice(&buf[..n]);
        unsafe {
            let mut hdr = libc::CMSG_FIRSTHDR(&msg);
            while !hdr.is_null() {
                if (*hdr).cmsg_level == libc::SOL_SOCKET && (*hdr).cmsg_type == libc::SCM_RIGHTS {
                    let data_ptr = libc::CMSG_DATA(hdr);
                    let base_len = libc::CMSG_LEN(0) as usize;
                    let total = (*hdr).cmsg_len as usize;
                    if total >= base_len {
                        let count = (total - base_len) / std::mem::size_of::<RawFd>();
                        for i in 0..count {
                            let fd = std::ptr::read_unaligned(
                                data_ptr.add(i * std::mem::size_of::<RawFd>()).cast::<RawFd>(),
                            );
                            if fd >= 0 {
                                #[cfg(not(target_os = "linux"))]
                                {
                                    let _ = libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
                                }
                                self.fd_queue.push_back(OwnedFd::from_raw_fd(fd));
                            }
                        }
                    }
                }
                hdr = libc::CMSG_NXTHDR(&msg, hdr);
            }
        }
        Ok(())
    }
}

fn perform_sasl_auth(
    stream: &mut UnixStream,
    negotiate_unix_fd: bool,
) -> io::Result<(Vec<u8>, bool)> {
    let uid = unsafe { libc::geteuid() }.to_string();
    let hex_uid: String = uid.bytes().map(|b| format!("{b:02x}")).collect();
    let mut read_buf = Vec::new();

    stream.write_all(format!("\0AUTH EXTERNAL {hex_uid}\r\n").as_bytes())?;
    let line = read_crlf_line(stream, &mut read_buf)?;
    if !line.starts_with("OK ") && line != "OK" {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("D-Bus AUTH EXTERNAL rejected: {line}"),
        ));
    }

    let mut unix_fd_enabled = false;
    if negotiate_unix_fd {
        stream.write_all(b"NEGOTIATE_UNIX_FD\r\n")?;
        let resp = read_crlf_line(stream, &mut read_buf)?;
        unix_fd_enabled = resp == "AGREE_UNIX_FD";
    }

    stream.write_all(b"BEGIN\r\n")?;
    Ok((read_buf, unix_fd_enabled))
}

fn read_crlf_line(stream: &mut UnixStream, buf: &mut Vec<u8>) -> io::Result<String> {
    let mut chunk = [0u8; 256];
    loop {
        if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = buf.drain(..=pos).collect();
            let text = String::from_utf8_lossy(&line);
            return Ok(text.trim_end_matches(&['\r', '\n'][..]).to_string());
        }
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "EOF during D-Bus SASL handshake",
            ));
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > 4096 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "D-Bus SASL line too long",
            ));
        }
    }
}

fn align_up(offset: usize, align: usize) -> usize {
    if align <= 1 {
        return offset;
    }
    let rem = offset % align;
    if rem == 0 { offset } else { offset + (align - rem) }
}

fn pad_to(buf: &mut Vec<u8>, align: usize) {
    let target = align_up(buf.len(), align);
    if target > buf.len() {
        buf.resize(target, 0);
    }
}

fn sig_alignment(sig: &str) -> io::Result<usize> {
    let ch = sig
        .chars()
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "empty D-Bus signature"))?;
    Ok(match ch {
        'y' | 'g' | 'v' => 1,
        'n' | 'q' => 2,
        'b' | 'i' | 'u' | 'h' | 's' | 'o' | 'a' => 4,
        'x' | 't' | 'd' | '(' | '{' => 8,
        other => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsupported D-Bus signature code '{other}' in '{sig}'"),
            ));
        }
    })
}

fn split_complete_type(sig: &str, depth: usize) -> io::Result<(&str, &str)> {
    if depth > MAX_SIG_DEPTH {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "D-Bus signature nesting too deep",
        ));
    }
    let bytes = sig.as_bytes();
    let Some(&first) = bytes.first() else {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "empty type"));
    };
    match first {
        b'y' | b'b' | b'n' | b'q' | b'i' | b'u' | b'x' | b't' | b'd' | b's' | b'o' | b'g'
        | b'h' | b'v' => Ok(sig.split_at(1)),
        b'a' => {
            let (elem, rest) = split_complete_type(&sig[1..], depth + 1)?;
            Ok((&sig[..1 + elem.len()], rest))
        }
        b'(' | b'{' => {
            let close = if first == b'(' { b')' } else { b'}' };
            let mut idx = 1usize;
            while idx < bytes.len() && bytes[idx] != close {
                let (inner, _) = split_complete_type(&sig[idx..], depth + 1)?;
                idx += inner.len();
            }
            if idx >= bytes.len() || bytes[idx] != close || idx == 1 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("malformed D-Bus compound signature: '{sig}'"),
                ));
            }
            Ok(sig.split_at(idx + 1))
        }
        other => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unexpected byte {} in signature '{sig}'", other as char),
        )),
    }
}

fn split_signatures(mut sig: &str) -> io::Result<Vec<&str>> {
    let mut out = Vec::new();
    while !sig.is_empty() {
        let (one, rest) = split_complete_type(sig, 0)?;
        out.push(one);
        sig = rest;
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
pub fn encode_message(
    msg_type: MsgType,
    flags: u8,
    serial: u32,
    path: Option<&str>,
    interface: Option<&str>,
    member: Option<&str>,
    error_name: Option<&str>,
    reply_serial: Option<u32>,
    destination: Option<&str>,
    body: &[Value],
    unix_fds: u32,
) -> io::Result<Vec<u8>> {
    let mut header_fields = Vec::new();
    let push_field = |fields: &mut Vec<Value>, code: u8, val: Value| {
        fields.push(Value::Struct(vec![Value::Byte(code), Value::Variant(Box::new(val))]));
    };
    if let Some(p) = path {
        push_field(&mut header_fields, 1, Value::ObjectPath(p.to_string()));
    }
    if let Some(i) = interface {
        push_field(&mut header_fields, 2, Value::String(i.to_string()));
    }
    if let Some(m) = member {
        push_field(&mut header_fields, 3, Value::String(m.to_string()));
    }
    if let Some(e) = error_name {
        push_field(&mut header_fields, 4, Value::String(e.to_string()));
    }
    if let Some(r) = reply_serial {
        push_field(&mut header_fields, 5, Value::Uint32(r));
    }
    if let Some(d) = destination {
        push_field(&mut header_fields, 6, Value::String(d.to_string()));
    }
    let body_sig: String = body.iter().map(Value::signature).collect();
    if !body_sig.is_empty() {
        push_field(&mut header_fields, 8, Value::Signature(body_sig));
    }
    if unix_fds > 0 {
        push_field(&mut header_fields, 9, Value::Uint32(unix_fds));
    }

    let mut buf = Vec::with_capacity(128);
    buf.push(b'l');
    buf.push(msg_type as u8);
    buf.push(flags);
    buf.push(PROTOCOL_VERSION);
    buf.extend_from_slice(&0u32.to_le_bytes()); // body length placeholder
    buf.extend_from_slice(&serial.to_le_bytes());

    encode_value(&mut buf, &Value::Array("(yv)".into(), header_fields))?;
    pad_to(&mut buf, 8);
    let body_start = buf.len();
    for val in body {
        encode_value(&mut buf, val)?;
    }
    let body_len = u32::try_from(buf.len() - body_start)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "message too large"))?;
    buf[4..8].copy_from_slice(&body_len.to_le_bytes());
    Ok(buf)
}

fn encode_value(buf: &mut Vec<u8>, val: &Value) -> io::Result<()> {
    match val {
        Value::Byte(v) => buf.push(*v),
        Value::Bool(v) => {
            pad_to(buf, 4);
            buf.extend_from_slice(&(u32::from(*v)).to_le_bytes());
        }
        Value::Int16(v) => {
            pad_to(buf, 2);
            buf.extend_from_slice(&v.to_le_bytes());
        }
        Value::Uint16(v) => {
            pad_to(buf, 2);
            buf.extend_from_slice(&v.to_le_bytes());
        }
        Value::Int32(v) => {
            pad_to(buf, 4);
            buf.extend_from_slice(&v.to_le_bytes());
        }
        Value::Uint32(v) | Value::UnixFd(v) => {
            pad_to(buf, 4);
            buf.extend_from_slice(&v.to_le_bytes());
        }
        Value::Int64(v) => {
            pad_to(buf, 8);
            buf.extend_from_slice(&v.to_le_bytes());
        }
        Value::Uint64(v) => {
            pad_to(buf, 8);
            buf.extend_from_slice(&v.to_le_bytes());
        }
        Value::Double(v) => {
            pad_to(buf, 8);
            buf.extend_from_slice(&v.to_bits().to_le_bytes());
        }
        Value::String(s) | Value::ObjectPath(s) => {
            if s.as_bytes().contains(&0) {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "NUL in D-Bus string"));
            }
            pad_to(buf, 4);
            let len = u32::try_from(s.len())
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "string too long"))?;
            buf.extend_from_slice(&len.to_le_bytes());
            buf.extend_from_slice(s.as_bytes());
            buf.push(0);
        }
        Value::Signature(s) => {
            if s.as_bytes().contains(&0) {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "NUL in signature"));
            }
            let len = u8::try_from(s.len())
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "signature too long"))?;
            buf.push(len);
            buf.extend_from_slice(s.as_bytes());
            buf.push(0);
        }
        Value::Array(elem_sig, items) => {
            pad_to(buf, 4);
            let len_pos = buf.len();
            buf.extend_from_slice(&0u32.to_le_bytes());
            let elem_align = sig_alignment(elem_sig)?;
            pad_to(buf, elem_align);
            let data_start = buf.len();
            for item in items {
                encode_value(buf, item)?;
            }
            let byte_len = u32::try_from(buf.len() - data_start)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "array too large"))?;
            buf[len_pos..len_pos + 4].copy_from_slice(&byte_len.to_le_bytes());
        }
        Value::Struct(fields) => {
            if fields.is_empty() {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty D-Bus struct"));
            }
            pad_to(buf, 8);
            for field in fields {
                encode_value(buf, field)?;
            }
        }
        Value::DictEntry(k, v) => {
            pad_to(buf, 8);
            encode_value(buf, k)?;
            encode_value(buf, v)?;
        }
        Value::Variant(inner) => {
            let sig = inner.signature();
            encode_value(buf, &Value::Signature(sig))?;
            encode_value(buf, inner)?;
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Endian {
    Little,
    Big,
}

impl Endian {
    fn from_byte(b: u8) -> io::Result<Self> {
        match b {
            b'l' => Ok(Self::Little),
            b'B' => Ok(Self::Big),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid D-Bus endian byte {other:#x}"),
            )),
        }
    }

    fn u16(self, bytes: [u8; 2]) -> u16 {
        match self {
            Self::Little => u16::from_le_bytes(bytes),
            Self::Big => u16::from_be_bytes(bytes),
        }
    }

    fn u32(self, bytes: [u8; 4]) -> u32 {
        match self {
            Self::Little => u32::from_le_bytes(bytes),
            Self::Big => u32::from_be_bytes(bytes),
        }
    }

    fn u64(self, bytes: [u8; 8]) -> u64 {
        match self {
            Self::Little => u64::from_le_bytes(bytes),
            Self::Big => u64::from_be_bytes(bytes),
        }
    }
}

pub(crate) fn parse_frame_sizes(buf: &[u8]) -> io::Result<Option<(usize, usize)>> {
    if buf.len() < 16 {
        return Ok(None);
    }
    let endian = Endian::from_byte(buf[0])?;
    let body_len = endian.u32(buf[4..8].try_into().unwrap()) as usize;
    let fields_len = endian.u32(buf[12..16].try_into().unwrap()) as usize;
    let header_end = align_up(16 + fields_len, 8);
    let total_len = header_end
        .checked_add(body_len)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "message size overflow"))?;
    if total_len > MAX_MESSAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("D-Bus message exceeds max size: {total_len}"),
        ));
    }
    if buf.len() < header_end {
        return Ok(None);
    }
    // Peek UNIX_FDS header field count if present so we wait for all SCM_RIGHTS FDs.
    let mut cur = Cursor { bytes: &buf[..header_end], pos: 12, endian };
    let header_vals = decode_type(&mut cur, "a(yv)", 0)?;
    let mut unix_fds = 0usize;
    if let Value::Array(_, items) = header_vals {
        for item in items {
            if let Value::Struct(pair) = item {
                if pair.len() == 2 && pair[0].as_u8() == Some(9) {
                    unix_fds = pair[1].as_u32().unwrap_or(0) as usize;
                }
            }
        }
    }
    Ok(Some((total_len, unix_fds)))
}

fn frame_ready(buf: &[u8]) -> io::Result<bool> {
    Ok(parse_frame_sizes(buf)?.is_some_and(|(total, _)| buf.len() >= total))
}

pub fn decode_message(bytes: &[u8], fds: Vec<OwnedFd>) -> io::Result<Message> {
    if bytes.len() < 16 {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated D-Bus header"));
    }
    let endian = Endian::from_byte(bytes[0])?;
    let msg_type = MsgType::from_u8(bytes[1])?;
    let flags = bytes[2];
    if bytes[3] != PROTOCOL_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsupported D-Bus version {}", bytes[3]),
        ));
    }
    let body_len = endian.u32(bytes[4..8].try_into().unwrap()) as usize;
    let serial = endian.u32(bytes[8..12].try_into().unwrap());

    let mut cur = Cursor { bytes, pos: 12, endian };
    let header_arr = decode_type(&mut cur, "a(yv)", 0)?;
    cur.align(8)?;

    let mut path = None;
    let mut interface = None;
    let mut member = None;
    let mut error_name = None;
    let mut reply_serial = None;
    let mut destination = None;
    let mut sender = None;
    let mut body_sig = String::new();

    if let Value::Array(_, items) = header_arr {
        for item in items {
            if let Value::Struct(fields) = item {
                if fields.len() == 2 {
                    let Some(code) = fields[0].as_u8() else { continue };
                    let val = &fields[1];
                    match code {
                        1 => path = val.as_str().map(str::to_string),
                        2 => interface = val.as_str().map(str::to_string),
                        3 => member = val.as_str().map(str::to_string),
                        4 => error_name = val.as_str().map(str::to_string),
                        5 => reply_serial = val.as_u32(),
                        6 => destination = val.as_str().map(str::to_string),
                        7 => sender = val.as_str().map(str::to_string),
                        8 => body_sig = val.as_str().unwrap_or_default().to_string(),
                        _ => {}
                    }
                }
            }
        }
    }

    if cur.pos + body_len > bytes.len() {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated D-Bus body"));
    }
    let mut body = Vec::new();
    for part in split_signatures(&body_sig)? {
        body.push(decode_type(&mut cur, part, 0)?);
    }

    Ok(Message {
        msg_type,
        flags,
        serial,
        path,
        interface,
        member,
        error_name,
        reply_serial,
        destination,
        sender,
        body,
        fds,
    })
}

struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
    endian: Endian,
}

impl<'a> Cursor<'a> {
    fn align(&mut self, a: usize) -> io::Result<()> {
        let next = align_up(self.pos, a);
        if next > self.bytes.len() {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated D-Bus padding"));
        }
        self.pos = next;
        Ok(())
    }

    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        if self.pos + n > self.bytes.len() {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated D-Bus field"));
        }
        let s = &self.bytes[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    fn u8(&mut self) -> io::Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> io::Result<u16> {
        self.align(2)?;
        let b = self.take(2)?;
        Ok(self.endian.u16(b.try_into().unwrap()))
    }

    fn u32(&mut self) -> io::Result<u32> {
        self.align(4)?;
        let b = self.take(4)?;
        Ok(self.endian.u32(b.try_into().unwrap()))
    }

    fn u64(&mut self) -> io::Result<u64> {
        self.align(8)?;
        let b = self.take(8)?;
        Ok(self.endian.u64(b.try_into().unwrap()))
    }

    fn str_u32(&mut self) -> io::Result<String> {
        let len = self.u32()? as usize;
        let raw = self.take(len)?;
        let nul = self.u8()?;
        if nul != 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "missing NUL after string"));
        }
        String::from_utf8(raw.to_vec())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid UTF-8 string"))
    }

    fn sig_u8(&mut self) -> io::Result<String> {
        let len = self.u8()? as usize;
        let raw = self.take(len)?;
        let nul = self.u8()?;
        if nul != 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "missing NUL after sig"));
        }
        String::from_utf8(raw.to_vec())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid UTF-8 signature"))
    }
}

fn decode_type(cur: &mut Cursor<'_>, sig: &str, depth: usize) -> io::Result<Value> {
    if depth > MAX_SIG_DEPTH {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "max signature depth exceeded"));
    }
    let ch = sig
        .chars()
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "empty D-Bus type"))?;
    match ch {
        'y' => Ok(Value::Byte(cur.u8()?)),
        'b' => Ok(Value::Bool(cur.u32()? != 0)),
        'n' => Ok(Value::Int16(cur.u16()? as i16)),
        'q' => Ok(Value::Uint16(cur.u16()?)),
        'i' => Ok(Value::Int32(cur.u32()? as i32)),
        'u' => Ok(Value::Uint32(cur.u32()?)),
        'h' => Ok(Value::UnixFd(cur.u32()?)),
        'x' => Ok(Value::Int64(cur.u64()? as i64)),
        't' => Ok(Value::Uint64(cur.u64()?)),
        'd' => Ok(Value::Double(f64::from_bits(cur.u64()?))),
        's' => Ok(Value::String(cur.str_u32()?)),
        'o' => Ok(Value::ObjectPath(cur.str_u32()?)),
        'g' => Ok(Value::Signature(cur.sig_u8()?)),
        'a' => {
            let elem_sig = &sig[1..];
            let byte_len = cur.u32()? as usize;
            cur.align(sig_alignment(elem_sig)?)?;
            let end = cur.pos + byte_len;
            if end > cur.bytes.len() {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "array exceeds frame"));
            }
            let mut items = Vec::new();
            while cur.pos < end {
                items.push(decode_type(cur, elem_sig, depth + 1)?);
            }
            if cur.pos != end {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "array element misaligned"));
            }
            Ok(Value::Array(elem_sig.to_string(), items))
        }
        '(' => {
            let inner = &sig[1..sig.len() - 1];
            cur.align(8)?;
            let mut fields = Vec::new();
            for part in split_signatures(inner)? {
                fields.push(decode_type(cur, part, depth + 1)?);
            }
            Ok(Value::Struct(fields))
        }
        '{' => {
            let inner = &sig[1..sig.len() - 1];
            cur.align(8)?;
            let parts = split_signatures(inner)?;
            if parts.len() != 2 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "dict entry must have 2 fields"));
            }
            let k = decode_type(cur, parts[0], depth + 1)?;
            let v = decode_type(cur, parts[1], depth + 1)?;
            Ok(Value::DictEntry(Box::new(k), Box::new(v)))
        }
        'v' => {
            let vsig = cur.sig_u8()?;
            let parts = split_signatures(&vsig)?;
            if parts.len() != 1 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("variant signature must contain 1 complete type: '{vsig}'"),
                ));
            }
            Ok(Value::Variant(Box::new(decode_type(cur, parts[0], depth + 1)?)))
        }
        other => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsupported D-Bus type '{other}'"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_complex_body_and_empty_dict() {
        let body = vec![
            Value::ObjectPath("/org/bluez/hci0/dev_11_22".into()),
            Value::Uint32(482910),
            Value::Uint16(3),
            Value::dict_bytes(vec![
                ("type", Value::String("request".into())),
                ("offset", Value::Uint16(0)),
            ]),
            Value::Array("{sv}".into(), Vec::new()),
            Value::byte_array(&[0x0A, 0x01, 0x00, 0x00, 0x03]),
        ];
        let raw = encode_message(
            MsgType::MethodCall,
            0,
            42,
            Some("/gizlet/bt/agent"),
            Some("org.bluez.Agent1"),
            Some("DisplayPasskey"),
            None,
            None,
            Some("org.bluez"),
            &body,
            0,
        )
        .unwrap();
        assert_eq!(parse_frame_sizes(&raw).unwrap(), Some((raw.len(), 0)));
        let decoded = decode_message(&raw, Vec::new()).unwrap();
        assert_eq!(decoded.msg_type, MsgType::MethodCall);
        assert_eq!(decoded.serial, 42);
        assert_eq!(decoded.path.as_deref(), Some("/gizlet/bt/agent"));
        assert_eq!(decoded.interface.as_deref(), Some("org.bluez.Agent1"));
        assert_eq!(decoded.member.as_deref(), Some("DisplayPasskey"));
        assert_eq!(decoded.destination.as_deref(), Some("org.bluez"));
        assert_eq!(decoded.body, body);
    }

    #[test]
    fn connection_handles_agent_call_and_scm_rights_fd() {
        let (client_sock, mut server_sock) = UnixStream::pair().unwrap();

        let server = std::thread::spawn(move || {
            let mut sbuf = Vec::new();
            let auth = read_crlf_line(&mut server_sock, &mut sbuf).unwrap();
            assert!(auth.contains("AUTH EXTERNAL"), "unexpected auth: {auth}");
            server_sock.write_all(b"OK 0123456789abcdef\r\n").unwrap();
            let neg = read_crlf_line(&mut server_sock, &mut sbuf).unwrap();
            assert_eq!(neg, "NEGOTIATE_UNIX_FD");
            server_sock.write_all(b"AGREE_UNIX_FD\r\n").unwrap();
            let begin = read_crlf_line(&mut server_sock, &mut sbuf).unwrap();
            assert_eq!(begin, "BEGIN");

            // Read Hello
            let hello = read_server_frame(&mut server_sock, &mut sbuf);
            assert_eq!(hello.member.as_deref(), Some("Hello"));
            let reply = encode_message(
                MsgType::MethodReturn,
                1,
                1,
                None,
                None,
                None,
                None,
                Some(hello.serial),
                None,
                &[Value::String(":1.99".into())],
                0,
            )
            .unwrap();
            server_sock.write_all(&reply).unwrap();

            // Read AcquireNotify call
            let acquire = read_server_frame(&mut server_sock, &mut sbuf);
            assert_eq!(acquire.member.as_deref(), Some("AcquireNotify"));

            // Send DisplayPasskey callback before replying AcquireNotify!
            let passkey_call = encode_message(
                MsgType::MethodCall,
                0,
                77,
                Some("/gizlet/bt/agent"),
                Some("org.bluez.Agent1"),
                Some("DisplayPasskey"),
                None,
                None,
                Some(":1.99"),
                &[
                    Value::ObjectPath("/org/bluez/hci0/dev_AA".into()),
                    Value::Uint32(48291),
                    Value::Uint16(2),
                ],
                0,
            )
            .unwrap();
            server_sock.write_all(&passkey_call).unwrap();

            // Create a pipe and attach write/read end via SCM_RIGHTS in MethodReturn
            let (pipe_r, mut pipe_w) = UnixStream::pair().unwrap();
            pipe_w.write_all(b"atvv-pkt").unwrap();
            let ret = encode_message(
                MsgType::MethodReturn,
                1,
                2,
                None,
                None,
                None,
                None,
                Some(acquire.serial),
                Some(":1.99"),
                &[Value::UnixFd(0), Value::Uint16(244)],
                1,
            )
            .unwrap();
            send_with_fd(&server_sock, &ret, pipe_r.as_raw_fd());

            // Read client's reply to DisplayPasskey
            let ack = read_server_frame(&mut server_sock, &mut sbuf);
            assert_eq!(ack.msg_type, MsgType::MethodReturn);
            assert_eq!(ack.reply_serial, Some(77));
        });

        let mut conn = Connection::from_stream(client_sock, true).unwrap();
        assert_eq!(conn.unique_name(), ":1.99");
        assert!(conn.unix_fd_enabled());

        let serial = conn
            .send_call(
                "org.bluez",
                "/org/bluez/hci0/dev_AA/service0010/char0014",
                "org.bluez.GattCharacteristic1",
                "AcquireNotify",
                vec![Value::dict_bytes(Vec::new())],
            )
            .unwrap();

        let mut seen_passkey = None;
        let mut msg = conn
            .wait_reply(
                serial,
                Some(&mut |c, inc| {
                    if inc.member.as_deref() == Some("DisplayPasskey") {
                        seen_passkey = Some((
                            inc.body[1].as_u32().unwrap(),
                            inc.body[2].as_u16().unwrap(),
                        ));
                        c.reply_method_return(inc.serial, inc.sender.as_deref(), Vec::new())?;
                        return Ok(true);
                    }
                    Ok(false)
                }),
            )
            .unwrap();
        assert_eq!(seen_passkey, Some((48291, 2)));
        assert_eq!(msg.body[1].as_u16(), Some(244));
        let fd = msg.take_fd(msg.body[0].as_fd_index().unwrap()).unwrap();
        let mut file = std::fs::File::from(fd);
        let mut got = [0u8; 8];
        file.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"atvv-pkt");
        server.join().unwrap();
    }

    fn read_server_frame(sock: &mut UnixStream, buf: &mut Vec<u8>) -> Message {
        let mut tmp = [0u8; 4096];
        loop {
            if let Some((total, _)) = parse_frame_sizes(buf).unwrap() {
                if buf.len() >= total {
                    let frame: Vec<u8> = buf.drain(..total).collect();
                    return decode_message(&frame, Vec::new()).unwrap();
                }
            }
            let n = sock.read(&mut tmp).unwrap();
            assert!(n > 0);
            buf.extend_from_slice(&tmp[..n]);
        }
    }

    fn send_with_fd(sock: &UnixStream, payload: &[u8], fd: RawFd) {
        let mut iov = libc::iovec {
            iov_base: payload.as_ptr() as *mut _,
            iov_len: payload.len(),
        };
        let cmsg_len = unsafe { libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) } as usize;
        let mut cbuf = vec![0u8; cmsg_len];
        let mut hdr: libc::msghdr = unsafe { std::mem::zeroed() };
        hdr.msg_iov = &mut iov;
        hdr.msg_iovlen = 1;
        hdr.msg_control = cbuf.as_mut_ptr().cast();
        hdr.msg_controllen = cmsg_len as _;
        unsafe {
            let cm = libc::CMSG_FIRSTHDR(&hdr);
            (*cm).cmsg_level = libc::SOL_SOCKET;
            (*cm).cmsg_type = libc::SCM_RIGHTS;
            (*cm).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<RawFd>() as u32) as _;
            std::ptr::write_unaligned(libc::CMSG_DATA(cm).cast::<RawFd>(), fd);
            let sent = libc::sendmsg(sock.as_raw_fd(), &hdr, 0);
            assert_eq!(sent as usize, payload.len());
        }
    }
}
