//! Userspace IP stack (`smoltcp`) bridging raw IP packets from `tun-usb0` to
//! multiplexed Gizlet USB relay frames (`TCP`, `UDP`, and `DNS`).
//!
//! Pure in-memory state machine with no OS TUN dependency, so full TCP/UDP/DNS
//! packet flows are unit-tested on any host.

use super::proto::{
    decode_socket_addr, is_blocked_target, Frame, ACK_OK, FLAG_FIN, FLAG_RST, INITIAL_WINDOW,
    MAX_CHUNK, TUN_DNS_V4, TUN_MTU, TYPE_DNS_REPLY, TYPE_TCP_CLOSE, TYPE_TCP_DATA,
    TYPE_TCP_OPEN_ACK, TYPE_TCP_WINDOW, TYPE_UDP_DGRAM, WINDOW_UPDATE_THRESHOLD,
};
use gizlet_base::network::BootInstant;
use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{ChecksumCapabilities, Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::socket::tcp::{Socket as TcpSocket, SocketBuffer, State as TcpState};
use smoltcp::time::Instant as SmolInstant;
use smoltcp::wire::{
    HardwareAddress, IpAddress, IpCidr, IpEndpoint, IpProtocol, Ipv4Address, Ipv4Packet, Ipv4Repr,
    Ipv6Address, Ipv6Packet, Ipv6Repr, TcpPacket, UdpPacket, UdpRepr,
};
use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

const TCP_BUF_SIZE: usize = 65_536;
const TCP_IDLE_TTL: Duration = Duration::from_secs(10 * 60);
const UDP_FLOW_TTL: Duration = Duration::from_secs(60);
const DNS_REQ_TTL: Duration = Duration::from_secs(15);
const MAX_TCP_FLOWS: usize = 256;
const MAX_UDP_FLOWS: usize = 256;
const MAX_DNS_PENDING: usize = 256;

struct VirtualRxToken(Vec<u8>);

impl RxToken for VirtualRxToken {
    fn consume<R, F>(self, f: F) -> R
    where
        F: FnOnce(&[u8]) -> R,
    {
        f(&self.0)
    }
}

struct VirtualTxToken<'a>(&'a mut VecDeque<Vec<u8>>);

impl<'a> TxToken for VirtualTxToken<'a> {
    fn consume<R, F>(self, len: usize, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        let mut buf = vec![0u8; len];
        let result = f(&mut buf);
        self.0.push_back(buf);
        result
    }
}

struct VirtualDevice {
    rx_queue: VecDeque<Vec<u8>>,
    tx_queue: VecDeque<Vec<u8>>,
    mtu: usize,
}

impl VirtualDevice {
    fn new(mtu: usize) -> Self {
        Self { rx_queue: VecDeque::new(), tx_queue: VecDeque::new(), mtu }
    }
}

impl Device for VirtualDevice {
    type RxToken<'a> = VirtualRxToken where Self: 'a;
    type TxToken<'a> = VirtualTxToken<'a> where Self: 'a;

    fn receive(&mut self, _timestamp: SmolInstant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        let pkt = self.rx_queue.pop_front()?;
        Some((VirtualRxToken(pkt), VirtualTxToken(&mut self.tx_queue)))
    }

    fn transmit(&mut self, _timestamp: SmolInstant) -> Option<Self::TxToken<'_>> {
        Some(VirtualTxToken(&mut self.tx_queue))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ip;
        caps.max_transmission_unit = self.mtu;
        caps
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct FlowKey {
    src: SocketAddr,
    dst: SocketAddr,
}

struct TcpFlow {
    key: FlowKey,
    handle: SocketHandle,
    opened: bool,
    send_credit: u32,
    consumed_since_credit: u32,
    from_desktop: VecDeque<u8>,
    desktop_eof: bool,
    sent_fin_to_desktop: bool,
    last_activity: BootInstant,
}

struct UdpFlow {
    src: SocketAddr,
    dst: SocketAddr,
    last_activity: BootInstant,
}

struct DnsPending {
    src: SocketAddr,
    dst: SocketAddr,
    created: BootInstant,
}

pub struct NetStack {
    epoch: BootInstant,
    device: VirtualDevice,
    iface: Interface,
    sockets: SocketSet<'static>,
    next_id: u32,
    tcp_flows: HashMap<u32, TcpFlow>,
    tcp_by_key: HashMap<FlowKey, u32>,
    udp_flows: HashMap<u32, UdpFlow>,
    udp_by_key: HashMap<FlowKey, u32>,
    dns_pending: HashMap<u32, DnsPending>,
}

impl NetStack {
    pub fn new() -> Self {
        let epoch = BootInstant::now();
        let mut device = VirtualDevice::new(TUN_MTU);
        let config = Config::new(HardwareAddress::Ip);
        let mut iface = Interface::new(config, &mut device, SmolInstant::from_millis(0));
        iface.set_any_ip(true);
        iface.update_ip_addrs(|addrs| {
            let _ = addrs.push(IpCidr::new(
                IpAddress::Ipv4(Ipv4Address::from_octets(TUN_DNS_V4.octets())),
                30,
            ));
            let _ = addrs.push(IpCidr::new(
                IpAddress::Ipv6(Ipv6Address::new(0xfe80, 0, 0, 0, 0, 0, 0, 1)),
                64,
            ));
        });
        let _ = iface
            .routes_mut()
            .add_default_ipv4_route(Ipv4Address::from_octets(TUN_DNS_V4.octets()));
        let _ = iface
            .routes_mut()
            .add_default_ipv6_route(Ipv6Address::new(0xfe80, 0, 0, 0, 0, 0, 0, 1));

        Self {
            epoch,
            device,
            iface,
            sockets: SocketSet::new(Vec::new()),
            next_id: 1,
            tcp_flows: HashMap::new(),
            tcp_by_key: HashMap::new(),
            udp_flows: HashMap::new(),
            udp_by_key: HashMap::new(),
            dns_pending: HashMap::new(),
        }
    }

    fn now_smol(&self, now: BootInstant) -> SmolInstant {
        SmolInstant::from_millis(now.saturating_duration_since(self.epoch).as_millis() as i64)
    }

    fn alloc_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }

    /// Processes one raw IP packet read from `tun-usb0` and returns any outbound
    /// relay frames to send to the desktop.
    pub fn inject_ip_packet(&mut self, pkt: Vec<u8>) -> Vec<Frame> {
        let now = BootInstant::now();
        let mut out = Vec::new();
        let Some(parsed) = parse_ip_packet(&pkt) else {
            return out;
        };

        match parsed {
            ParsedPacket::Udp { src, dst, payload } => {
                if dst.ip() == IpAddr::V4(TUN_DNS_V4) && dst.port() == 53 {
                    if self.dns_pending.len() >= MAX_DNS_PENDING {
                        self.gc(now);
                    }
                    if self.dns_pending.len() < MAX_DNS_PENDING {
                        let req_id = self.alloc_id();
                        self.dns_pending.insert(req_id, DnsPending { src, dst, created: now });
                        out.push(Frame::dns_query(req_id, payload.to_vec()));
                    }
                    return out;
                }
                if is_blocked_target(dst.ip()) {
                    return out;
                }
                let key = FlowKey { src, dst };
                let flow_id = if let Some(&id) = self.udp_by_key.get(&key) {
                    if let Some(f) = self.udp_flows.get_mut(&id) {
                        f.last_activity = now;
                    }
                    id
                } else {
                    if self.udp_flows.len() >= MAX_UDP_FLOWS {
                        self.gc(now);
                    }
                    if self.udp_flows.len() >= MAX_UDP_FLOWS {
                        return out;
                    }
                    let id = self.alloc_id();
                    self.udp_flows.insert(id, UdpFlow { src, dst, last_activity: now });
                    self.udp_by_key.insert(key, id);
                    id
                };
                out.push(Frame::udp_dgram(flow_id, dst, payload));
                out
            }
            ParsedPacket::Tcp { src, dst, syn, ack } => {
                let key = FlowKey { src, dst };
                if syn && !ack && !self.tcp_by_key.contains_key(&key) {
                    if is_blocked_target(dst.ip()) {
                        return out;
                    }
                    if self.tcp_flows.len() >= MAX_TCP_FLOWS {
                        self.gc(now);
                    }
                    if self.tcp_flows.len() >= MAX_TCP_FLOWS {
                        return out;
                    }
                    let mut sock = TcpSocket::new(
                        SocketBuffer::new(vec![0u8; TCP_BUF_SIZE]),
                        SocketBuffer::new(vec![0u8; TCP_BUF_SIZE]),
                    );
                    sock.set_nagle_enabled(false);
                    sock.set_timeout(Some(smoltcp::time::Duration::from_secs(60)));
                    let listen_ep = to_smol_endpoint(dst);
                    if sock.listen(listen_ep).is_err() {
                        return out;
                    }
                    let handle = self.sockets.add(sock);
                    let stream_id = self.alloc_id();
                    self.tcp_by_key.insert(key, stream_id);
                    self.tcp_flows.insert(
                        stream_id,
                        TcpFlow {
                            key,
                            handle,
                            opened: false,
                            send_credit: INITIAL_WINDOW,
                            consumed_since_credit: 0,
                            from_desktop: VecDeque::new(),
                            desktop_eof: false,
                            sent_fin_to_desktop: false,
                            last_activity: now,
                        },
                    );
                    out.push(Frame::tcp_open(stream_id, dst));
                }
                self.device.rx_queue.push_back(pkt);
                out.extend(self.poll_inner(now));
                out
            }
        }
    }

    /// Processes an inbound relay frame from the desktop and returns any
    /// immediate outbound relay frames (such as window updates or flushed data).
    pub fn handle_frame(&mut self, frame: Frame) -> Vec<Frame> {
        let now = BootInstant::now();
        match frame.kind {
            TYPE_TCP_OPEN_ACK => {
                let status = frame.payload.first().copied().unwrap_or(1);
                if status == ACK_OK {
                    if let Some(flow) = self.tcp_flows.get_mut(&frame.stream_id) {
                        flow.opened = true;
                        flow.last_activity = now;
                    }
                } else if let Some(flow) = self.tcp_flows.remove(&frame.stream_id) {
                    self.tcp_by_key.remove(&flow.key);
                    self.sockets.get_mut::<TcpSocket>(flow.handle).abort();
                    self.iface.poll(self.now_smol(now), &mut self.device, &mut self.sockets);
                    self.sockets.remove(flow.handle);
                }
            }
            TYPE_TCP_DATA => {
                if let Some(flow) = self.tcp_flows.get_mut(&frame.stream_id) {
                    flow.from_desktop.extend(&frame.payload);
                    if frame.flags & FLAG_FIN != 0 {
                        flow.desktop_eof = true;
                    }
                    flow.last_activity = now;
                }
            }
            TYPE_TCP_WINDOW => {
                if frame.payload.len() >= 4 {
                    let credit = u32::from_be_bytes([
                        frame.payload[0],
                        frame.payload[1],
                        frame.payload[2],
                        frame.payload[3],
                    ]);
                    if let Some(flow) = self.tcp_flows.get_mut(&frame.stream_id) {
                        flow.send_credit = flow.send_credit.saturating_add(credit);
                        flow.last_activity = now;
                    }
                }
            }
            TYPE_TCP_CLOSE => {
                if frame.flags & FLAG_RST != 0 {
                    if let Some(flow) = self.tcp_flows.remove(&frame.stream_id) {
                        self.tcp_by_key.remove(&flow.key);
                        self.sockets.get_mut::<TcpSocket>(flow.handle).abort();
                        self.iface.poll(self.now_smol(now), &mut self.device, &mut self.sockets);
                        self.sockets.remove(flow.handle);
                    }
                } else if let Some(flow) = self.tcp_flows.get_mut(&frame.stream_id) {
                    flow.desktop_eof = true;
                    flow.last_activity = now;
                }
            }
            TYPE_UDP_DGRAM => {
                if let Some((src_addr, off)) = decode_socket_addr(&frame.payload) {
                    let data = &frame.payload[off..];
                    if let Some(flow) = self.udp_flows.get_mut(&frame.stream_id) {
                        flow.last_activity = now;
                        let reply_src = if src_addr.port() != 0 { src_addr } else { flow.dst };
                        if let Some(pkt) = build_udp_ip_packet(reply_src, flow.src, data) {
                            self.device.tx_queue.push_back(pkt);
                        }
                    }
                }
            }
            TYPE_DNS_REPLY => {
                if let Some(pending) = self.dns_pending.remove(&frame.stream_id) {
                    if let Some(pkt) = build_udp_ip_packet(pending.dst, pending.src, &frame.payload) {
                        self.device.tx_queue.push_back(pkt);
                    }
                }
            }
            _ => {}
        }
        self.poll_inner(now)
    }

    pub fn poll(&mut self) -> Vec<Frame> {
        let now = BootInstant::now();
        self.gc(now);
        self.poll_inner(now)
    }

    pub fn next_poll_delay(&mut self) -> Duration {
        let now = self.now_smol(BootInstant::now());
        match self.iface.poll_delay(now, &self.sockets) {
            Some(d) => Duration::from_millis(d.total_millis().clamp(1, 50)),
            None => Duration::from_millis(50),
        }
    }

    pub fn drain_tx_packets(&mut self) -> Vec<Vec<u8>> {
        self.device.tx_queue.drain(..).collect()
    }

    fn poll_inner(&mut self, now: BootInstant) -> Vec<Frame> {
        let smol_now = self.now_smol(now);
        self.iface.poll(smol_now, &mut self.device, &mut self.sockets);

        let mut out = Vec::new();
        let mut to_remove = Vec::new();
        let stream_ids: Vec<u32> = self.tcp_flows.keys().copied().collect();

        for id in stream_ids {
            let Some(flow) = self.tcp_flows.get_mut(&id) else { continue };
            let sock = self.sockets.get_mut::<TcpSocket>(flow.handle);

            // 1. Pump desktop -> local app bytes into smoltcp socket.
            while !flow.from_desktop.is_empty() && sock.can_send() {
                let (head, _) = flow.from_desktop.as_slices();
                if head.is_empty() {
                    flow.from_desktop.make_contiguous();
                    continue;
                }
                match sock.send_slice(head) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        flow.from_desktop.drain(..n);
                        flow.consumed_since_credit = flow.consumed_since_credit.saturating_add(n as u32);
                        flow.last_activity = now;
                    }
                }
            }
            if flow.consumed_since_credit >= WINDOW_UPDATE_THRESHOLD {
                let credit = flow.consumed_since_credit;
                flow.consumed_since_credit = 0;
                out.push(Frame::tcp_window(id, credit));
            }
            if flow.desktop_eof && flow.from_desktop.is_empty() && sock.may_send() {
                sock.close();
            }

            // 2. Pump local app -> desktop bytes once remote TCP_OPEN_ACK arrived.
            if flow.opened {
                while sock.can_recv() && flow.send_credit > 0 {
                    let limit = (flow.send_credit as usize).min(MAX_CHUNK);
                    let mut chunk = vec![0u8; limit];
                    match sock.recv_slice(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            chunk.truncate(n);
                            flow.send_credit = flow.send_credit.saturating_sub(n as u32);
                            flow.last_activity = now;
                            out.push(Frame::tcp_data(id, 0, chunk));
                        }
                    }
                }
                if !flow.sent_fin_to_desktop
                    && matches!(
                        sock.state(),
                        TcpState::CloseWait | TcpState::LastAck | TcpState::Closing | TcpState::TimeWait
                    )
                    && !sock.can_recv()
                {
                    flow.sent_fin_to_desktop = true;
                    out.push(Frame::tcp_close(id, false));
                }
            }

            if sock.state() == TcpState::Closed
                || now.saturating_duration_since(flow.last_activity) > TCP_IDLE_TTL
            {
                if sock.state() != TcpState::Closed {
                    sock.abort();
                }
                to_remove.push(id);
            }
        }

        // Poll again so any data/FIN queued on sockets emits IP packets into tx_queue immediately.
        self.iface.poll(smol_now, &mut self.device, &mut self.sockets);

        for id in to_remove {
            if let Some(flow) = self.tcp_flows.remove(&id) {
                self.tcp_by_key.remove(&flow.key);
                self.sockets.remove(flow.handle);
                if !flow.sent_fin_to_desktop || !flow.desktop_eof {
                    out.push(Frame::tcp_close(id, true));
                }
            }
        }

        out
    }

    fn gc(&mut self, now: BootInstant) {
        let expired_udp: Vec<u32> = self
            .udp_flows
            .iter()
            .filter(|(_, f)| now.saturating_duration_since(f.last_activity) > UDP_FLOW_TTL)
            .map(|(&id, _)| id)
            .collect();
        for id in expired_udp {
            if let Some(f) = self.udp_flows.remove(&id) {
                self.udp_by_key.remove(&FlowKey { src: f.src, dst: f.dst });
            }
        }
        self.dns_pending
            .retain(|_, req| now.saturating_duration_since(req.created) <= DNS_REQ_TTL);
    }
}

impl Default for NetStack {
    fn default() -> Self {
        Self::new()
    }
}

enum ParsedPacket<'a> {
    Tcp { src: SocketAddr, dst: SocketAddr, syn: bool, ack: bool },
    Udp { src: SocketAddr, dst: SocketAddr, payload: &'a [u8] },
}

fn parse_ip_packet(pkt: &[u8]) -> Option<ParsedPacket<'_>> {
    let version = pkt.first()? >> 4;
    match version {
        4 => {
            let ip = Ipv4Packet::new_checked(pkt).ok()?;
            let src_ip = IpAddr::V4(Ipv4Addr::from(ip.src_addr().octets()));
            let dst_ip = IpAddr::V4(Ipv4Addr::from(ip.dst_addr().octets()));
            match ip.next_header() {
                IpProtocol::Tcp => {
                    let tcp = TcpPacket::new_checked(ip.payload()).ok()?;
                    Some(ParsedPacket::Tcp {
                        src: SocketAddr::new(src_ip, tcp.src_port()),
                        dst: SocketAddr::new(dst_ip, tcp.dst_port()),
                        syn: tcp.syn(),
                        ack: tcp.ack(),
                    })
                }
                IpProtocol::Udp => {
                    let udp = UdpPacket::new_checked(ip.payload()).ok()?;
                    let payload_len = (udp.len() as usize).checked_sub(8)?;
                    let raw = ip.payload();
                    if raw.len() < 8 + payload_len {
                        return None;
                    }
                    Some(ParsedPacket::Udp {
                        src: SocketAddr::new(src_ip, udp.src_port()),
                        dst: SocketAddr::new(dst_ip, udp.dst_port()),
                        payload: &raw[8..8 + payload_len],
                    })
                }
                _ => None,
            }
        }
        6 => {
            let ip = Ipv6Packet::new_checked(pkt).ok()?;
            let src_ip = IpAddr::V6(Ipv6Addr::from(ip.src_addr().octets()));
            let dst_ip = IpAddr::V6(Ipv6Addr::from(ip.dst_addr().octets()));
            match ip.next_header() {
                IpProtocol::Tcp => {
                    let tcp = TcpPacket::new_checked(ip.payload()).ok()?;
                    Some(ParsedPacket::Tcp {
                        src: SocketAddr::new(src_ip, tcp.src_port()),
                        dst: SocketAddr::new(dst_ip, tcp.dst_port()),
                        syn: tcp.syn(),
                        ack: tcp.ack(),
                    })
                }
                IpProtocol::Udp => {
                    let udp = UdpPacket::new_checked(ip.payload()).ok()?;
                    let payload_len = (udp.len() as usize).checked_sub(8)?;
                    let raw = ip.payload();
                    if raw.len() < 8 + payload_len {
                        return None;
                    }
                    Some(ParsedPacket::Udp {
                        src: SocketAddr::new(src_ip, udp.src_port()),
                        dst: SocketAddr::new(dst_ip, udp.dst_port()),
                        payload: &raw[8..8 + payload_len],
                    })
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn to_smol_endpoint(addr: SocketAddr) -> IpEndpoint {
    match addr {
        SocketAddr::V4(v4) => {
            IpEndpoint::new(IpAddress::Ipv4(Ipv4Address::from_octets(v4.ip().octets())), v4.port())
        }
        SocketAddr::V6(v6) => {
            IpEndpoint::new(IpAddress::Ipv6(Ipv6Address::from_octets(v6.ip().octets())), v6.port())
        }
    }
}

pub fn build_udp_ip_packet(src: SocketAddr, dst: SocketAddr, payload: &[u8]) -> Option<Vec<u8>> {
    let csum = ChecksumCapabilities::default();
    match (src, dst) {
        (SocketAddr::V4(s), SocketAddr::V4(d)) => {
            let udp_repr = UdpRepr { src_port: s.port(), dst_port: d.port() };
            let ip_repr = Ipv4Repr {
                src_addr: Ipv4Address::from_octets(s.ip().octets()),
                dst_addr: Ipv4Address::from_octets(d.ip().octets()),
                next_header: IpProtocol::Udp,
                payload_len: udp_repr.header_len() + payload.len(),
                hop_limit: 64,
            };
            let mut buf = vec![0u8; ip_repr.buffer_len() + ip_repr.payload_len];
            let mut ip_pkt = Ipv4Packet::new_unchecked(&mut buf);
            ip_repr.emit(&mut ip_pkt, &csum);
            let mut udp_pkt = UdpPacket::new_unchecked(ip_pkt.payload_mut());
            udp_repr.emit(
                &mut udp_pkt,
                &IpAddress::Ipv4(ip_repr.src_addr),
                &IpAddress::Ipv4(ip_repr.dst_addr),
                payload.len(),
                |dst_payload| dst_payload.copy_from_slice(payload),
                &csum,
            );
            Some(buf)
        }
        (SocketAddr::V6(s), SocketAddr::V6(d)) => {
            let udp_repr = UdpRepr { src_port: s.port(), dst_port: d.port() };
            let ip_repr = Ipv6Repr {
                src_addr: Ipv6Address::from_octets(s.ip().octets()),
                dst_addr: Ipv6Address::from_octets(d.ip().octets()),
                next_header: IpProtocol::Udp,
                payload_len: udp_repr.header_len() + payload.len(),
                hop_limit: 64,
            };
            let mut buf = vec![0u8; ip_repr.buffer_len() + ip_repr.payload_len];
            let mut ip_pkt = Ipv6Packet::new_unchecked(&mut buf);
            ip_repr.emit(&mut ip_pkt);
            let mut udp_pkt = UdpPacket::new_unchecked(ip_pkt.payload_mut());
            udp_repr.emit(
                &mut udp_pkt,
                &IpAddress::Ipv6(ip_repr.src_addr),
                &IpAddress::Ipv6(ip_repr.dst_addr),
                payload.len(),
                |dst_payload| dst_payload.copy_from_slice(payload),
                &csum,
            );
            Some(buf)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usb_relay::proto::{TYPE_DNS_QUERY, TYPE_TCP_OPEN};
    use smoltcp::wire::{TcpControl, TcpRepr, TcpSeqNumber};

    fn build_tcp_v4(
        src: SocketAddr,
        dst: SocketAddr,
        seq: i32,
        ack: Option<i32>,
        control: TcpControl,
        payload: &[u8],
    ) -> Vec<u8> {
        let (SocketAddr::V4(s), SocketAddr::V4(d)) = (src, dst) else { unreachable!() };
        let csum = ChecksumCapabilities::default();
        let tcp_repr = TcpRepr {
            src_port: s.port(),
            dst_port: d.port(),
            control,
            seq_number: TcpSeqNumber(seq),
            ack_number: ack.map(TcpSeqNumber),
            window_len: 65535,
            window_scale: None,
            max_seg_size: Some(1360),
            sack_permitted: false,
            sack_ranges: [None, None, None],
            timestamp: None,
            payload,
        };
        let ip_repr = Ipv4Repr {
            src_addr: Ipv4Address::from_octets(s.ip().octets()),
            dst_addr: Ipv4Address::from_octets(d.ip().octets()),
            next_header: IpProtocol::Tcp,
            payload_len: tcp_repr.buffer_len(),
            hop_limit: 64,
        };
        let mut buf = vec![0u8; ip_repr.buffer_len() + ip_repr.payload_len];
        let mut ip_pkt = Ipv4Packet::new_unchecked(&mut buf);
        ip_repr.emit(&mut ip_pkt, &csum);
        let mut tcp_pkt = TcpPacket::new_unchecked(ip_pkt.payload_mut());
        tcp_repr.emit(
            &mut tcp_pkt,
            &IpAddress::Ipv4(ip_repr.src_addr),
            &IpAddress::Ipv4(ip_repr.dst_addr),
            &csum,
        );
        buf
    }

    #[test]
    fn dns_query_and_reply_roundtrip() {
        let mut stack = NetStack::new();
        let src: SocketAddr = "10.199.0.2:54321".parse().unwrap();
        let dst: SocketAddr = SocketAddr::new(IpAddr::V4(TUN_DNS_V4), 53);
        let query = vec![0x12, 0x34, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
        let pkt = build_udp_ip_packet(src, dst, &query).unwrap();

        let frames = stack.inject_ip_packet(pkt);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].kind, TYPE_DNS_QUERY);
        assert_eq!(frames[0].payload, query);

        let reply_wire = vec![0x12, 0x34, 0x81, 0x80, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00];
        stack.handle_frame(Frame::dns_reply(frames[0].stream_id, reply_wire.clone()));
        let tx = stack.drain_tx_packets();
        assert_eq!(tx.len(), 1);
        let ip = Ipv4Packet::new_checked(&tx[0]).unwrap();
        let udp = UdpPacket::new_checked(ip.payload()).unwrap();
        assert_eq!(udp.src_port(), 53);
        assert_eq!(udp.dst_port(), 54321);
        assert_eq!(&ip.payload()[8..8 + reply_wire.len()], &reply_wire[..]);
    }

    #[test]
    fn udp_dgram_roundtrip_and_loopback_blocked() {
        let mut stack = NetStack::new();
        let src: SocketAddr = "10.199.0.2:40000".parse().unwrap();
        let blocked = build_udp_ip_packet(src, "127.0.0.1:9999".parse().unwrap(), b"no").unwrap();
        assert!(stack.inject_ip_packet(blocked).is_empty());

        let dst: SocketAddr = "1.1.1.1:123".parse().unwrap();
        let pkt = build_udp_ip_packet(src, dst, b"ntp-req").unwrap();
        let frames = stack.inject_ip_packet(pkt);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].kind, TYPE_UDP_DGRAM);
        let flow_id = frames[0].stream_id;

        stack.handle_frame(Frame::udp_dgram(flow_id, dst, b"ntp-resp"));
        let tx = stack.drain_tx_packets();
        assert_eq!(tx.len(), 1);
        let ip = Ipv4Packet::new_checked(&tx[0]).unwrap();
        let udp = UdpPacket::new_checked(ip.payload()).unwrap();
        assert_eq!(udp.src_port(), 123);
        assert_eq!(udp.dst_port(), 40000);
        assert_eq!(&ip.payload()[8..16], b"ntp-resp");
    }

    #[test]
    fn tcp_handshake_and_bidirectional_data() {
        let mut stack = NetStack::new();
        let src: SocketAddr = "10.199.0.2:50000".parse().unwrap();
        let dst: SocketAddr = "93.184.216.34:443".parse().unwrap();

        // 1. Local app sends SYN -> stack emits TCP_OPEN and replies SYN-ACK.
        let syn = build_tcp_v4(src, dst, 1000, None, TcpControl::Syn, &[]);
        let frames = stack.inject_ip_packet(syn);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].kind, TYPE_TCP_OPEN);
        let stream_id = frames[0].stream_id;
        assert_eq!(decode_socket_addr(&frames[0].payload), Some((dst, 7)));

        let syn_acks = stack.drain_tx_packets();
        assert_eq!(syn_acks.len(), 1);
        let ip = Ipv4Packet::new_checked(&syn_acks[0]).unwrap();
        let tcp = TcpPacket::new_checked(ip.payload()).unwrap();
        assert!(tcp.syn() && tcp.ack());
        let server_seq = tcp.seq_number().0;

        // 2. Desktop confirms TCP_OPEN_ACK(OK).
        stack.handle_frame(Frame::tcp_open_ack(stream_id, ACK_OK));

        // 3. Local app sends ACK + payload -> stack emits TCP_DATA.
        let ack_data = build_tcp_v4(src, dst, 1001, Some(server_seq + 1), TcpControl::None, b"GET / HTTP/1.1\r\n\r\n");
        let frames = stack.inject_ip_packet(ack_data);
        assert!(frames.iter().any(|f| f.kind == TYPE_TCP_DATA && f.payload == b"GET / HTTP/1.1\r\n\r\n"));
        let _ = stack.drain_tx_packets();

        // 4. Desktop sends response data -> stack injects TCP segment back to TUN.
        stack.handle_frame(Frame::tcp_data(stream_id, FLAG_FIN, b"HTTP/1.1 200 OK\r\n\r\n".to_vec()));
        let tx = stack.drain_tx_packets();
        let got_http = tx.iter().any(|raw| {
            Ipv4Packet::new_checked(raw)
                .ok()
                .and_then(|ip| TcpPacket::new_checked(ip.payload()).ok())
                .is_some_and(|t| t.payload() == b"HTTP/1.1 200 OK\r\n\r\n")
        });
        assert!(got_http, "expected HTTP response segment back to TUN");
    }

    #[test]
    fn idle_tcp_flow_is_reaped_after_ttl() {
        let mut stack = NetStack::new();
        let src: SocketAddr = "10.199.0.2:50001".parse().unwrap();
        let dst: SocketAddr = "93.184.216.34:443".parse().unwrap();

        let syn = build_tcp_v4(src, dst, 2000, None, TcpControl::Syn, &[]);
        let frames = stack.inject_ip_packet(syn);
        assert_eq!(frames.len(), 1);
        let stream_id = frames[0].stream_id;
        stack.handle_frame(Frame::tcp_open_ack(stream_id, ACK_OK));
        let _ = stack.drain_tx_packets();

        // Backdate last_activity past TCP_IDLE_TTL (simulating long suspend).
        stack.tcp_flows.get_mut(&stream_id).unwrap().last_activity -= TCP_IDLE_TTL + Duration::from_secs(1);
        let out = stack.poll();
        assert!(
            out.iter().any(|f| f.kind == TYPE_TCP_CLOSE && f.stream_id == stream_id),
            "expected TYPE_TCP_CLOSE for idle TCP flow past TTL"
        );
        assert!(!stack.tcp_flows.contains_key(&stream_id));
    }
}
