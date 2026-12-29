//! Handheld daemon for Gizlet zero-config USB reverse network sharing
//! (`gizlet usb-relay serve`, run by `gizlet-usb-relay.service` while USB
//! Device mode is enabled).
//!
//! Binds TCP port 4438 strictly to `usb0` (`SO_BINDTODEVICE`), advertises
//! `_gizlet-usb._tcp` via `systemd-resolved`, and accepts a single desktop
//! relay connection. When the desktop enables `share_internet`, the daemon
//! opens `tun-usb0`, terminates outbound TCP/UDP/DNS packets in userspace via
//! `smoltcp`, and multiplexes them over the USB TCP connection.

pub mod proto;
pub mod stack;
#[cfg(target_os = "linux")]
pub mod tun;

use proto::{
    dnssd_service, Frame, Hello, HelloAck, PolicyUpdate, RelayStatus, DEFAULT_IPV6_LL, DNSSD_PATH,
    PORT, PROTOCOL_VERSION, STATUS_PATH, TYPE_HELLO, TYPE_PING, TYPE_POLICY_UPDATE, TYPE_PONG,
};
use std::io;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use crate::network::BootInstant;
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::time::{interval, timeout};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const WRITE_TIMEOUT: Duration = Duration::from_secs(15);
const PING_INTERVAL: Duration = Duration::from_secs(5);
const IDLE_TIMEOUT: Duration = Duration::from_secs(20);
const WRITE_QUEUE_CAPACITY: usize = 256;
const TUN_HEADROOM: usize = 32;
const USB_IFACE: &str = "usb0";

pub fn read_status() -> Option<RelayStatus> {
    RelayStatus::read_from(Path::new(STATUS_PATH))
}

pub fn clear_status() {
    let _ = std::fs::remove_file(STATUS_PATH);
}

fn read_board_model() -> String {
    std::fs::read("/sys/firmware/devicetree/base/model")
        .ok()
        .map(|b| {
            let s = b.split(|&x| x == 0).next().unwrap_or(&b);
            String::from_utf8_lossy(s).trim().to_string()
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Gizlet Handheld".into())
}

fn read_hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "gizlet".into())
}

fn read_iface_ipv4(iface: &str) -> Option<String> {
    crate::network::links()
        .into_iter()
        .find(|link| link.name == iface)
        .and_then(|link| link.addresses.into_iter().find(IpAddr::is_ipv4))
        .map(|ip| ip.to_string())
}

fn account_announcement(prefix: &Path) -> (bool, String) {
    #[cfg(unix)]
    {
        let signed = crate::remote::signed_in(prefix);
        if !signed {
            return (false, String::new());
        }
        let key_prefix = crate::remote::lan::Identity::load(prefix)
            .map(|id| id.key().chars().take(16).collect())
            .unwrap_or_default();
        (true, key_prefix)
    }
    #[cfg(not(unix))]
    {
        let _ = prefix;
        (false, String::new())
    }
}

fn publish_dnssd(model: &str, signed_in: bool, key_prefix: &str) {
    let content = dnssd_service(model, signed_in, key_prefix);
    if crate::write_readable(Path::new(DNSSD_PATH), content.as_bytes()).is_ok() {
        let mut cmd = std::process::Command::new("systemctl");
        cmd.args(["try-reload-or-restart", "--no-block", "systemd-resolved.service"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let _ = crate::process::isolate_fds(&mut cmd).status();
    }
}

fn remove_dnssd() {
    if std::fs::remove_file(DNSSD_PATH).is_ok() {
        let mut cmd = std::process::Command::new("systemctl");
        cmd.args(["try-reload-or-restart", "--no-block", "systemd-resolved.service"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let _ = crate::process::isolate_fds(&mut cmd).status();
    }
}

/// Creates a dual-stack TCP listener on `[::]:port` optionally bound to `iface`
/// via `SO_BINDTODEVICE` on Linux so only the physical USB gadget link can connect.
pub fn bind_listener(port: u16, iface: Option<&str>) -> io::Result<TcpListener> {
    #[cfg(unix)]
    {
        use std::os::fd::FromRawFd;
        unsafe {
            let fd = libc::socket(libc::AF_INET6, libc::SOCK_STREAM, 0);
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            let raw = std::os::fd::OwnedFd::from_raw_fd(fd);
            use std::os::fd::AsRawFd;
            let _ = libc::fcntl(raw.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
            let one: libc::c_int = 1;
            let zero: libc::c_int = 0;
            let _ = libc::setsockopt(
                raw.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_REUSEADDR,
                &one as *const _ as *const libc::c_void,
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
            let _ = libc::setsockopt(
                raw.as_raw_fd(),
                libc::IPPROTO_IPV6,
                libc::IPV6_V6ONLY,
                &zero as *const _ as *const libc::c_void,
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
            #[cfg(target_os = "linux")]
            if let Some(dev) = iface {
                let mut bytes = dev.as_bytes().to_vec();
                bytes.push(0);
                let rc = libc::setsockopt(
                    raw.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_BINDTODEVICE,
                    bytes.as_ptr() as *const libc::c_void,
                    bytes.len() as libc::socklen_t,
                );
                if rc < 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            #[cfg(not(target_os = "linux"))]
            let _ = iface;

            let mut sa: libc::sockaddr_in6 = std::mem::zeroed();
            sa.sin6_family = libc::AF_INET6 as libc::sa_family_t;
            sa.sin6_port = port.to_be();
            sa.sin6_addr = libc::in6_addr { s6_addr: Ipv6Addr::UNSPECIFIED.octets() };
            if libc::bind(
                raw.as_raw_fd(),
                &sa as *const _ as *const libc::sockaddr,
                std::mem::size_of::<libc::sockaddr_in6>() as libc::socklen_t,
            ) < 0
            {
                return Err(io::Error::last_os_error());
            }
            if libc::listen(raw.as_raw_fd(), 8) < 0 {
                return Err(io::Error::last_os_error());
            }
            let std_listener = std::net::TcpListener::from(raw);
            std_listener.set_nonblocking(true)?;
            TcpListener::from_std(std_listener)
        }
    }
    #[cfg(not(unix))]
    {
        let _ = iface;
        let std_listener = std::net::TcpListener::bind(SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), port))?;
        std_listener.set_nonblocking(true)?;
        TcpListener::from_std(std_listener)
    }
}

/// Runs `gizlet usb-relay serve` until terminated.
pub fn run_serve(prefix: &Path) -> Result<(), String> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("tokio runtime: {e}"))?;
    rt.block_on(serve(prefix))
}

pub async fn serve(prefix: &Path) -> Result<(), String> {
    let model = read_board_model();
    let (mut last_signed, mut last_key) = account_announcement(prefix);

    // Register SIGTERM once up front so signals arriving between select! ticks
    // are never lost.
    #[cfg(unix)]
    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
    let mut shutdown = std::pin::pin!(async move {
        #[cfg(unix)]
        if let Some(ref mut term) = sigterm {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
            return;
        }
        let _ = tokio::signal::ctrl_c().await;
    });

    let iface = if cfg!(target_os = "linux") { Some(USB_IFACE) } else { None };
    let listener = bind_listener(PORT, iface).map_err(|e| format!("bind usb-relay :{PORT}: {e}"))?;
    clear_status();
    publish_dnssd(&model, last_signed, &last_key);

    let mut refresh = interval(Duration::from_secs(3));
    let session_gen = Arc::new(AtomicU64::new(0));
    let mut active_session: Option<(tokio::sync::watch::Sender<bool>, tokio::task::JoinHandle<()>)> = None;

    loop {
        tokio::select! {
            _ = &mut shutdown => break,
            _ = refresh.tick() => {
                let (signed, key) = account_announcement(prefix);
                if signed != last_signed || key != last_key {
                    last_signed = signed;
                    last_key = key;
                    publish_dnssd(&model, last_signed, &last_key);
                }
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, peer)) => {
                        let _ = stream.set_nodelay(true);
                        if let Some((cancel_tx, mut handle)) = active_session.take() {
                            let _ = cancel_tx.send(true);
                            if timeout(Duration::from_secs(2), &mut handle).await.is_err() {
                                handle.abort();
                                let _ = handle.await;
                            }
                        }
                        let my_gen = session_gen.fetch_add(1, Ordering::SeqCst) + 1;
                        let gen_ref = Arc::clone(&session_gen);
                        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
                        let pfx = prefix.to_path_buf();
                        let mdl = model.clone();
                        let handle = tokio::spawn(async move {
                            if let Err(err) = handle_session(stream, peer, &pfx, &mdl, Path::new(STATUS_PATH), cancel_rx).await {
                                eprintln!("gizlet usb-relay: session ended ({peer}): {err}");
                            }
                            if gen_ref.load(Ordering::SeqCst) == my_gen {
                                clear_status();
                            }
                        });
                        active_session = Some((cancel_tx, handle));
                    }
                    Err(err) => {
                        eprintln!("gizlet usb-relay: accept failed: {err}");
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                }
            }
        }
    }

    if let Some((cancel_tx, mut handle)) = active_session.take() {
        let _ = cancel_tx.send(true);
        if timeout(Duration::from_secs(2), &mut handle).await.is_err() {
            handle.abort();
            let _ = handle.await;
        }
    }
    clear_status();
    remove_dnssd();
    Ok(())
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn handle_session(
    stream: TcpStream,
    peer: SocketAddr,
    prefix: &Path,
    model: &str,
    status_path: &Path,
    mut cancel_rx: tokio::sync::watch::Receiver<bool>,
) -> io::Result<()> {
    let (mut read_half, mut write_half) = stream.into_split();

    let first = timeout(HANDSHAKE_TIMEOUT, Frame::read_async(&mut read_half))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "handshake timeout"))??;
    if first.kind != TYPE_HELLO {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "expected HELLO frame"));
    }
    let hello: Hello = serde_json::from_slice(&first.payload)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if hello.v != PROTOCOL_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsupported relay version {}", hello.v),
        ));
    }

    let (mut last_signed, mut last_key) = account_announcement(prefix);
    let mut last_ipv4 = read_iface_ipv4(USB_IFACE);
    let gamepad_dir = status_path.parent().unwrap_or_else(|| Path::new("/run/gizlet"));
    let gamepad_state_path = gamepad_dir.join("usb-gamepad-state.json");
    let gamepad_request_path = gamepad_dir.join("usb-gamepad-request.json");
    let mut last_gamepad_available = crate::usb_gamepad::hid_available();
    let mut last_gamepad_active = crate::usb_gamepad::read_active_from(&gamepad_state_path);
    let ack = HelloAck {
        v: PROTOCOL_VERSION,
        hostname: read_hostname(),
        model: model.to_string(),
        signed_in: last_signed,
        key_prefix: last_key.clone(),
        ipv4: last_ipv4.clone(),
        ipv6_ll: Some(DEFAULT_IPV6_LL.to_string()),
        gamepad_available: last_gamepad_available,
        gamepad_active: last_gamepad_active,
    };
    timeout(HANDSHAKE_TIMEOUT, Frame::hello_ack(&ack)?.write_async(&mut write_half))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "handshake write timeout"))??;

    // Dedicated cancel-safe reader task so tokio::select! never drops a partial
    // Frame::read_async future mid-header or mid-payload. Wrapped in AbortOnDrop
    // so aborting handle_session always cleans up the reader task too.
    let (frame_tx, mut frame_rx) = mpsc::channel::<io::Result<Frame>>(256);
    let _reader_guard = AbortOnDrop(tokio::spawn(async move {
        loop {
            let res = Frame::read_async(&mut read_half).await;
            let stop = res.is_err();
            if frame_tx.send(res).await.is_err() || stop {
                break;
            }
        }
    }));

    // Dedicated bounded writer task with per-frame write deadline so TCP
    // backpressure from a stalled or sleeping desktop never blocks the
    // heartbeat timeout or cancellation loop.
    let (write_tx, mut write_rx) = mpsc::channel::<Frame>(WRITE_QUEUE_CAPACITY);
    let (write_err_tx, mut write_err_rx) = tokio::sync::oneshot::channel::<io::Error>();
    let _writer_guard = AbortOnDrop(tokio::spawn(async move {
        while let Some(frame) = write_rx.recv().await {
            match timeout(WRITE_TIMEOUT, frame.write_async(&mut write_half)).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    let _ = write_err_tx.send(e);
                    return;
                }
                Err(_) => {
                    let _ = write_err_tx.send(io::Error::new(io::ErrorKind::TimedOut, "relay write timeout"));
                    return;
                }
            }
        }
    }));

    fn enqueue_frame(tx: &mpsc::Sender<Frame>, frame: Frame, status: &mut RelayStatus) -> io::Result<()> {
        status.tx_bytes = status.tx_bytes.saturating_add(frame.payload.len() as u64);
        match tx.try_send(frame) {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Full(_)) => {
                Err(io::Error::new(io::ErrorKind::TimedOut, "relay send queue stalled"))
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                Err(io::Error::new(io::ErrorKind::BrokenPipe, "relay writer closed"))
            }
        }
    }

    let awake = Arc::new(crate::remote::awake::Awake::default());
    let _busy = awake.hold();

    let mut status = RelayStatus {
        connected: true,
        host: hello.host,
        os: hello.os,
        sharing: hello.share_internet,
        peer_ip: Some(peer.ip().to_string()),
        rx_bytes: 0,
        tx_bytes: 0,
        gamepad_available: last_gamepad_available,
        gamepad_active: last_gamepad_active,
    };
    let _ = status.write_to(status_path);

    #[cfg(target_os = "linux")]
    let mut tun_dev = if status.sharing {
        match tun::TunDevice::open() {
            Ok(dev) => Some(dev),
            Err(err) => {
                eprintln!("gizlet usb-relay: failed to open tun-usb0: {err}");
                status.sharing = false;
                let _ = status.write_to(status_path);
                None
            }
        }
    } else {
        None
    };

    let mut net_stack = stack::NetStack::new();
    let mut ping_seq: u32 = 1;
    let mut last_seen = BootInstant::now();
    let mut last_status_write = BootInstant::now();
    let mut ping_tick = interval(PING_INTERVAL);
    // Consume the immediate t=0 tick so the first heartbeat goes out after PING_INTERVAL.
    ping_tick.tick().await;
    let mut poll_tick = interval(Duration::from_millis(25));
    let mut gamepad_poll_ticks: u8 = 0;
    let mut gamepad_resync_ticks: u8 = 0;
    #[cfg(target_os = "linux")]
    let mut tun_buf = vec![0u8; 4096];

    let session_result: io::Result<()> = loop {
        #[cfg(target_os = "linux")]
        let tun_read = async {
            match (tun_dev.as_ref(), write_tx.capacity() >= TUN_HEADROOM) {
                (Some(dev), true) => dev.read_packet(&mut tun_buf).await,
                _ => std::future::pending().await,
            }
        };
        #[cfg(not(target_os = "linux"))]
        let tun_read = std::future::pending::<io::Result<usize>>();

        tokio::select! {
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() {
                    break Ok(());
                }
            }
            writer_err = &mut write_err_rx => {
                break Err(writer_err.unwrap_or_else(|_| io::Error::new(io::ErrorKind::BrokenPipe, "relay writer exited")));
            }
            maybe_frame = frame_rx.recv() => {
                let frame = match maybe_frame {
                    Some(Ok(f)) => f,
                    Some(Err(e)) => break Err(e),
                    None => break Ok(()),
                };
                last_seen = BootInstant::now();
                status.rx_bytes = status.rx_bytes.saturating_add(frame.payload.len() as u64);
                match frame.kind {
                    TYPE_PING => {
                        if let Err(e) = enqueue_frame(&write_tx, Frame::pong(frame.stream_id), &mut status) {
                            break Err(e);
                        }
                    }
                    TYPE_PONG => {}
                    TYPE_POLICY_UPDATE => {
                        if let Ok(policy) = serde_json::from_slice::<PolicyUpdate>(&frame.payload) {
                            if let Some(desired_gamepad) = policy.gamepad_mode {
                                if let Err(err) = crate::usb_gamepad::write_request_to(&gamepad_request_path, desired_gamepad) {
                                    eprintln!("gizlet usb-relay: failed to write usb-gamepad request: {err}");
                                }
                                // Re-publish authoritative HelloAck after ~600 ms so desktop reconciles
                                // even if the handheld ignored the request (e.g. during a modal dialog).
                                gamepad_resync_ticks = 24;
                            }
                            if policy.share_internet != status.sharing {
                                status.sharing = policy.share_internet;
                                #[cfg(target_os = "linux")]
                                {
                                    if status.sharing {
                                        if tun_dev.is_none() {
                                            match tun::TunDevice::open() {
                                                Ok(dev) => {
                                                    tun_dev = Some(dev);
                                                    net_stack = stack::NetStack::new();
                                                }
                                                Err(err) => {
                                                    eprintln!("gizlet usb-relay: failed to open tun-usb0: {err}");
                                                    status.sharing = false;
                                                }
                                            }
                                        }
                                    } else {
                                        tun_dev = None;
                                        net_stack = stack::NetStack::new();
                                    }
                                }
                                let _ = status.write_to(status_path);
                                last_status_write = BootInstant::now();
                            }
                        }
                    }
                    _ => {
                        let out_frames = net_stack.handle_frame(frame);
                        let mut write_err = None;
                        for f in out_frames {
                            if let Err(e) = enqueue_frame(&write_tx, f, &mut status) {
                                write_err = Some(e);
                                break;
                            }
                        }
                        if let Some(e) = write_err {
                            break Err(e);
                        }
                        #[cfg(target_os = "linux")]
                        if let Some(dev) = tun_dev.as_ref() {
                            for pkt in net_stack.drain_tx_packets() {
                                let _ = dev.write_packet(&pkt).await;
                            }
                        }
                    }
                }
            }
            pkt_res = tun_read => {
                #[cfg(target_os = "linux")]
                if let Ok(n) = pkt_res {
                    if n > 0 {
                        let out_frames = net_stack.inject_ip_packet(tun_buf[..n].to_vec());
                        let mut write_err = None;
                        for f in out_frames {
                            if let Err(e) = enqueue_frame(&write_tx, f, &mut status) {
                                write_err = Some(e);
                                break;
                            }
                        }
                        if let Some(e) = write_err {
                            break Err(e);
                        }
                        if let Some(dev) = tun_dev.as_ref() {
                            for pkt in net_stack.drain_tx_packets() {
                                let _ = dev.write_packet(&pkt).await;
                            }
                        }
                    }
                }
                #[cfg(not(target_os = "linux"))]
                let _ = pkt_res;
            }
            _ = poll_tick.tick() => {
                if last_seen.elapsed() > IDLE_TIMEOUT {
                    break Err(io::Error::new(io::ErrorKind::TimedOut, "desktop heartbeat timeout"));
                }
                gamepad_poll_ticks = gamepad_poll_ticks.wrapping_add(1);
                let force_gamepad_sync = if gamepad_resync_ticks > 0 {
                    gamepad_resync_ticks -= 1;
                    gamepad_resync_ticks == 0
                } else {
                    false
                };
                if force_gamepad_sync || gamepad_poll_ticks % 10 == 0 {
                    let cur_avail = crate::usb_gamepad::hid_available();
                    let cur_active = crate::usb_gamepad::read_active_from(&gamepad_state_path);
                    if force_gamepad_sync || cur_avail != last_gamepad_available || cur_active != last_gamepad_active {
                        last_gamepad_available = cur_avail;
                        last_gamepad_active = cur_active;
                        status.gamepad_available = cur_avail;
                        status.gamepad_active = cur_active;
                        let _ = status.write_to(status_path);
                        last_status_write = BootInstant::now();
                        let updated = HelloAck {
                            v: PROTOCOL_VERSION,
                            hostname: read_hostname(),
                            model: model.to_string(),
                            signed_in: last_signed,
                            key_prefix: last_key.clone(),
                            ipv4: last_ipv4.clone(),
                            ipv6_ll: Some(DEFAULT_IPV6_LL.to_string()),
                            gamepad_available: last_gamepad_available,
                            gamepad_active: last_gamepad_active,
                        };
                        if let Ok(frame) = Frame::hello_ack(&updated) {
                            if let Err(e) = enqueue_frame(&write_tx, frame, &mut status) {
                                break Err(e);
                            }
                        }
                    }
                }
                if status.sharing && write_tx.capacity() >= TUN_HEADROOM {
                    let out_frames = net_stack.poll();
                    let mut write_err = None;
                    for f in out_frames {
                        if let Err(e) = enqueue_frame(&write_tx, f, &mut status) {
                            write_err = Some(e);
                            break;
                        }
                    }
                    if let Some(e) = write_err {
                        break Err(e);
                    }
                    #[cfg(target_os = "linux")]
                    if let Some(dev) = tun_dev.as_ref() {
                        for pkt in net_stack.drain_tx_packets() {
                            let _ = dev.write_packet(&pkt).await;
                        }
                    }
                }
            }
            _ = ping_tick.tick() => {
                if last_seen.elapsed() > IDLE_TIMEOUT {
                    break Err(io::Error::new(io::ErrorKind::TimedOut, "desktop heartbeat timeout"));
                }
                if let Err(e) = enqueue_frame(&write_tx, Frame::ping(ping_seq), &mut status) {
                    break Err(e);
                }
                ping_seq = ping_seq.wrapping_add(1);
                let (signed, key) = account_announcement(prefix);
                let cur_ipv4 = read_iface_ipv4(USB_IFACE);
                if signed != last_signed || key != last_key || cur_ipv4 != last_ipv4 {
                    let account_changed = signed != last_signed || key != last_key;
                    last_signed = signed;
                    last_key = key;
                    last_ipv4 = cur_ipv4;
                    if account_changed {
                        publish_dnssd(model, last_signed, &last_key);
                    }
                    let updated = HelloAck {
                        v: PROTOCOL_VERSION,
                        hostname: read_hostname(),
                        model: model.to_string(),
                        signed_in: last_signed,
                        key_prefix: last_key.clone(),
                        ipv4: last_ipv4.clone(),
                        ipv6_ll: Some(DEFAULT_IPV6_LL.to_string()),
                        gamepad_available: last_gamepad_available,
                        gamepad_active: last_gamepad_active,
                    };
                    if let Ok(frame) = Frame::hello_ack(&updated) {
                        if let Err(e) = enqueue_frame(&write_tx, frame, &mut status) {
                            break Err(e);
                        }
                    }
                }
                if last_status_write.elapsed() >= Duration::from_secs(5) {
                    let _ = status.write_to(status_path);
                    last_status_write = BootInstant::now();
                }
            }
        }
    };

    session_result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn loopback_handshake_ping_and_policy_update() {
        let listener = bind_listener(0, None).unwrap();
        let addr = listener.local_addr().unwrap();
        let tmp = std::env::temp_dir().join(format!("gizlet-usb-relay-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp);

        let prefix = tmp.clone();
        let status_file = tmp.join("usb-relay.json");
        let status_for_srv = status_file.clone();
        let server = tokio::spawn(async move {
            let (stream, peer) = listener.accept().await.unwrap();
            let (_tx, rx) = tokio::sync::watch::channel(false);
            let _ = handle_session(stream, peer, &prefix, "R36MAX2", &status_for_srv, rx).await;
        });

        let mut client = TcpStream::connect(SocketAddr::new(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), addr.port()))
            .await
            .unwrap();
        let hello = Hello {
            v: PROTOCOL_VERSION,
            host: "Test MacBook".into(),
            os: "macos".into(),
            share_internet: false,
        };
        Frame::hello(&hello).unwrap().write_async(&mut client).await.unwrap();
        let ack_frame = Frame::read_async(&mut client).await.unwrap();
        assert_eq!(ack_frame.kind, proto::TYPE_HELLO_ACK);
        let ack: HelloAck = serde_json::from_slice(&ack_frame.payload).unwrap();
        assert_eq!(ack.v, PROTOCOL_VERSION);
        assert_eq!(ack.model, "R36MAX2");
        assert_eq!(ack.ipv6_ll.as_deref(), Some(DEFAULT_IPV6_LL));

        Frame::ping(99).write_async(&mut client).await.unwrap();
        let pong = loop {
            let frame = Frame::read_async(&mut client).await.unwrap();
            if frame.kind == TYPE_PING {
                Frame::pong(frame.stream_id).write_async(&mut client).await.unwrap();
                continue;
            }
            if frame.kind == TYPE_PONG {
                break frame;
            }
        };
        assert_eq!(pong.kind, TYPE_PONG);
        assert_eq!(pong.stream_id, 99);

        // Sending PolicyUpdate with gamepad_mode writes usb-gamepad-request.json,
        // and updating usb-gamepad-state.json pushes a refreshed HelloAck.
        Frame::policy_update_with_gamepad(false, Some(true))
            .unwrap()
            .write_async(&mut client)
            .await
            .unwrap();
        let req_path = tmp.join("usb-gamepad-request.json");
        let state_path = tmp.join("usb-gamepad-state.json");
        let mut req_seen = false;
        for _ in 0..40 {
            if let Some(req) = crate::usb_gamepad::read_request_from(&req_path) {
                assert!(req.active);
                assert_eq!(req.seq, 1);
                req_seen = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(req_seen, "PolicyUpdate(gamepad_mode=true) must write usb-gamepad-request.json");

        crate::usb_gamepad::write_state_to(&state_path, true).unwrap();
        let updated_ack = timeout(Duration::from_secs(3), async {
            loop {
                let frame = Frame::read_async(&mut client).await.unwrap();
                if frame.kind == TYPE_PING {
                    Frame::pong(frame.stream_id).write_async(&mut client).await.unwrap();
                    continue;
                }
                if frame.kind == proto::TYPE_HELLO_ACK {
                    let parsed: HelloAck = serde_json::from_slice(&frame.payload).unwrap();
                    if parsed.gamepad_active {
                        return parsed;
                    }
                }
            }
        })
        .await
        .expect("HelloAck update with gamepad_active=true");
        assert!(updated_ack.gamepad_active);

        drop(client);
        let _ = timeout(Duration::from_secs(2), server).await;
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
