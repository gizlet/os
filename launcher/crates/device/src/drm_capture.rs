//! Shared non-master DRM/KMS framebuffer capture and pixel unpacking.
//!
//! Single source of truth for DRM `GETFB2` / `PRIME_HANDLE_TO_FD` / `GEM_CLOSE` /
//! `DMA_BUF_IOCTL_SYNC` UAPI structs (shared with `gizlet-cast`) and one-shot
//! linear scanout readback into packed RGB24 (`capture_active_rgb`) for system
//! screenshots.
//!
//! `/dev/gizlet-osd` lives on a kernel-private overlay plane invisible to DRM KMS,
//! so captures taken while the FN menu or OSD capsule is visible always contain the
//! clean underlying application frame.

use std::fmt;

/// Constructs a little-endian DRM FourCC code.
pub const fn fourcc(a: u8, b: u8, c: u8, d: u8) -> u32 {
    (a as u32) | ((b as u32) << 8) | ((c as u32) << 16) | ((d as u32) << 24)
}

pub const DRM_FORMAT_XRGB8888: u32 = fourcc(b'X', b'R', b'2', b'4');
pub const DRM_FORMAT_ARGB8888: u32 = fourcc(b'A', b'R', b'2', b'4');
pub const DRM_FORMAT_XBGR8888: u32 = fourcc(b'X', b'B', b'2', b'4');
pub const DRM_FORMAT_ABGR8888: u32 = fourcc(b'A', b'B', b'2', b'4');
pub const DRM_FORMAT_RGB565: u32 = fourcc(b'R', b'G', b'1', b'6');

/// Supported linear DRM scanout pixel formats for RGB24 capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelFormat {
    /// Little-endian `[B, G, R, X/A]` (`XR24` / `AR24`).
    Bgrx8888,
    /// Little-endian `[R, G, B, X/A]` (`XB24` / `AB24`).
    Rgbx8888,
    /// Little-endian 16-bit RGB565 (`RG16`).
    Rgb565,
}

impl PixelFormat {
    pub fn from_fourcc(code: u32) -> Option<Self> {
        match code {
            DRM_FORMAT_XRGB8888 | DRM_FORMAT_ARGB8888 => Some(Self::Bgrx8888),
            DRM_FORMAT_XBGR8888 | DRM_FORMAT_ABGR8888 => Some(Self::Rgbx8888),
            DRM_FORMAT_RGB565 => Some(Self::Rgb565),
            _ => None,
        }
    }

    pub const fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Bgrx8888 | Self::Rgbx8888 => 4,
            Self::Rgb565 => 2,
        }
    }
}

/// Formats a DRM FourCC code as printable ASCII (or hex fallback) for diagnostics.
pub fn format_fourcc(code: u32) -> String {
    let bytes = code.to_le_bytes();
    if bytes.iter().all(|&b| b.is_ascii_graphic() || b == b' ') {
        String::from_utf8_lossy(&bytes).into_owned()
    } else {
        format!("0x{code:08x}")
    }
}

/// One captured RGB24 scanout frame (upright logical pixels, packed 3 bytes/pixel).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}

/// Typed capture failures so UI layers can surface clear user messages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptureError {
    Unavailable(String),
    NoActiveFrame,
    UnsupportedFormat { fourcc: u32, modifier: u64 },
    Io(String),
}

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(msg) => write!(f, "DRM capture unavailable: {msg}"),
            Self::NoActiveFrame => write!(f, "no active display frame"),
            Self::UnsupportedFormat { fourcc, modifier } => write!(
                f,
                "unsupported display format {} (modifier 0x{modifier:x})",
                format_fourcc(*fourcc)
            ),
            Self::Io(msg) => write!(f, "DRM capture failed: {msg}"),
        }
    }
}

impl std::error::Error for CaptureError {}

#[cfg(target_arch = "aarch64")]
#[inline]
unsafe fn unpack_bgrx_row_neon(src: &[u8], dst: &mut [u8], width: usize) {
    use std::arch::aarch64::*;
    let mut x = 0usize;
    let s_ptr = src.as_ptr();
    let d_ptr = dst.as_mut_ptr();
    while x + 16 <= width {
        // De-interleave 16 pixels of [B, G, R, X] -> store 16 pixels of [R, G, B].
        let bgra = vld4q_u8(s_ptr.add(x * 4));
        let rgb = uint8x16x3_t(bgra.2, bgra.1, bgra.0);
        vst3q_u8(d_ptr.add(x * 3), rgb);
        x += 16;
    }
    while x < width {
        let s = x * 4;
        let d = x * 3;
        *d_ptr.add(d) = *s_ptr.add(s + 2);
        *d_ptr.add(d + 1) = *s_ptr.add(s + 1);
        *d_ptr.add(d + 2) = *s_ptr.add(s);
        x += 1;
    }
}

#[cfg(target_arch = "aarch64")]
#[inline]
unsafe fn unpack_rgbx_row_neon(src: &[u8], dst: &mut [u8], width: usize) {
    use std::arch::aarch64::*;
    let mut x = 0usize;
    let s_ptr = src.as_ptr();
    let d_ptr = dst.as_mut_ptr();
    while x + 16 <= width {
        let rgba = vld4q_u8(s_ptr.add(x * 4));
        let rgb = uint8x16x3_t(rgba.0, rgba.1, rgba.2);
        vst3q_u8(d_ptr.add(x * 3), rgb);
        x += 16;
    }
    while x < width {
        let s = x * 4;
        let d = x * 3;
        *d_ptr.add(d) = *s_ptr.add(s);
        *d_ptr.add(d + 1) = *s_ptr.add(s + 1);
        *d_ptr.add(d + 2) = *s_ptr.add(s + 2);
        x += 1;
    }
}

/// Unpacks one scanline of `format` (`width` pixels) into packed RGB24 (`width * 3` bytes).
pub fn unpack_row_to_rgb(format: PixelFormat, src: &[u8], dst: &mut [u8], width: usize) {
    let bpp = format.bytes_per_pixel();
    let src_need = width.checked_mul(bpp).expect("unpack_row_to_rgb src length overflow");
    let dst_need = width.checked_mul(3).expect("unpack_row_to_rgb dst length overflow");
    assert!(src.len() >= src_need, "unpack_row_to_rgb src buffer too small ({} < {src_need})", src.len());
    assert!(dst.len() >= dst_need, "unpack_row_to_rgb dst buffer too small ({} < {dst_need})", dst.len());
    match format {
        PixelFormat::Bgrx8888 => {
            #[cfg(target_arch = "aarch64")]
            unsafe {
                unpack_bgrx_row_neon(src, dst, width);
            }
            #[cfg(not(target_arch = "aarch64"))]
            {
                for x in 0..width {
                    let s = x * 4;
                    let d = x * 3;
                    dst[d] = src[s + 2];
                    dst[d + 1] = src[s + 1];
                    dst[d + 2] = src[s];
                }
            }
        }
        PixelFormat::Rgbx8888 => {
            #[cfg(target_arch = "aarch64")]
            unsafe {
                unpack_rgbx_row_neon(src, dst, width);
            }
            #[cfg(not(target_arch = "aarch64"))]
            {
                for x in 0..width {
                    let s = x * 4;
                    let d = x * 3;
                    dst[d] = src[s];
                    dst[d + 1] = src[s + 1];
                    dst[d + 2] = src[s + 2];
                }
            }
        }
        PixelFormat::Rgb565 => {
            for x in 0..width {
                let s = x * 2;
                let d = x * 3;
                let px = u16::from_le_bytes([src[s], src[s + 1]]);
                let r5 = ((px >> 11) & 0x1f) as u8;
                let g6 = ((px >> 5) & 0x3f) as u8;
                let b5 = (px & 0x1f) as u8;
                dst[d] = (r5 << 3) | (r5 >> 2);
                dst[d + 1] = (g6 << 2) | (g6 >> 4);
                dst[d + 2] = (b5 << 3) | (b5 >> 2);
            }
        }
    }
}

/// Unpacks a full strided linear framebuffer starting at `offset` into packed RGB24.
pub fn unpack_linear_frame(
    format: PixelFormat,
    buf: &[u8],
    width: u32,
    height: u32,
    pitch: usize,
    offset: usize,
) -> Result<CapturedFrame, CaptureError> {
    if width == 0 || height == 0 || width > 4096 || height > 4096 {
        return Err(CaptureError::Io(format!("invalid framebuffer dimensions {width}x{height}")));
    }
    let w = width as usize;
    let h = height as usize;
    let row_src = w
        .checked_mul(format.bytes_per_pixel())
        .ok_or_else(|| CaptureError::Io("row stride overflow".into()))?;
    if pitch < row_src {
        return Err(CaptureError::Io(format!("pitch {pitch} smaller than row bytes {row_src}")));
    }
    let needed = (h - 1)
        .checked_mul(pitch)
        .and_then(|v| v.checked_add(row_src))
        .and_then(|v| v.checked_add(offset))
        .ok_or_else(|| CaptureError::Io("framebuffer size overflow".into()))?;
    if buf.len() < needed {
        return Err(CaptureError::Io(format!(
            "framebuffer mapping too small ({} < {needed})",
            buf.len()
        )));
    }
    let row_dst = w * 3;
    let mut rgb = vec![0u8; row_dst * h];
    for y in 0..h {
        let s0 = offset + y * pitch;
        let d0 = y * row_dst;
        unpack_row_to_rgb(format, &buf[s0..s0 + row_src], &mut rgb[d0..d0 + row_dst], w);
    }
    Ok(CapturedFrame { width, height, rgb })
}

#[cfg(target_os = "linux")]
pub mod linux {
    use super::*;
    use crate::drm::{self, ioctl_ptr, iow, iowr, DrmModeGetPlane, DRM_IOCTL_MODE_GETPLANE};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::path::Path;

    // Capture-specific DRM ioctls (`'d' = 0x64`)
    pub const DRM_IOCTL_GEM_CLOSE: libc::c_ulong = iow::<DrmGemClose>(b'd', 0x09);
    pub const DRM_IOCTL_PRIME_HANDLE_TO_FD: libc::c_ulong = iowr::<DrmPrimeHandle>(b'd', 0x2d);
    pub const DRM_IOCTL_MODE_GETFB2: libc::c_ulong = iowr::<DrmModeFbCmd2>(b'd', 0xce);
    pub const DRM_CLOEXEC: u32 = libc::O_CLOEXEC as u32;
    pub const DRM_MODE_FB_MODIFIERS: u32 = 1 << 1;

    // DMA-BUF sync ioctl (`'b' = 0x62`)
    pub const DMA_BUF_IOCTL_SYNC: libc::c_ulong = iow::<DmaBufSync>(b'b', 0x00);
    pub const DMA_BUF_SYNC_READ: u64 = 1 << 0;
    pub const DMA_BUF_SYNC_START: u64 = 0 << 2;
    pub const DMA_BUF_SYNC_END: u64 = 1 << 2;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct DrmGemClose {
        pub handle: u32,
        pub pad: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct DrmPrimeHandle {
        pub handle: u32,
        pub flags: u32,
        pub fd: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct DrmModeFbCmd2 {
        pub fb_id: u32,
        pub width: u32,
        pub height: u32,
        pub pixel_format: u32,
        pub flags: u32,
        pub handles: [u32; 4],
        pub pitches: [u32; 4],
        pub offsets: [u32; 4],
        pub modifier: [u64; 4],
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct DmaBufSync {
        pub flags: u64,
    }

    // Kernel UAPI ABI layout assertions matching <drm/drm.h>, <drm/drm_mode.h>, <linux/dma-buf.h>.
    const _: () = assert!(std::mem::size_of::<DrmGemClose>() == 8);
    const _: () = assert!(std::mem::size_of::<DrmPrimeHandle>() == 12);
    const _: () = assert!(std::mem::size_of::<DrmModeFbCmd2>() == 104);
    const _: () = assert!(std::mem::size_of::<DmaBufSync>() == 8);

    /// RAII guard closing unique non-zero GEM handles returned by `GETFB2`.
    pub struct GemHandles {
        pub drm_fd: RawFd,
        pub handles: [u32; 4],
    }

    impl Drop for GemHandles {
        fn drop(&mut self) {
            for i in 0..4 {
                let h = self.handles[i];
                if h != 0 && !self.handles[..i].contains(&h) {
                    let mut gc = DrmGemClose { handle: h, pad: 0 };
                    let _ = unsafe { ioctl_ptr(self.drm_fd, DRM_IOCTL_GEM_CLOSE, &mut gc) };
                }
            }
        }
    }

    struct MappedBuf {
        ptr: *mut libc::c_void,
        len: usize,
    }

    impl MappedBuf {
        fn as_slice(&self) -> &[u8] {
            // SAFETY: `ptr` was mapped with PROT_READ for `len` bytes and remains valid until Drop.
            unsafe { std::slice::from_raw_parts(self.ptr as *const u8, self.len) }
        }
    }

    impl Drop for MappedBuf {
        fn drop(&mut self) {
            if !self.ptr.is_null() && self.len > 0 {
                unsafe {
                    libc::munmap(self.ptr, self.len);
                }
            }
        }
    }

    struct DmaBufReadGuard {
        fd: RawFd,
    }

    impl Drop for DmaBufReadGuard {
        fn drop(&mut self) {
            let mut end = DmaBufSync { flags: DMA_BUF_SYNC_END | DMA_BUF_SYNC_READ };
            let _ = unsafe { ioctl_ptr(self.fd, DMA_BUF_IOCTL_SYNC, &mut end) };
        }
    }

    /// Captures the currently scanned-out active primary framebuffer as packed RGB24.
    ///
    /// Opens the active KMS card non-master, reads the linear DMA-BUF into owned RGB24
    /// memory, and immediately releases all DRM / GEM / DMA-BUF / mmap resources.
    pub fn capture_active_rgb() -> Result<CapturedFrame, CaptureError> {
        capture_active_rgb_from(Path::new("/dev/dri"))
    }

    pub fn capture_active_rgb_from(dri_dir: &Path) -> Result<CapturedFrame, CaptureError> {
        let card = drm::open_kms_card(dri_dir).map_err(CaptureError::Unavailable)?;
        let drm_fd = card.fd.as_raw_fd();
        let mut unsupported: Option<CaptureError> = None;

        for &plane_id in &card.plane_ids {
            let mut plane = DrmModeGetPlane { plane_id, ..Default::default() };
            if unsafe { ioctl_ptr(drm_fd, DRM_IOCTL_MODE_GETPLANE, &mut plane) }.is_err() {
                continue;
            }
            if plane.fb_id == 0 || plane.crtc_id == 0 {
                continue;
            }

            let mut fb = DrmModeFbCmd2 { fb_id: plane.fb_id, ..Default::default() };
            if let Err(err) = unsafe { ioctl_ptr(drm_fd, DRM_IOCTL_MODE_GETFB2, &mut fb) } {
                return Err(CaptureError::Io(format!("DRM_IOCTL_MODE_GETFB2 failed (errno {err})")));
            }
            let _handles = GemHandles { drm_fd, handles: fb.handles };
            if fb.handles[0] == 0 {
                continue;
            }

            let modifier = if (fb.flags & DRM_MODE_FB_MODIFIERS) != 0 {
                fb.modifier[0]
            } else {
                0
            };
            let Some(fmt) = PixelFormat::from_fourcc(fb.pixel_format) else {
                unsupported.get_or_insert(CaptureError::UnsupportedFormat {
                    fourcc: fb.pixel_format,
                    modifier,
                });
                continue;
            };
            if modifier != 0 {
                unsupported.get_or_insert(CaptureError::UnsupportedFormat {
                    fourcc: fb.pixel_format,
                    modifier,
                });
                continue;
            }

            let mut prime = DrmPrimeHandle {
                handle: fb.handles[0],
                flags: DRM_CLOEXEC,
                fd: -1,
            };
            if let Err(err) = unsafe { ioctl_ptr(drm_fd, DRM_IOCTL_PRIME_HANDLE_TO_FD, &mut prime) } {
                return Err(CaptureError::Io(format!("PRIME_HANDLE_TO_FD failed (errno {err})")));
            }
            if prime.fd < 0 {
                return Err(CaptureError::Io("PRIME_HANDLE_TO_FD returned invalid fd".into()));
            }
            let dmabuf = unsafe { OwnedFd::from_raw_fd(prime.fd) };

            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            if unsafe { libc::fstat(dmabuf.as_raw_fd(), &mut st) } != 0 || st.st_size <= 0 {
                return Err(CaptureError::Io("fstat on DMA-BUF failed".into()));
            }
            let map_len = st.st_size as usize;

            let offset = fb.offsets[0] as usize;
            let pitch = fb.pitches[0] as usize;
            let needed = (fb.height as usize)
                .checked_sub(1)
                .and_then(|rows| rows.checked_mul(pitch))
                .and_then(|v| v.checked_add((fb.width as usize).checked_mul(fmt.bytes_per_pixel())?))
                .and_then(|v| v.checked_add(offset))
                .ok_or_else(|| CaptureError::Io("framebuffer size overflow".into()))?;
            if map_len < needed {
                return Err(CaptureError::Io(format!(
                    "DMA-BUF size {map_len} smaller than framebuffer {needed}"
                )));
            }

            let ptr = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    map_len,
                    libc::PROT_READ,
                    libc::MAP_SHARED,
                    dmabuf.as_raw_fd(),
                    0,
                )
            };
            if ptr == libc::MAP_FAILED {
                return Err(CaptureError::Io(format!(
                    "mmap on DMA-BUF failed: {}",
                    std::io::Error::last_os_error()
                )));
            }
            let mapped = MappedBuf { ptr, len: map_len };

            let mut start = DmaBufSync { flags: DMA_BUF_SYNC_START | DMA_BUF_SYNC_READ };
            let _ = unsafe { ioctl_ptr(dmabuf.as_raw_fd(), DMA_BUF_IOCTL_SYNC, &mut start) };
            let _sync_guard = DmaBufReadGuard { fd: dmabuf.as_raw_fd() };

            return unpack_linear_frame(fmt, mapped.as_slice(), fb.width, fb.height, pitch, offset);
        }

        Err(unsupported.unwrap_or(CaptureError::NoActiveFrame))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unpacks_bgrx_rgbx_and_rgb565_with_pitch_and_offset() {
        // 35 pixels wide exercises both the 16-pixel NEON loop (x2) and 3-pixel scalar tail on aarch64.
        let w = 35usize;
        let h = 3usize;
        let offset = 16usize;

        // XR24 / AR24 (B, G, R, X)
        let pitch_32 = w * 4 + 12;
        let mut buf32 = vec![0xaa; offset + pitch_32 * h];
        for y in 0..h {
            for x in 0..w {
                let p = offset + y * pitch_32 + x * 4;
                buf32[p] = (x * 5 + y) as u8;       // B
                buf32[p + 1] = (x * 3 + 17) as u8;  // G
                buf32[p + 2] = (y * 40 + x) as u8;  // R
                buf32[p + 3] = 0xff;
            }
        }
        let frame = unpack_linear_frame(PixelFormat::Bgrx8888, &buf32, w as u32, h as u32, pitch_32, offset).unwrap();
        assert_eq!((frame.width, frame.height), (w as u32, h as u32));
        for y in 0..h {
            for x in 0..w {
                let d = (y * w + x) * 3;
                assert_eq!(frame.rgb[d], (y * 40 + x) as u8);
                assert_eq!(frame.rgb[d + 1], (x * 3 + 17) as u8);
                assert_eq!(frame.rgb[d + 2], (x * 5 + y) as u8);
            }
        }

        // XB24 / AB24 (R, G, B, X)
        let frame_rgbx = unpack_linear_frame(PixelFormat::Rgbx8888, &buf32, w as u32, h as u32, pitch_32, offset).unwrap();
        for y in 0..h {
            for x in 0..w {
                let d = (y * w + x) * 3;
                assert_eq!(frame_rgbx.rgb[d], (x * 5 + y) as u8);
                assert_eq!(frame_rgbx.rgb[d + 1], (x * 3 + 17) as u8);
                assert_eq!(frame_rgbx.rgb[d + 2], (y * 40 + x) as u8);
            }
        }

        // RG16 (RGB565): pure red (0xF800), pure green (0x07E0), pure blue (0x001F), pure white (0xFFFF)
        let mut buf16 = vec![0u8; 8];
        for (i, px) in [0xf800u16, 0x07e0, 0x001f, 0xffff].into_iter().enumerate() {
            buf16[i * 2..i * 2 + 2].copy_from_slice(&px.to_le_bytes());
        }
        let f16 = unpack_linear_frame(PixelFormat::Rgb565, &buf16, 4, 1, 8, 0).unwrap();
        assert_eq!(f16.rgb, vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255]);
    }

    #[test]
    fn recognizes_supported_fourccs_and_rejects_yuv() {
        assert_eq!(PixelFormat::from_fourcc(DRM_FORMAT_XRGB8888), Some(PixelFormat::Bgrx8888));
        assert_eq!(PixelFormat::from_fourcc(DRM_FORMAT_ARGB8888), Some(PixelFormat::Bgrx8888));
        assert_eq!(PixelFormat::from_fourcc(DRM_FORMAT_XBGR8888), Some(PixelFormat::Rgbx8888));
        assert_eq!(PixelFormat::from_fourcc(DRM_FORMAT_ABGR8888), Some(PixelFormat::Rgbx8888));
        assert_eq!(PixelFormat::from_fourcc(DRM_FORMAT_RGB565), Some(PixelFormat::Rgb565));
        assert_eq!(PixelFormat::from_fourcc(fourcc(b'N', b'V', b'1', b'2')), None);
        assert_eq!(format_fourcc(fourcc(b'N', b'V', b'1', b'2')), "NV12");
    }

    #[test]
    fn rejects_undersized_mapping_or_pitch() {
        let small = vec![0u8; 10];
        assert!(unpack_linear_frame(PixelFormat::Bgrx8888, &small, 4, 4, 16, 0).is_err());
        assert!(unpack_linear_frame(PixelFormat::Bgrx8888, &vec![0u8; 64], 4, 4, 12, 0).is_err());
    }
}
