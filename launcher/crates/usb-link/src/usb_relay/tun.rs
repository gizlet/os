//! Linux TUN interface setup (`tun-usb0`) for the USB reverse network relay.
//!
//! Creates `tun-usb0` (`10.199.0.2/30`, MTU 1400), installs a fallback default
//! route at metric 400 (below Wi-Fi metric 100 and wired DHCP metric 200),
//! points `systemd-resolved` DNS on `tun-usb0` at `10.199.0.1`, and cleans up all
//! routes and DNS rules on drop. Uses a dedicated `tun-` name instead of `tun0`
//! so VPN / Tailscale apps that open `tun0` never collide with USB sharing.

#[cfg(target_os = "linux")]
mod imp {
    use crate::usb_relay::proto::{TUN_ADDR_V4, TUN_DNS_V4, TUN_MTU};
    use std::fs::{File, OpenOptions};
    use std::io::{self, Read, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    use std::process::{Command, Stdio};
    use tokio::io::unix::AsyncFd;

    const TUNSETIFF: libc::c_ulong = 0x400454ca;
    const IFF_TUN: libc::c_short = 0x0001;
    const IFF_NO_PI: libc::c_short = 0x1000;
    const TUN_NAME: &str = "tun-usb0";

    #[repr(C)]
    struct IfReq {
        name: [libc::c_char; libc::IFNAMSIZ],
        flags: libc::c_short,
        _pad: [u8; 22],
    }

    pub struct TunDevice {
        fd: AsyncFd<File>,
    }

    impl TunDevice {
        pub fn open() -> io::Result<Self> {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open("/dev/net/tun")?;

            let mut req = IfReq {
                name: [0; libc::IFNAMSIZ],
                flags: IFF_TUN | IFF_NO_PI,
                _pad: [0; 22],
            };
            for (dst, &src) in req.name.iter_mut().zip(TUN_NAME.as_bytes()) {
                *dst = src as libc::c_char;
            }
            let rc = unsafe { libc::ioctl(file.as_raw_fd(), TUNSETIFF as _, &mut req) };
            if rc < 0 {
                return Err(io::Error::last_os_error());
            }

            let fd = AsyncFd::new(file)?;
            let tun = Self { fd };
            tun.configure()?;
            Ok(tun)
        }

        fn configure(&self) -> io::Result<()> {
            run_ip(&["addr", "replace", &format!("{TUN_ADDR_V4}/30"), "dev", TUN_NAME])?;
            run_ip(&["link", "set", "dev", TUN_NAME, "mtu", &TUN_MTU.to_string(), "up"])?;
            run_ip(&["route", "replace", "default", "dev", TUN_NAME, "metric", "400"])?;
            for args in [
                ["dns", TUN_NAME, &TUN_DNS_V4.to_string()].as_slice(),
                ["domain", TUN_NAME, "~."].as_slice(),
                ["default-route", TUN_NAME, "yes"].as_slice(),
            ] {
                let mut cmd = Command::new("resolvectl");
                cmd.args(args).stdout(Stdio::null()).stderr(Stdio::null());
                let _ = gizlet_base::process::isolate_child(&mut cmd).status();
            }
            Ok(())
        }

        pub async fn read_packet(&self, buf: &mut [u8]) -> io::Result<usize> {
            loop {
                let mut guard = self.fd.readable().await?;
                match guard.try_io(|inner| inner.get_ref().read(buf)) {
                    Ok(result) => return result,
                    Err(_would_block) => continue,
                }
            }
        }

        pub async fn write_packet(&self, pkt: &[u8]) -> io::Result<usize> {
            loop {
                let mut guard = self.fd.writable().await?;
                match guard.try_io(|inner| inner.get_ref().write(pkt)) {
                    Ok(result) => return result,
                    Err(_would_block) => continue,
                }
            }
        }
    }

    impl Drop for TunDevice {
        fn drop(&mut self) {
            let mut rev = Command::new("resolvectl");
            rev.args(["revert", TUN_NAME])
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let _ = gizlet_base::process::isolate_child(&mut rev).status();
            let mut del = Command::new("ip");
            del.args(["route", "del", "default", "dev", TUN_NAME, "metric", "400"])
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let _ = gizlet_base::process::isolate_child(&mut del).status();
        }
    }

    fn run_ip(args: &[&str]) -> io::Result<()> {
        let mut cmd = Command::new("ip");
        cmd.args(args);
        let out = gizlet_base::process::isolate_child(&mut cmd).output()?;
        if out.status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "ip {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            )))
        }
    }
}

#[cfg(target_os = "linux")]
pub use imp::TunDevice;
