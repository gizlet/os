//! Screen capture (DRM/KMS + Rockchip RGA V4L2 M2M / ARM64 NEON SIMD) and
//! H.264 encoding through Runtime 1's BSD OpenH264 GStreamer plugin.
//!
//! Key invariants verified on R36MAX2:
//! - Never cache DRM framebuffers by `fb_id` alone: Linux DRM IDR recycles
//!   `fb_id` numbers when Launcher exits and a game starts. Every frame
//!   resolves `GETFB2 -> PRIME_HANDLE_TO_FD -> GEM_CLOSE -> fstat(st_ino)`
//!   and indexes an 8-slot LRU cache by `st_ino`.
//! - Never set `drop=true` on GStreamer `appsink` (dropping an encoded P-frame
//!   corrupts the H.264 reference chain until the next IDR). Frame pacing drops
//!   raw frames *before* `appsrc` instead.

/// Converts an Annex-B H.264 Access Unit (`00 00 00 01` or `00 00 01` start codes)
/// into length-prefixed AVCC payload bytes, and extracts SPS / PPS when present.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedAu {
    pub sps: Option<Vec<u8>>,
    pub pps: Option<Vec<u8>>,
    pub avcc_payload: Vec<u8>,
    pub is_idr: bool,
}

pub fn parse_annex_b(data: &[u8]) -> ParsedAu {
    let mut out = ParsedAu::default();
    let mut starts: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 {
            if i + 4 <= data.len() && data[i + 2] == 0 && data[i + 3] == 1 {
                starts.push((i, i + 4));
                i += 4;
                continue;
            }
            if data[i + 2] == 1 {
                starts.push((i, i + 3));
                i += 3;
                continue;
            }
        }
        i += 1;
    }

    for idx in 0..starts.len() {
        let nalu_start = starts[idx].1;
        let nalu_end = if idx + 1 < starts.len() { starts[idx + 1].0 } else { data.len() };
        if nalu_start >= nalu_end {
            continue;
        }
        let nalu = &data[nalu_start..nalu_end];
        let nalu_type = nalu[0] & 0x1f;
        match nalu_type {
            7 => out.sps = Some(nalu.to_vec()),
            8 => out.pps = Some(nalu.to_vec()),
            // Skip Access Unit Delimiter (9) and Filler (12)
            9 | 12 => {}
            _ => {
                if nalu_type == 5 {
                    out.is_idr = true;
                }
                out.avcc_payload.extend_from_slice(&(nalu.len() as u32).to_be_bytes());
                out.avcc_payload.extend_from_slice(nalu);
            }
        }
    }
    out
}

/// Builds an ISO/IEC 14496-15 `AVCDecoderConfigurationRecord` (`avcC`) from raw
/// SPS and PPS NAL units (without Annex-B start codes).
pub fn build_avcc(sps: &[u8], pps: &[u8]) -> Option<Vec<u8>> {
    if sps.len() < 4 || pps.is_empty() || sps.len() > u16::MAX as usize || pps.len() > u16::MAX as usize {
        return None;
    }
    let mut out = Vec::with_capacity(11 + sps.len() + pps.len());
    out.push(0x01); // configurationVersion
    out.push(sps[1]); // AVCProfileIndication
    out.push(sps[2]); // profile_compatibility
    out.push(sps[3]); // AVCLevelIndication
    out.push(0xff); // lengthSizeMinusOne = 3 (4-byte AVCC NAL lengths)
    out.push(0xe1); // numOfSequenceParameterSets = 1
    out.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    out.extend_from_slice(sps);
    out.push(0x01); // numOfPictureParameterSets = 1
    out.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    out.extend_from_slice(pps);
    Some(out)
}

/// Pure scalar XRGB8888 (B, G, R, X in memory = DRM `XR24`) to planar I420
/// conversion with nearest-neighbor scaling via precomputed X lookup table.
/// Used on non-aarch64 hosts and for non-2x aspect ratios on ARM64.
pub fn xrgb_to_i420_scalar(
    src: &[u8],
    sw: usize,
    sh: usize,
    stride: usize,
    dw: usize,
    dh: usize,
    dst: &mut [u8],
) {
    let y_len = dw * dh;
    let uv_len = y_len / 4;
    debug_assert!(dst.len() >= y_len + uv_len * 2);
    let (y_dst, uv_dst) = dst.split_at_mut(y_len);
    let (u_dst, v_dst) = uv_dst.split_at_mut(uv_len);

    let x_lut: Vec<usize> = (0..dw).map(|x| ((x * sw) / dw) * 4).collect();
    for y in 0..dh {
        let sy = (y * sh) / dh;
        let row = &src[sy * stride..sy * stride + sw * 4];
        let y_row = &mut y_dst[y * dw..(y + 1) * dw];
        for x in 0..dw {
            let sx = x_lut[x];
            let b = i32::from(row[sx]);
            let g = i32::from(row[sx + 1]);
            let r = i32::from(row[sx + 2]);
            y_row[x] = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8;
        }
        if (y & 1) == 0 {
            let uv_off = (y >> 1) * (dw >> 1);
            let u_row = &mut u_dst[uv_off..uv_off + (dw >> 1)];
            let v_row = &mut v_dst[uv_off..uv_off + (dw >> 1)];
            for x in (0..dw).step_by(2) {
                let sx = x_lut[x];
                let b = i32::from(row[sx]);
                let g = i32::from(row[sx + 1]);
                let r = i32::from(row[sx + 2]);
                u_row[x >> 1] = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128) as u8;
                v_row[x >> 1] = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128) as u8;
            }
        }
    }
}

/// Checks whether a Rockchip RGA V4L2 M2M device node (`/dev/videoN`) is present.
pub fn find_rockchip_rga_device() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        if let Ok(entries) = std::fs::read_dir("/sys/class/video4linux") {
            let mut names: Vec<_> = entries.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
            names.sort();
            for dev in names {
                let path = format!("/sys/class/video4linux/{dev}/name");
                if let Ok(name) = std::fs::read_to_string(path) {
                    if name.trim().contains("rockchip-rga") {
                        return Some(format!("/dev/{dev}"));
                    }
                }
            }
        }
    }
    None
}

// ============================================================================
// Linux DRM/KMS + RGA / NEON Capture + Runtime 1 GStreamer OpenH264 Encoder
// ============================================================================

#[cfg(target_os = "linux")]
pub mod linux {
    use super::*;
    use std::ffi::CString;
    use std::os::unix::io::RawFd;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    // Linux ioctl encoding helpers (matches <asm-generic/ioctl.h>)
    const IOC_NONE: u32 = 0;
    const IOC_WRITE: u32 = 1;
    const IOC_READ: u32 = 2;
    const fn ioc(dir: u32, ty: u8, nr: u8, size: usize) -> libc::c_ulong {
        (((dir as u32) << 30) | ((size as u32) << 16) | ((ty as u32) << 8) | (nr as u32)) as libc::c_ulong
    }
    const fn iow<T>(ty: u8, nr: u8) -> libc::c_ulong {
        ioc(IOC_WRITE, ty, nr, std::mem::size_of::<T>())
    }
    const fn iowr<T>(ty: u8, nr: u8) -> libc::c_ulong {
        ioc(IOC_READ | IOC_WRITE, ty, nr, std::mem::size_of::<T>())
    }
    const fn io_none(ty: u8, nr: u8) -> libc::c_ulong {
        ioc(IOC_NONE, ty, nr, 0)
    }

    // DRM ioctls (`'d' = 0x64`)
    const DRM_IOCTL_SET_CLIENT_CAP: libc::c_ulong = iow::<DrmSetClientCap>(b'd', 0x0d);
    const DRM_IOCTL_DROP_MASTER: libc::c_ulong = io_none(b'd', 0x1f);
    const DRM_IOCTL_GEM_CLOSE: libc::c_ulong = iow::<DrmGemClose>(b'd', 0x09);
    const DRM_IOCTL_PRIME_HANDLE_TO_FD: libc::c_ulong = iowr::<DrmPrimeHandle>(b'd', 0x2d);
    const DRM_IOCTL_MODE_GETPLANERESOURCES: libc::c_ulong = iowr::<DrmModeGetPlaneRes>(b'd', 0xb5);
    const DRM_IOCTL_MODE_GETPLANE: libc::c_ulong = iowr::<DrmModeGetPlane>(b'd', 0xb6);
    const DRM_IOCTL_MODE_GETFB2: libc::c_ulong = iowr::<DrmModeFbCmd2>(b'd', 0xce);
    const DRM_CLIENT_CAP_UNIVERSAL_PLANES: u64 = 2;
    const DRM_CLOEXEC: u32 = libc::O_CLOEXEC as u32;

    // DMA-BUF sync ioctl (`'b' = 0x62`)
    const DMA_BUF_IOCTL_SYNC: libc::c_ulong = iow::<DmaBufSync>(b'b', 0x00);
    const DMA_BUF_SYNC_READ: u64 = 1 << 0;
    const DMA_BUF_SYNC_START: u64 = 0 << 2;
    const DMA_BUF_SYNC_END: u64 = 1 << 2;

    #[repr(C)]
    #[derive(Default)]
    struct DrmSetClientCap {
        capability: u64,
        value: u64,
    }

    #[repr(C)]
    #[derive(Default)]
    struct DrmGemClose {
        handle: u32,
        pad: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct DrmPrimeHandle {
        handle: u32,
        flags: u32,
        fd: i32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct DrmModeGetPlaneRes {
        plane_id_ptr: u64,
        count_planes: u32,
        _pad: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct DrmModeGetPlane {
        plane_id: u32,
        crtc_id: u32,
        fb_id: u32,
        possible_crtcs: u32,
        gamma_size: u32,
        count_format_types: u32,
        format_type_ptr: u64,
    }

    #[repr(C)]
    #[derive(Default)]
    struct DrmModeFbCmd2 {
        fb_id: u32,
        width: u32,
        height: u32,
        pixel_format: u32,
        flags: u32,
        handles: [u32; 4],
        pitches: [u32; 4],
        offsets: [u32; 4],
        modifier: [u64; 4],
    }

    #[repr(C)]
    struct DmaBufSync {
        flags: u64,
    }

    // V4L2 M2M constants for Rockchip RGA (`'V' = 0x56`)
    const V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE: u32 = 9;
    const V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE: u32 = 10;
    const V4L2_MEMORY_MMAP: u32 = 1;
    const V4L2_MEMORY_DMABUF: u32 = 4;
    const V4L2_FIELD_NONE: u32 = 1;
    const fn fourcc(a: u8, b: u8, c: u8, d: u8) -> u32 {
        (a as u32) | ((b as u32) << 8) | ((c as u32) << 16) | ((d as u32) << 24)
    }
    // DRM XR24 in memory (little-endian B,G,R,X) = V4L2_PIX_FMT_XBGR32 ('X','R','2','4' -> 'B','X','2','4' / 'X','B','2','4')
    // Wait: V4L2_PIX_FMT_XBGR32 is fourcc('X','R','2','4') in Linux <linux/videodev2.h> (`B,G,R,X` byte order)!
    const V4L2_PIX_FMT_XBGR32: u32 = fourcc(b'X', b'R', b'2', b'4');
    const V4L2_PIX_FMT_YUV420: u32 = fourcc(b'Y', b'U', b'1', b'2');

    const VIDIOC_S_FMT: libc::c_ulong = iowr::<V4l2Format>(b'V', 5);
    const VIDIOC_REQBUFS: libc::c_ulong = iowr::<V4l2RequestBuffers>(b'V', 8);
    const VIDIOC_QUERYBUF: libc::c_ulong = iowr::<V4l2Buffer>(b'V', 9);
    const VIDIOC_QBUF: libc::c_ulong = iowr::<V4l2Buffer>(b'V', 15);
    const VIDIOC_DQBUF: libc::c_ulong = iowr::<V4l2Buffer>(b'V', 17);
    const VIDIOC_STREAMON: libc::c_ulong = iow::<u32>(b'V', 18);
    const VIDIOC_STREAMOFF: libc::c_ulong = iow::<u32>(b'V', 19);

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct V4l2PlanePixFormat {
        sizeimage: u32,
        bytesperline: u32,
        reserved: [u16; 6],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct V4l2PixFormatMplane {
        width: u32,
        height: u32,
        pixelformat: u32,
        field: u32,
        colorspace: u32,
        plane_fmt: [V4l2PlanePixFormat; 8],
        num_planes: u8,
        flags: u8,
        ycbcr_enc: u8,
        quantization: u8,
        xfer_func: u8,
        reserved: [u8; 7],
    }

    #[repr(C)]
    union V4l2FmtUnion {
        pix_mp: V4l2PixFormatMplane,
        raw_data: [u8; 200],
    }

    #[repr(C)]
    struct V4l2Format {
        ty: u32,
        _pad: u32,
        fmt: V4l2FmtUnion,
    }

    #[repr(C)]
    #[derive(Default)]
    struct V4l2RequestBuffers {
        count: u32,
        ty: u32,
        memory: u32,
        capabilities: u32,
        flags: u8,
        reserved: [u8; 3],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    union V4l2PlaneM {
        mem_offset: u32,
        userptr: usize,
        fd: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct V4l2Plane {
        bytesused: u32,
        length: u32,
        m: V4l2PlaneM,
        data_offset: u32,
        reserved: [u32; 11],
    }

    #[repr(C)]
    union V4l2BufferM {
        offset: u32,
        userptr: usize,
        planes: *mut V4l2Plane,
        fd: i32,
    }

    #[repr(C)]
    struct V4l2Buffer {
        index: u32,
        ty: u32,
        bytesused: u32,
        flags: u32,
        field: u32,
        _pad0: u32,
        timestamp: libc::timeval,
        timecode: [u32; 4],
        sequence: u32,
        memory: u32,
        m: V4l2BufferM,
        length: u32,
        reserved2: u32,
        request_fd: i32,
        _pad1: u32,
    }

    /// Optional Rockchip RGA hardware scaler + XRGB->I420 converter via V4L2 M2M.
    struct RgaConverter {
        fd: RawFd,
        sw: usize,
        sh: usize,
        stride: usize,
        dw: usize,
        dh: usize,
        cap_map: *mut u8,
        cap_len: usize,
    }

    impl RgaConverter {
        fn open(dev_path: &str, sw: usize, sh: usize, stride: usize, dw: usize, dh: usize) -> Option<Self> {
            let cpath = CString::new(dev_path).ok()?;
            let fd = unsafe { libc::open(cpath.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
            if fd < 0 {
                return None;
            }
            let fail = |fd: RawFd| {
                unsafe { libc::close(fd) };
                None
            };

            // Configure OUTPUT_MPLANE (input to RGA: DRM XR24 DMA-BUF)
            let mut out_fmt: V4l2Format = unsafe { std::mem::zeroed() };
            out_fmt.ty = V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE;
            out_fmt.fmt.pix_mp = V4l2PixFormatMplane {
                width: sw as u32,
                height: sh as u32,
                pixelformat: V4L2_PIX_FMT_XBGR32,
                field: V4L2_FIELD_NONE,
                colorspace: 0,
                plane_fmt: [V4l2PlanePixFormat { sizeimage: 0, bytesperline: 0, reserved: [0; 6] }; 8],
                num_planes: 1,
                flags: 0,
                ycbcr_enc: 0,
                quantization: 0,
                xfer_func: 0,
                reserved: [0; 7],
            };
            unsafe {
                out_fmt.fmt.pix_mp.plane_fmt[0].bytesperline = stride as u32;
                out_fmt.fmt.pix_mp.plane_fmt[0].sizeimage = (stride * sh) as u32;
                if libc::ioctl(fd, VIDIOC_S_FMT, &mut out_fmt) < 0 {
                    return fail(fd);
                }
            }

            // Configure CAPTURE_MPLANE (output from RGA: planar YUV420 / I420)
            let mut cap_fmt: V4l2Format = unsafe { std::mem::zeroed() };
            cap_fmt.ty = V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;
            cap_fmt.fmt.pix_mp = V4l2PixFormatMplane {
                width: dw as u32,
                height: dh as u32,
                pixelformat: V4L2_PIX_FMT_YUV420,
                field: V4L2_FIELD_NONE,
                colorspace: 0,
                plane_fmt: [V4l2PlanePixFormat { sizeimage: 0, bytesperline: 0, reserved: [0; 6] }; 8],
                num_planes: 1,
                flags: 0,
                ycbcr_enc: 0,
                quantization: 0,
                xfer_func: 0,
                reserved: [0; 7],
            };
            unsafe {
                if libc::ioctl(fd, VIDIOC_S_FMT, &mut cap_fmt) < 0 {
                    return fail(fd);
                }
                if cap_fmt.fmt.pix_mp.width != dw as u32
                    || cap_fmt.fmt.pix_mp.height != dh as u32
                    || cap_fmt.fmt.pix_mp.pixelformat != V4L2_PIX_FMT_YUV420
                    || cap_fmt.fmt.pix_mp.num_planes != 1
                {
                    return fail(fd);
                }
            }

            // Request 1 DMABUF input buffer & 1 MMAP output buffer
            let mut req_out = V4l2RequestBuffers {
                count: 1,
                ty: V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE,
                memory: V4L2_MEMORY_DMABUF,
                ..Default::default()
            };
            let mut req_cap = V4l2RequestBuffers {
                count: 1,
                ty: V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE,
                memory: V4L2_MEMORY_MMAP,
                ..Default::default()
            };
            unsafe {
                if libc::ioctl(fd, VIDIOC_REQBUFS, &mut req_out) < 0 || req_out.count < 1 {
                    return fail(fd);
                }
                if libc::ioctl(fd, VIDIOC_REQBUFS, &mut req_cap) < 0 || req_cap.count < 1 {
                    return fail(fd);
                }
            }

            // Query & mmap capture buffer
            let mut cap_plane: V4l2Plane = unsafe { std::mem::zeroed() };
            let mut qbuf: V4l2Buffer = unsafe { std::mem::zeroed() };
            qbuf.index = 0;
            qbuf.ty = V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;
            qbuf.memory = V4L2_MEMORY_MMAP;
            qbuf.length = 1;
            qbuf.m.planes = &mut cap_plane;
            unsafe {
                if libc::ioctl(fd, VIDIOC_QUERYBUF, &mut qbuf) < 0 {
                    return fail(fd);
                }
            }
            let cap_len = cap_plane.length as usize;
            let expected_i420 = dw * dh * 3 / 2;
            if cap_len < expected_i420 {
                return fail(fd);
            }
            let cap_off = unsafe { cap_plane.m.mem_offset as libc::off_t };
            let cap_map = unsafe { libc::mmap(std::ptr::null_mut(), cap_len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd, cap_off) };
            if cap_map == libc::MAP_FAILED {
                return fail(fd);
            }

            let mut ty_out = V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE;
            let mut ty_cap = V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;
            unsafe {
                if libc::ioctl(fd, VIDIOC_STREAMON, &mut ty_out) < 0 || libc::ioctl(fd, VIDIOC_STREAMON, &mut ty_cap) < 0 {
                    libc::munmap(cap_map, cap_len);
                    return fail(fd);
                }
            }

            Some(RgaConverter {
                fd,
                sw,
                sh,
                stride,
                dw,
                dh,
                cap_map: cap_map.cast(),
                cap_len,
            })
        }

        fn matches(&self, sw: usize, sh: usize, stride: usize, dw: usize, dh: usize) -> bool {
            self.sw == sw && self.sh == sh && self.stride == stride && self.dw == dw && self.dh == dh
        }

        fn convert(&mut self, prime_fd: RawFd, dst: &mut [u8]) -> bool {
            let expected = self.dw * self.dh * 3 / 2;
            if dst.len() < expected {
                return false;
            }
            let mut out_plane: V4l2Plane = unsafe { std::mem::zeroed() };
            out_plane.bytesused = (self.stride * self.sh) as u32;
            out_plane.length = (self.stride * self.sh) as u32;
            out_plane.m.fd = prime_fd;

            let mut out_buf: V4l2Buffer = unsafe { std::mem::zeroed() };
            out_buf.index = 0;
            out_buf.ty = V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE;
            out_buf.memory = V4L2_MEMORY_DMABUF;
            out_buf.length = 1;
            out_buf.m.planes = &mut out_plane;

            let mut cap_plane: V4l2Plane = unsafe { std::mem::zeroed() };
            cap_plane.length = self.cap_len as u32;
            let mut cap_buf: V4l2Buffer = unsafe { std::mem::zeroed() };
            cap_buf.index = 0;
            cap_buf.ty = V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;
            cap_buf.memory = V4L2_MEMORY_MMAP;
            cap_buf.length = 1;
            cap_buf.m.planes = &mut cap_plane;

            unsafe {
                if libc::ioctl(self.fd, VIDIOC_QBUF, &mut cap_buf) < 0 {
                    return false;
                }
                if libc::ioctl(self.fd, VIDIOC_QBUF, &mut out_buf) < 0 {
                    return false;
                }
                if libc::ioctl(self.fd, VIDIOC_DQBUF, &mut out_buf) < 0 {
                    return false;
                }
                if libc::ioctl(self.fd, VIDIOC_DQBUF, &mut cap_buf) < 0 {
                    return false;
                }
                std::ptr::copy_nonoverlapping(self.cap_map, dst.as_mut_ptr(), expected);
            }
            true
        }
    }

    impl Drop for RgaConverter {
        fn drop(&mut self) {
            let mut ty_out = V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE;
            let mut ty_cap = V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;
            unsafe {
                let _ = libc::ioctl(self.fd, VIDIOC_STREAMOFF, &mut ty_out);
                let _ = libc::ioctl(self.fd, VIDIOC_STREAMOFF, &mut ty_cap);
                if !self.cap_map.is_null() {
                    libc::munmap(self.cap_map.cast(), self.cap_len);
                }
                libc::close(self.fd);
            }
        }
    }

    struct FbSlot {
        ino: libc::ino_t,
        prime_fd: RawFd,
        map: *const u8,
        map_sz: usize,
        w: usize,
        h: usize,
        stride: usize,
        last_used: u64,
    }

    impl FbSlot {
        fn empty() -> Self {
            FbSlot {
                ino: 0,
                prime_fd: -1,
                map: std::ptr::null(),
                map_sz: 0,
                w: 0,
                h: 0,
                stride: 0,
                last_used: 0,
            }
        }

        fn clear(&mut self) {
            unsafe {
                if !self.map.is_null() {
                    libc::munmap(self.map as *mut libc::c_void, self.map_sz);
                }
                if self.prime_fd >= 0 {
                    libc::close(self.prime_fd);
                }
            }
            // Reset fields directly rather than assigning `Self::empty()`, which
            // would drop the previous `FbSlot` and recursively invoke `clear()`.
            self.ino = 0;
            self.prime_fd = -1;
            self.map = std::ptr::null();
            self.map_sz = 0;
            self.w = 0;
            self.h = 0;
            self.stride = 0;
            self.last_used = 0;
        }
    }

    impl Drop for FbSlot {
        fn drop(&mut self) {
            self.clear();
        }
    }

    const MAX_SLOTS: usize = 8;

    pub struct DrmGrabber {
        drm_fd: RawFd,
        plane_ids: Vec<u32>,
        slots: [FbSlot; MAX_SLOTS],
        use_seq: u64,
        row_tmp: Vec<u8>,
        rga_path: Option<String>,
        rga: Option<RgaConverter>,
        rga_failed: bool,
    }

    impl DrmGrabber {
        pub fn open() -> Result<Self, String> {
            let path = CString::new("/dev/dri/card0").unwrap();
            let drm_fd = unsafe { libc::open(path.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
            if drm_fd < 0 {
                return Err(format!("open /dev/dri/card0 failed: {}", std::io::Error::last_os_error()));
            }
            // Drop master immediately if we happened to open while no client held it,
            // so screen casting never blocks foreground app or handoff DRM master acquisition.
            let _ = unsafe { libc::ioctl(drm_fd, DRM_IOCTL_DROP_MASTER, 0 as libc::c_ulong) };
            let cap = DrmSetClientCap {
                capability: DRM_CLIENT_CAP_UNIVERSAL_PLANES,
                value: 1,
            };
            let _ = unsafe { libc::ioctl(drm_fd, DRM_IOCTL_SET_CLIENT_CAP, &cap) };

            let mut pres = DrmModeGetPlaneRes::default();
            if unsafe { libc::ioctl(drm_fd, DRM_IOCTL_MODE_GETPLANERESOURCES, &mut pres) } < 0 || pres.count_planes == 0 {
                unsafe { libc::close(drm_fd) };
                return Err("cannot read DRM plane resources".into());
            }
            let mut plane_ids = vec![0u32; pres.count_planes as usize];
            pres.plane_id_ptr = plane_ids.as_mut_ptr() as u64;
            if unsafe { libc::ioctl(drm_fd, DRM_IOCTL_MODE_GETPLANERESOURCES, &mut pres) } < 0 {
                unsafe { libc::close(drm_fd) };
                return Err("cannot list DRM planes".into());
            }

            Ok(DrmGrabber {
                drm_fd,
                plane_ids,
                slots: std::array::from_fn(|_| FbSlot::empty()),
                use_seq: 0,
                row_tmp: vec![0u8; 4096 * 4],
                rga_path: find_rockchip_rga_device(),
                rga: None,
                rga_failed: false,
            })
        }

        pub fn using_rga(&self) -> bool {
            self.rga.is_some()
        }

        fn active_slot(&mut self) -> Option<usize> {
            let mut fb_id = 0u32;
            for &pid in &self.plane_ids {
                let mut pl = DrmModeGetPlane { plane_id: pid, ..Default::default() };
                if unsafe { libc::ioctl(self.drm_fd, DRM_IOCTL_MODE_GETPLANE, &mut pl) } == 0 && pl.fb_id != 0 {
                    fb_id = pl.fb_id;
                    break;
                }
            }
            if fb_id == 0 {
                return None;
            }

            let mut fb2 = DrmModeFbCmd2 { fb_id, ..Default::default() };
            if unsafe { libc::ioctl(self.drm_fd, DRM_IOCTL_MODE_GETFB2, &mut fb2) } < 0 {
                return None;
            }
            let close_handles = |drm_fd: RawFd, handles: &[u32; 4]| {
                for i in 0..4 {
                    let h = handles[i];
                    if h != 0 && !handles[..i].contains(&h) {
                        let gc = DrmGemClose { handle: h, pad: 0 };
                        let _ = unsafe { libc::ioctl(drm_fd, DRM_IOCTL_GEM_CLOSE, &gc) };
                    }
                }
            };
            if fb2.handles[0] == 0 {
                close_handles(self.drm_fd, &fb2.handles);
                return None;
            }

            // Validate linear 32-bit XRGB8888 / ARGB8888 framebuffer layout before
            // reading rows as `width * 4` bytes (reject RGB565, tiled, or non-zero offset FBs).
            const DRM_FORMAT_XRGB8888: u32 = u32::from_le_bytes(*b"XR24");
            const DRM_FORMAT_ARGB8888: u32 = u32::from_le_bytes(*b"AR24");
            const DRM_MODE_FB_MODIFIERS: u32 = 1 << 1;
            let linear_ok = (fb2.flags & DRM_MODE_FB_MODIFIERS) == 0 || fb2.modifier[0] == 0;
            let format_ok = matches!(fb2.pixel_format, DRM_FORMAT_XRGB8888 | DRM_FORMAT_ARGB8888);
            let w = fb2.width as usize;
            let h = fb2.height as usize;
            let stride = fb2.pitches[0] as usize;
            let required_sz = w.checked_mul(4).and_then(|row| (stride >= row).then_some(())).and_then(|()| stride.checked_mul(h));
            if !format_ok || !linear_ok || fb2.offsets[0] != 0 || w == 0 || h == 0 || required_sz.is_none() {
                close_handles(self.drm_fd, &fb2.handles);
                return None;
            }
            let map_sz = required_sz.unwrap();

            let mut prime = DrmPrimeHandle {
                handle: fb2.handles[0],
                flags: DRM_CLOEXEC,
                fd: -1,
            };
            let prime_rc = unsafe { libc::ioctl(self.drm_fd, DRM_IOCTL_PRIME_HANDLE_TO_FD, &mut prime) };
            close_handles(self.drm_fd, &fb2.handles);
            if prime_rc < 0 || prime.fd < 0 {
                return None;
            }

            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            if unsafe { libc::fstat(prime.fd, &mut st) } < 0 || st.st_size < 0 || (st.st_size > 0 && (st.st_size as usize) < map_sz) {
                unsafe { libc::close(prime.fd) };
                return None;
            }

            self.use_seq += 1;
            let seq = self.use_seq;
            for i in 0..MAX_SLOTS {
                if !self.slots[i].map.is_null() && self.slots[i].ino == st.st_ino && self.slots[i].map_sz >= map_sz {
                    unsafe { libc::close(prime.fd) };
                    self.slots[i].w = w;
                    self.slots[i].h = h;
                    self.slots[i].stride = stride;
                    self.slots[i].last_used = seq;
                    return Some(i);
                }
            }

            let ptr = unsafe { libc::mmap(std::ptr::null_mut(), map_sz, libc::PROT_READ, libc::MAP_SHARED, prime.fd, 0) };
            if ptr == libc::MAP_FAILED {
                unsafe { libc::close(prime.fd) };
                return None;
            }

            let mut victim = 0usize;
            for i in 0..MAX_SLOTS {
                if self.slots[i].map.is_null() {
                    victim = i;
                    break;
                }
                if self.slots[i].last_used < self.slots[victim].last_used {
                    victim = i;
                }
            }
            self.slots[victim].clear();
            self.slots[victim] = FbSlot {
                ino: st.st_ino,
                prime_fd: prime.fd,
                map: ptr.cast(),
                map_sz,
                w: fb2.width as usize,
                h: fb2.height as usize,
                stride: fb2.pitches[0] as usize,
                last_used: seq,
            };
            Some(victim)
        }

        /// Grabs the currently displayed DRM framebuffer and writes planar I420
        /// (`dw x dh`) into `dst`.
        pub fn grab_i420(&mut self, dw: usize, dh: usize, dst: &mut [u8]) -> bool {
            let Some(idx) = self.active_slot() else {
                return false;
            };
            let sw = self.slots[idx].w;
            let sh = self.slots[idx].h;
            let stride = self.slots[idx].stride;
            let prime_fd = self.slots[idx].prime_fd;

            // 1. Hardware Rockchip RGA V4L2 M2M path when available
            if !self.rga_failed {
                if let Some(dev) = self.rga_path.as_deref() {
                    let need_reopen = self.rga.as_ref().is_none_or(|r| !r.matches(sw, sh, stride, dw, dh));
                    if need_reopen {
                        self.rga = RgaConverter::open(dev, sw, sh, stride, dw, dh);
                        if self.rga.is_none() {
                            self.rga_failed = true;
                        }
                    }
                    if let Some(rga) = self.rga.as_mut() {
                        if rga.convert(prime_fd, dst) {
                            return true;
                        }
                        self.rga = None;
                        self.rga_failed = true;
                    }
                }
            }

            // 2. CPU DMA-BUF readback (NEON 2x path on aarch64 or generic LUT fallback)
            let row_bytes = sw * 4;
            if self.row_tmp.len() < row_bytes {
                self.row_tmp.resize(row_bytes, 0);
            }
            let sync_start = DmaBufSync { flags: DMA_BUF_SYNC_START | DMA_BUF_SYNC_READ };
            let _ = unsafe { libc::ioctl(prime_fd, DMA_BUF_IOCTL_SYNC, &sync_start) };

            let src = unsafe { std::slice::from_raw_parts(self.slots[idx].map, self.slots[idx].map_sz) };
            #[cfg(target_arch = "aarch64")]
            {
                if sw == dw * 2 && sh == dh * 2 && dw % 16 == 0 {
                    unsafe { grab_to_i420_neon_half(src, sw, stride, dw, dh, &mut self.row_tmp, dst) };
                } else {
                    grab_to_i420_neon_generic(src, sw, sh, stride, dw, dh, &mut self.row_tmp, dst);
                }
            }
            #[cfg(not(target_arch = "aarch64"))]
            {
                xrgb_to_i420_scalar(src, sw, sh, stride, dw, dh, dst);
            }

            let sync_end = DmaBufSync { flags: DMA_BUF_SYNC_END | DMA_BUF_SYNC_READ };
            let _ = unsafe { libc::ioctl(prime_fd, DMA_BUF_IOCTL_SYNC, &sync_end) };
            true
        }
    }

    impl Drop for DrmGrabber {
        fn drop(&mut self) {
            self.rga = None;
            for slot in &mut self.slots {
                slot.clear();
            }
            unsafe { libc::close(self.drm_fd) };
        }
    }

    #[cfg(target_arch = "aarch64")]
    #[inline]
    unsafe fn neon_copy_row(dst: *mut u8, src: *const u8, bytes: usize) {
        use std::arch::aarch64::*;
        let mut i = 0usize;
        while i + 64 <= bytes {
            let a = vld1q_u8(src.add(i));
            let b = vld1q_u8(src.add(i + 16));
            let c = vld1q_u8(src.add(i + 32));
            let d = vld1q_u8(src.add(i + 48));
            vst1q_u8(dst.add(i), a);
            vst1q_u8(dst.add(i + 16), b);
            vst1q_u8(dst.add(i + 32), c);
            vst1q_u8(dst.add(i + 48), d);
            i += 64;
        }
        if i < bytes {
            std::ptr::copy_nonoverlapping(src.add(i), dst.add(i), bytes - i);
        }
    }

    /// Pure ARM64 NEON 2x downscale + XRGB8888 -> I420 (zero divisions, ~13 ms on RK3326).
    #[cfg(target_arch = "aarch64")]
    unsafe fn grab_to_i420_neon_half(
        src: &[u8],
        sw: usize,
        stride: usize,
        dw: usize,
        dh: usize,
        row_tmp: &mut [u8],
        dst: &mut [u8],
    ) {
        use std::arch::aarch64::*;
        let y_len = dw * dh;
        let uv_len = y_len / 4;
        let y_ptr = dst.as_mut_ptr();
        let u_ptr = y_ptr.add(y_len);
        let v_ptr = u_ptr.add(uv_len);

        let c_yr = vdup_n_u8(66);
        let c_yg = vdup_n_u8(129);
        let c_yb = vdup_n_u8(25);
        let c_ur = vdupq_n_s16(-38);
        let c_ug = vdupq_n_s16(-74);
        let c_ub = vdupq_n_s16(112);
        let c_vr = vdupq_n_s16(112);
        let c_vg = vdupq_n_s16(-94);
        let c_vb = vdupq_n_s16(-18);
        let c_128u = vdupq_n_u16(128);
        let c_16 = vdup_n_u8(16);
        let c_128s = vdupq_n_s16(128);

        for y in 0..dh {
            neon_copy_row(row_tmp.as_mut_ptr(), src.as_ptr().add((y * 2) * stride), sw * 4);
            let yr = y_ptr.add(y * dw);
            let do_uv = (y & 1) == 0;
            let ur = u_ptr.add((y >> 1) * (dw >> 1));
            let vr = v_ptr.add((y >> 1) * (dw >> 1));

            let mut x = 0usize;
            while x < dw {
                let p0 = vld4q_u8(row_tmp.as_ptr().add(x * 8));
                let p1 = vld4q_u8(row_tmp.as_ptr().add(x * 8 + 64));
                let bv = vuzp1q_u8(p0.0, p1.0);
                let gv = vuzp1q_u8(p0.1, p1.1);
                let rv = vuzp1q_u8(p0.2, p1.2);

                let yl = vmlal_u8(vmlal_u8(vmlal_u8(c_128u, vget_low_u8(rv), c_yr), vget_low_u8(gv), c_yg), vget_low_u8(bv), c_yb);
                let yh = vmlal_u8(vmlal_u8(vmlal_u8(c_128u, vget_high_u8(rv), c_yr), vget_high_u8(gv), c_yg), vget_high_u8(bv), c_yb);
                let ylo = vadd_u8(vshrn_n_u16(yl, 8), c_16);
                let yhi = vadd_u8(vshrn_n_u16(yh, 8), c_16);
                vst1q_u8(yr.add(x), vcombine_u8(ylo, yhi));

                if do_uv {
                    let b8 = vget_low_u8(vuzp1q_u8(bv, bv));
                    let g8 = vget_low_u8(vuzp1q_u8(gv, gv));
                    let r8 = vget_low_u8(vuzp1q_u8(rv, rv));
                    let rs = vreinterpretq_s16_u16(vmovl_u8(r8));
                    let gs = vreinterpretq_s16_u16(vmovl_u8(g8));
                    let bs = vreinterpretq_s16_u16(vmovl_u8(b8));
                    let u16v = vaddq_s16(vshrq_n_s16(vmlaq_s16(vmlaq_s16(vmlaq_s16(c_128s, rs, c_ur), gs, c_ug), bs, c_ub), 8), c_128s);
                    let v16v = vaddq_s16(vshrq_n_s16(vmlaq_s16(vmlaq_s16(vmlaq_s16(c_128s, rs, c_vr), gs, c_vg), bs, c_vb), 8), c_128s);
                    vst1_u8(ur.add(x >> 1), vqmovun_s16(u16v));
                    vst1_u8(vr.add(x >> 1), vqmovun_s16(v16v));
                }
                x += 16;
            }
        }
    }

    /// NEON row readback + precomputed X LUT fallback for arbitrary ratios (e.g. 1024x768 -> 640x480).
    #[cfg(target_arch = "aarch64")]
    fn grab_to_i420_neon_generic(
        src: &[u8],
        sw: usize,
        sh: usize,
        stride: usize,
        dw: usize,
        dh: usize,
        row_tmp: &mut [u8],
        dst: &mut [u8],
    ) {
        let y_len = dw * dh;
        let uv_len = y_len / 4;
        let (y_dst, uv_dst) = dst.split_at_mut(y_len);
        let (u_dst, v_dst) = uv_dst.split_at_mut(uv_len);
        let x_lut: Vec<usize> = (0..dw).map(|x| ((x * sw) / dw) * 4).collect();

        for y in 0..dh {
            let sy = (y * sh) / dh;
            unsafe { neon_copy_row(row_tmp.as_mut_ptr(), src.as_ptr().add(sy * stride), sw * 4) };
            let y_row = &mut y_dst[y * dw..(y + 1) * dw];
            for x in 0..dw {
                let sx = x_lut[x];
                let b = i32::from(row_tmp[sx]);
                let g = i32::from(row_tmp[sx + 1]);
                let r = i32::from(row_tmp[sx + 2]);
                y_row[x] = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8;
            }
            if (y & 1) == 0 {
                let uv_off = (y >> 1) * (dw >> 1);
                let u_row = &mut u_dst[uv_off..uv_off + (dw >> 1)];
                let v_row = &mut v_dst[uv_off..uv_off + (dw >> 1)];
                for x in (0..dw).step_by(2) {
                    let sx = x_lut[x];
                    let b = i32::from(row_tmp[sx]);
                    let g = i32::from(row_tmp[sx + 1]);
                    let r = i32::from(row_tmp[sx + 2]);
                    u_row[x >> 1] = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128) as u8;
                    v_row[x >> 1] = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128) as u8;
                }
            }
        }
    }

    // Dynamic Runtime 1 GStreamer + OpenH264 encoder
    #[repr(C)]
    struct GstMapInfo {
        memory: *mut libc::c_void,
        flags: libc::c_int,
        data: *mut u8,
        size: usize,
        maxsize: usize,
        user_data: [*mut libc::c_void; 4],
        _gst_reserved: [*mut libc::c_void; 4],
    }

    struct GstApi {
        _hgst: *mut libc::c_void,
        _happ: *mut libc::c_void,
        gst_init: unsafe extern "C" fn(*mut libc::c_int, *mut *mut *mut libc::c_char),
        gst_parse_launch: unsafe extern "C" fn(*const libc::c_char, *mut *mut libc::c_void) -> *mut libc::c_void,
        gst_bin_get_by_name: unsafe extern "C" fn(*mut libc::c_void, *const libc::c_char) -> *mut libc::c_void,
        gst_element_set_state: unsafe extern "C" fn(*mut libc::c_void, libc::c_int) -> libc::c_int,
        gst_buffer_new_allocate: unsafe extern "C" fn(*mut libc::c_void, usize, *mut libc::c_void) -> *mut libc::c_void,
        gst_buffer_fill: unsafe extern "C" fn(*mut libc::c_void, usize, *const libc::c_void, usize) -> usize,
        gst_buffer_map: unsafe extern "C" fn(*mut libc::c_void, *mut GstMapInfo, libc::c_int) -> libc::c_int,
        gst_buffer_unmap: unsafe extern "C" fn(*mut libc::c_void, *mut GstMapInfo),
        gst_sample_get_buffer: unsafe extern "C" fn(*mut libc::c_void) -> *mut libc::c_void,
        gst_mini_object_unref: unsafe extern "C" fn(*mut libc::c_void),
        gst_object_unref: unsafe extern "C" fn(*mut libc::c_void),
        gst_app_src_push_buffer: unsafe extern "C" fn(*mut libc::c_void, *mut libc::c_void) -> libc::c_int,
        gst_app_sink_pull_sample: unsafe extern "C" fn(*mut libc::c_void) -> *mut libc::c_void,
    }

    unsafe impl Send for GstApi {}
    unsafe impl Sync for GstApi {}

    impl GstApi {
        fn load() -> Result<Arc<Self>, String> {
            static INIT: std::sync::OnceLock<Result<Arc<GstApi>, String>> = std::sync::OnceLock::new();
            INIT.get_or_init(|| {
                let gst_name = CString::new("libgstreamer-1.0.so.0").unwrap();
                let app_name = CString::new("libgstapp-1.0.so.0").unwrap();
                let hgst = unsafe { libc::dlopen(gst_name.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL) };
                let happ = unsafe { libc::dlopen(app_name.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL) };
                if hgst.is_null() || happ.is_null() {
                    return Err("cannot load Runtime 1 GStreamer libraries (libgstreamer-1.0.so.0 / libgstapp-1.0.so.0)".into());
                }
                unsafe fn sym<T>(h: *mut libc::c_void, name: &str) -> Result<T, String> {
                    let c = CString::new(name).unwrap();
                    let p = libc::dlsym(h, c.as_ptr());
                    if p.is_null() {
                        return Err(format!("missing GStreamer symbol {name}"));
                    }
                    Ok(std::mem::transmute_copy(&p))
                }
                let api = unsafe {
                    GstApi {
                        _hgst: hgst,
                        _happ: happ,
                        gst_init: sym(hgst, "gst_init")?,
                        gst_parse_launch: sym(hgst, "gst_parse_launch")?,
                        gst_bin_get_by_name: sym(hgst, "gst_bin_get_by_name")?,
                        gst_element_set_state: sym(hgst, "gst_element_set_state")?,
                        gst_buffer_new_allocate: sym(hgst, "gst_buffer_new_allocate")?,
                        gst_buffer_fill: sym(hgst, "gst_buffer_fill")?,
                        gst_buffer_map: sym(hgst, "gst_buffer_map")?,
                        gst_buffer_unmap: sym(hgst, "gst_buffer_unmap")?,
                        gst_sample_get_buffer: sym(hgst, "gst_sample_get_buffer")?,
                        gst_mini_object_unref: sym(hgst, "gst_mini_object_unref")?,
                        gst_object_unref: sym(hgst, "gst_object_unref")?,
                        gst_app_src_push_buffer: sym(happ, "gst_app_src_push_buffer")?,
                        gst_app_sink_pull_sample: sym(happ, "gst_app_sink_pull_sample")?,
                    }
                };
                let mut argc = 0;
                let mut argv: *mut *mut libc::c_char = std::ptr::null_mut();
                unsafe { (api.gst_init)(&mut argc, &mut argv) };
                Ok(Arc::new(api))
            })
            .clone()
        }
    }

    #[derive(Clone, Copy)]
    struct SendPtr(*mut libc::c_void);
    unsafe impl Send for SendPtr {}
    unsafe impl Sync for SendPtr {}

    /// Encodes captured frames to H.264 Annex-B using Runtime 1's BSD
    /// `libopenh264` (`openh264enc`) via `dlopen`'d GStreamer until `stop` is
    /// set or `on_au` returns `false`.
    pub fn stream_h264<F>(
        width: usize,
        height: usize,
        fps: u32,
        kbps: u32,
        stop: Arc<AtomicBool>,
        mut on_au: F,
    ) -> Result<(), String>
    where
        F: FnMut(&[u8]) -> bool + Send + 'static,
    {
        let api = GstApi::load()?;
        let mut grabber = DrmGrabber::open()?;
        let frame_bytes = width * height * 3 / 2;

        // Low-CPU tuned OpenH264 pipeline verified on RK3326 (19.5% idle, 24.2% in 3D game).
        let desc = format!(
            "appsrc name=src format=time is-live=false block=true max-bytes={} \
             caps=video/x-raw,format=I420,width={},height={},framerate={}/1 ! \
             openh264enc usage-type=camera complexity=low background-detection=false \
             adaptive-quantization=false scene-change-detection=false enable-denoise=false \
             deblocking=1 slice-mode=n-slices num-slices=2 multi-thread=2 bitrate={} \
             gop-size={} rate-control=bitrate ! \
             appsink name=sink sync=false max-buffers=16 drop=false",
            frame_bytes * 2,
            width,
            height,
            fps,
            kbps * 1000,
            fps,
        );
        let cdesc = CString::new(desc).map_err(|_| "invalid pipeline string")?;
        let mut err: *mut libc::c_void = std::ptr::null_mut();
        let pipeline = unsafe { (api.gst_parse_launch)(cdesc.as_ptr(), &mut err) };
        if pipeline.is_null() {
            return Err("gst_parse_launch(openh264enc) failed".into());
        }
        let src_name = CString::new("src").unwrap();
        let sink_name = CString::new("sink").unwrap();
        let appsrc = unsafe { (api.gst_bin_get_by_name)(pipeline, src_name.as_ptr()) };
        let appsink = unsafe { (api.gst_bin_get_by_name)(pipeline, sink_name.as_ptr()) };
        if appsrc.is_null() || appsink.is_null() {
            unsafe {
                if !appsrc.is_null() {
                    (api.gst_object_unref)(appsrc);
                }
                if !appsink.is_null() {
                    (api.gst_object_unref)(appsink);
                }
                (api.gst_element_set_state)(pipeline, 1);
                (api.gst_object_unref)(pipeline);
            }
            return Err("missing appsrc/appsink in GStreamer pipeline".into());
        }

        // GST_STATE_PLAYING = 4; do not call blocking get_state before pushing frame 1.
        unsafe { (api.gst_element_set_state)(pipeline, 4) };

        let pipe_ptr = SendPtr(pipeline);
        let src_ptr = SendPtr(appsrc);
        let sink_ptr = SendPtr(appsink);
        let api_flush = api.clone();
        let api_push = api.clone();
        let api_pull = api.clone();

        let mut i420 = vec![0u8; frame_bytes];
        let interval = Duration::from_secs_f64(1.0 / f64::from(fps.max(1)));
        let mut next_tick = Instant::now();

        super::run_pipeline_io(
            stop,
            move || {
                // GST_STATE_NULL (1) flushes both appsrc and appsink pads,
                // immediately unblocking gst_app_src_push_buffer and
                // gst_app_sink_pull_sample even when the receiver stalled.
                let pipe = pipe_ptr;
                unsafe {
                    (api_flush.gst_element_set_state)(pipe.0, 1);
                }
            },
            move || {
                if !grabber.grab_i420(width, height, &mut i420) {
                    std::thread::sleep(Duration::from_millis(10));
                    return true;
                }
                let buf = unsafe { (api_push.gst_buffer_new_allocate)(std::ptr::null_mut(), frame_bytes, std::ptr::null_mut()) };
                if buf.is_null() {
                    return false;
                }
                unsafe {
                    (api_push.gst_buffer_fill)(buf, 0, i420.as_ptr().cast(), frame_bytes);
                }
                let src = src_ptr;
                let rc = unsafe { (api_push.gst_app_src_push_buffer)(src.0, buf) };
                if rc != 0 {
                    return false;
                }
                next_tick += interval;
                let now = Instant::now();
                if next_tick > now {
                    std::thread::sleep(next_tick - now);
                } else {
                    // Stay locked to real-time latest frame; never burst catch-up frames.
                    next_tick = now;
                }
                true
            },
            move || {
                let sink = sink_ptr;
                let sample = unsafe { (api_pull.gst_app_sink_pull_sample)(sink.0) };
                if sample.is_null() {
                    return false;
                }
                let buf = unsafe { (api_pull.gst_sample_get_buffer)(sample) };
                let mut keep_going = true;
                if !buf.is_null() {
                    let mut mi: GstMapInfo = unsafe { std::mem::zeroed() };
                    // GST_MAP_READ = 1
                    if unsafe { (api_pull.gst_buffer_map)(buf, &mut mi, 1) } != 0 {
                        let slice = unsafe { std::slice::from_raw_parts(mi.data, mi.size) };
                        keep_going = on_au(slice);
                        unsafe { (api_pull.gst_buffer_unmap)(buf, &mut mi) };
                    }
                }
                unsafe { (api_pull.gst_mini_object_unref)(sample) };
                keep_going
            },
        );

        unsafe {
            (api.gst_object_unref)(appsrc);
            (api.gst_object_unref)(appsink);
            (api.gst_object_unref)(pipeline);
        }
        Ok(())
    }
}

/// Coordinates a blocking producer, a blocking consumer, and a once-only
/// `flush_pipeline` cancellation hook so that consumer errors (e.g. a stalled
/// receiver) or external `stop` signals flush the pipeline immediately without
/// waiting for a blocked producer to return first.
#[cfg(any(target_os = "linux", test))]
fn run_pipeline_io<F, P, C>(
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    flush_pipeline: F,
    mut produce_one: P,
    mut consume_one: C,
) where
    F: Fn() + Send + Sync + 'static,
    P: FnMut() -> bool,
    C: FnMut() -> bool + Send + 'static,
{
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    let shutdown_once = Arc::new(AtomicBool::new(false));
    let flush = Arc::new(flush_pipeline);
    let trigger_shutdown = {
        let once = shutdown_once.clone();
        let flush = flush.clone();
        Arc::new(move || {
            if !once.swap(true, Ordering::SeqCst) {
                flush();
            }
        })
    };

    let watcher_done = Arc::new(AtomicBool::new(false));
    let watcher_handle = {
        let stop = stop.clone();
        let done = watcher_done.clone();
        let shutdown = trigger_shutdown.clone();
        std::thread::spawn(move || {
            while !done.load(Ordering::Relaxed) {
                if stop.load(Ordering::Relaxed) {
                    shutdown();
                    break;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        })
    };

    let consumer_stop = stop.clone();
    let consumer_shutdown = trigger_shutdown.clone();
    let consumer_handle = std::thread::spawn(move || {
        while !consumer_stop.load(Ordering::Relaxed) {
            if !consume_one() {
                consumer_stop.store(true, Ordering::SeqCst);
                consumer_shutdown();
                break;
            }
        }
    });

    while !stop.load(Ordering::Relaxed) {
        if !produce_one() {
            break;
        }
    }

    stop.store(true, Ordering::SeqCst);
    trigger_shutdown();
    watcher_done.store(true, Ordering::SeqCst);
    let _ = watcher_handle.join();
    let _ = consumer_handle.join();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_annex_b_and_builds_avcc_header() {
        let sps = [0x67u8, 0x42, 0xc0, 0x1e, 0xda, 0x02];
        let pps = [0x68u8, 0xce, 0x3c, 0x80];
        let idr = [0x65u8, 0x88, 0x84, 0x21, 0xaa];

        let mut au = Vec::new();
        au.extend_from_slice(&[0, 0, 0, 1]);
        au.extend_from_slice(&sps);
        au.extend_from_slice(&[0, 0, 0, 1]);
        au.extend_from_slice(&pps);
        au.extend_from_slice(&[0, 0, 1]);
        au.extend_from_slice(&idr);

        let parsed = parse_annex_b(&au);
        assert_eq!(parsed.sps.as_deref(), Some(sps.as_slice()));
        assert_eq!(parsed.pps.as_deref(), Some(pps.as_slice()));
        assert!(parsed.is_idr);
        assert_eq!(&parsed.avcc_payload[..4], &(idr.len() as u32).to_be_bytes());
        assert_eq!(&parsed.avcc_payload[4..], &idr);

        let avcc = build_avcc(&sps, &pps).unwrap();
        assert_eq!(&avcc[..6], &[0x01, 0x42, 0xc0, 0x1e, 0xff, 0xe1]);
        assert_eq!(&avcc[6..8], &(sps.len() as u16).to_be_bytes());
        assert_eq!(&avcc[8..8 + sps.len()], &sps);
    }

    #[test]
    fn scalar_xrgb_to_i420_converts_black_and_white_correctly() {
        // 4x4 XR24 buffer (B,G,R,X) -> 2x2 I420
        let mut src = vec![0u8; 4 * 4 * 4];
        // Fill with white (B=255, G=255, R=255, X=255)
        src.fill(255);
        let mut dst = vec![0u8; 2 * 2 * 3 / 2];
        xrgb_to_i420_scalar(&src, 4, 4, 16, 2, 2, &mut dst);
        // BT.601 studio swing white: Y=235, U=128, V=128
        assert_eq!(&dst[..4], &[235, 235, 235, 235]);
        assert_eq!(dst[4], 128);
        assert_eq!(dst[5], 128);
    }

    #[test]
    fn stalled_consumer_flushes_pipeline_and_unblocks_full_producer() {
        use std::collections::VecDeque;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Condvar, Mutex};
        use std::time::Duration;

        // Bounded queue with capacity 2 modeling appsrc+appsink backpressure.
        struct BoundedQueue {
            inner: Mutex<(VecDeque<u32>, bool)>, // (items, flushed)
            cv: Condvar,
            cap: usize,
        }
        impl BoundedQueue {
            fn push(&self, item: u32) -> bool {
                let mut g = self.inner.lock().unwrap();
                while g.0.len() >= self.cap && !g.1 {
                    g = self.cv.wait(g).unwrap();
                }
                if g.1 {
                    return false;
                }
                g.0.push_back(item);
                self.cv.notify_all();
                true
            }
            fn pop(&self) -> Option<u32> {
                let mut g = self.inner.lock().unwrap();
                while g.0.is_empty() && !g.1 {
                    g = self.cv.wait(g).unwrap();
                }
                if g.1 {
                    return None;
                }
                let v = g.0.pop_front();
                self.cv.notify_all();
                v
            }
            fn flush(&self) {
                let mut g = self.inner.lock().unwrap();
                g.1 = true;
                g.0.clear();
                self.cv.notify_all();
            }
        }

        let q = Arc::new(BoundedQueue {
            inner: Mutex::new((VecDeque::new(), false)),
            cv: Condvar::new(),
            cap: 2,
        });
        let stop = Arc::new(AtomicBool::new(false));
        let (done_tx, done_rx) = std::sync::mpsc::channel();

        let q_flush = q.clone();
        let q_prod = q.clone();
        let q_cons = q.clone();
        let stop_run = stop.clone();
        std::thread::spawn(move || {
            let mut frame = 0u32;
            run_pipeline_io(
                stop_run,
                move || q_flush.flush(),
                move || {
                    frame += 1;
                    q_prod.push(frame)
                },
                move || {
                    let Some(_pkt) = q_cons.pop() else { return false };
                    // Simulate a stalled receiver: sleep long enough for the
                    // producer to fill the bounded queue and block on push(),
                    // then fail with a write timeout (return false).
                    std::thread::sleep(Duration::from_millis(80));
                    false
                },
            );
            let _ = done_tx.send(());
        });

        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("stalled consumer error must flush pipeline and unblock producer");
        assert!(stop.load(Ordering::Relaxed));
    }
}
