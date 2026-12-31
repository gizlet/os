//! Root-only shared-memory mirror of the active `/dev/gizlet-osd` overlay.
//!
//! On RK3326 (`vopb WIN1`) and Allwinner H700 (`DE33 ch 7`), `/dev/gizlet-osd`
//! is a kernel-private hardware overlay hidden from DRM KMS userspace, so
//! `gizlet-castd`'s DRM scanout capture only sees the underlying game plane.
//!
//! When AirPlay screen casting is active, `gizlet-castd` creates a `0600`
//! sparse tmpfs file (`/run/gizlet/osd-mirror.shm`) via [`OsdMirrorHost`].
//! Every `/dev/gizlet-osd` writer (`gizlet-system-ui`'s FN menu, volume
//! capsule, launch overlay, desktop pressure warning, and `confirm.rs`'s install prompt)
//! goes through [`crate::osd::linux::HardwareOsd`], which lazily attaches an
//! [`OsdMirrorWriter`] while that file exists and mirrors its premultiplied
//! ARGB8888 pixels into a 2-slot lock-free ring buffer.
//!
//! Design invariants:
//! - **Zero idle overhead**: when not screen casting, the file does not exist;
//!   `HardwareOsd` does one `lstat` (`ENOENT`) only when an OSD actually draws.
//! - **Security**: created `0600` via temp-file + `rename` (`O_NOFOLLOW`), and
//!   writers refuse any path that is not a regular file owned by the current
//!   euid with zero group/other permissions, preserving `confirm.rs`'s
//!   unprivileged-app isolation.
//! - **Soundness**: every cross-process read and write uses `Atomic*` types
//!   (`&[AtomicU32]` pixel slots bracketed by a per-slot seqlock and a single
//!   packed `AtomicU64` publish register), avoiding data-race UB and torn frames.

use crate::osd::Canvas;
use std::path::{Path, PathBuf};

/// Maximum mirrored OSD dimensions, matching `GIZLET_OSD_MAX_W/H` in the kernel patches.
pub const MAX_W: u32 = 1024;
pub const MAX_H: u32 = 768;

/// Premultiplied ARGB8888 snapshot (`0xAARRGGBB`) of an active hardware OSD window.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OsdFrame {
    pub crtc_w: u32,
    pub crtc_h: u32,
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    /// Tightly packed `w * h` premultiplied ARGB8888 pixels (`0xAARRGGBB`).
    pub pixels: Vec<u32>,
}

/// Result of polling the OSD mirror against the reader's last cached token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PollResult {
    /// No OSD is currently visible (or its writer process exited).
    Hidden,
    /// The visible OSD has not changed since `cached_token`.
    Unchanged,
    /// A new OSD snapshot was read into the caller's [`OsdFrame`].
    Updated { token: u64, owner_pid: u32 },
}

/// Path of the OSD mirror file for `prefix` (`/run/gizlet/osd-mirror.shm` on Gizlet OS).
pub fn mirror_path(prefix: &Path) -> PathBuf {
    gizlet_base::paths::run_dir(prefix).join("osd-mirror.shm")
}

/// Default OSD mirror path for the active environment.
pub fn default_path() -> PathBuf {
    mirror_path(&gizlet_base::paths::prefix())
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::ffi::CString;
    use std::fs::{self, File, OpenOptions};
    use std::io;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::os::unix::io::AsRawFd;
    use std::sync::atomic::{fence, AtomicI32, AtomicU32, AtomicU64, Ordering};

    const MAGIC: u64 = 0x475A_4F53_444D_4952; // "GZOSDMIR"
    const VERSION: u32 = 1;
    const SLOT_COUNT: usize = 2;
    const HEADER_SIZE: usize = 4096;
    const SLOT_PIXELS: usize = (MAX_W as usize) * (MAX_H as usize);
    const SLOT_BYTES: usize = SLOT_PIXELS * std::mem::size_of::<u32>();
    const TOTAL_SIZE: usize = HEADER_SIZE + SLOT_COUNT * SLOT_BYTES;

    const VISIBLE_BIT: u64 = 1 << 1;
    const SLOT_MASK: u64 = 1;
    const SEQ_SHIFT: u32 = 2;
    const MAX_READ_RETRIES: usize = 3;

    #[repr(C, align(64))]
    struct SlotMeta {
        /// Even = stable; odd = write in progress.
        slot_seq: AtomicU64,
        crtc_w: AtomicU32,
        crtc_h: AtomicU32,
        x: AtomicI32,
        y: AtomicI32,
        w: AtomicU32,
        h: AtomicU32,
        owner_pid: AtomicU32,
        _pad: AtomicU32,
    }

    #[repr(C, align(64))]
    struct MirrorHeader {
        magic: AtomicU64,
        version: AtomicU32,
        slot_bytes: AtomicU32,
        host_pid: AtomicU32,
        _pad: AtomicU32,
        /// Packed `(state_seq << 2) | (visible << 1) | active_slot`.
        published: AtomicU64,
        slots: [SlotMeta; SLOT_COUNT],
    }

    const _: () = assert!(std::mem::size_of::<MirrorHeader>() <= HEADER_SIZE);
    const _: () = assert!(HEADER_SIZE % std::mem::align_of::<MirrorHeader>() == 0);
    const _: () = assert!(HEADER_SIZE % std::mem::align_of::<AtomicU32>() == 0);
    const _: () = assert!(SLOT_BYTES % 4096 == 0);

    struct ShmMap {
        _file: File,
        ptr: *mut u8,
        len: usize,
        dev: u64,
        ino: u64,
    }

    // SAFETY: All accesses through `ptr` go exclusively through `Atomic*` fields
    // in `MirrorHeader` and `&[AtomicU32]` pixel slots, and `ptr` stays valid
    // for the lifetime of `ShmMap`.
    unsafe impl Send for ShmMap {}
    unsafe impl Sync for ShmMap {}

    impl ShmMap {
        fn map(file: File, writable: bool, dev: u64, ino: u64) -> io::Result<Self> {
            let prot = if writable { libc::PROT_READ | libc::PROT_WRITE } else { libc::PROT_READ };
            let ptr = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    TOTAL_SIZE,
                    prot,
                    libc::MAP_SHARED,
                    file.as_raw_fd(),
                    0,
                )
            };
            if ptr == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            Ok(Self {
                _file: file,
                ptr: ptr.cast(),
                len: TOTAL_SIZE,
                dev,
                ino,
            })
        }

        #[inline]
        fn header(&self) -> &MirrorHeader {
            // SAFETY: `self.ptr` is page-aligned (`mmap`), valid for `TOTAL_SIZE >= HEADER_SIZE`,
            // and `MirrorHeader` consists solely of atomic integers.
            unsafe { &*(self.ptr as *const MirrorHeader) }
        }

        #[inline]
        fn slot_pixels(&self, slot: usize) -> &[AtomicU32] {
            debug_assert!(slot < SLOT_COUNT);
            let byte_off = HEADER_SIZE + slot * SLOT_BYTES;
            // SAFETY: `byte_off` is page-aligned (4-byte aligned for `AtomicU32`) and
            // `byte_off + SLOT_BYTES <= TOTAL_SIZE`.
            unsafe { std::slice::from_raw_parts(self.ptr.add(byte_off).cast::<AtomicU32>(), SLOT_PIXELS) }
        }
    }

    impl Drop for ShmMap {
        fn drop(&mut self) {
            unsafe {
                libc::munmap(self.ptr.cast(), self.len);
            }
        }
    }

    fn lstat_path(path: &Path) -> io::Result<libc::stat> {
        let cpath = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"))?;
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::lstat(cpath.as_ptr(), &mut st) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(st)
    }

    fn fstat_file(file: &File) -> io::Result<libc::stat> {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(file.as_raw_fd(), &mut st) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(st)
    }

    fn validate_stat(st: &libc::stat) -> io::Result<(u64, u64)> {
        let mode = st.st_mode as u32;
        if (mode & libc::S_IFMT as u32) != libc::S_IFREG as u32 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "OSD mirror is not a regular file"));
        }
        let my_uid = unsafe { libc::geteuid() };
        if st.st_uid != my_uid {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "OSD mirror owner mismatch"));
        }
        if (mode & 0o077) != 0 {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "OSD mirror permissions too broad"));
        }
        if st.st_size < TOTAL_SIZE as libc::off_t {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "OSD mirror file too small"));
        }
        Ok((st.st_dev as u64, st.st_ino as u64))
    }

    fn reserve_backing_pages(file: &File) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        {
            // Reserve tmpfs backing pages upfront so an ENOSPC condition fails
            // cleanly in `gizlet-castd` instead of delivering SIGBUS to
            // `gizlet-system-ui` when it writes OSD pixels into the mmap.
            let rc = unsafe { libc::fallocate(file.as_raw_fd(), 0, 0, TOTAL_SIZE as libc::off_t) };
            if rc == 0 {
                return Ok(());
            }
            let err = io::Error::last_os_error();
            if !matches!(err.raw_os_error(), Some(libc::EOPNOTSUPP) | Some(libc::ENOSYS)) {
                return Err(err);
            }
        }
        file.set_len(TOTAL_SIZE as u64)
    }

    fn validate_header(map: &ShmMap) -> io::Result<()> {
        let hdr = map.header();
        if hdr.magic.load(Ordering::Acquire) != MAGIC
            || hdr.version.load(Ordering::Relaxed) != VERSION
            || hdr.slot_bytes.load(Ordering::Relaxed) as usize != SLOT_BYTES
        {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid OSD mirror header"));
        }
        Ok(())
    }

    fn open_verified(path: &Path, writable: bool) -> io::Result<ShmMap> {
        let mut opts = OpenOptions::new();
        opts.read(true)
            .write(writable)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
        let file = opts.open(path)?;
        let st = fstat_file(&file)?;
        let (dev, ino) = validate_stat(&st)?;
        let map = ShmMap::map(file, writable, dev, ino)?;
        validate_header(&map)?;
        Ok(map)
    }

    const MAX_CRTC_DIM: u32 = 4096;

    fn validate_geometry(crtc_w: u32, crtc_h: u32, x: i32, y: i32, w: u32, h: u32) -> bool {
        w > 0
            && h > 0
            && w <= MAX_W
            && h <= MAX_H
            && crtc_w > 0
            && crtc_h > 0
            && crtc_w <= MAX_CRTC_DIM
            && crtc_h <= MAX_CRTC_DIM
            && x >= 0
            && y >= 0
            && u64::from(x as u32) + u64::from(w) <= u64::from(crtc_w)
            && u64::from(y as u32) + u64::from(h) <= u64::from(crtc_h)
    }

    fn poll_map_into(
        map: &ShmMap,
        cached_token: Option<u64>,
        frame_buf: &mut OsdFrame,
        check_alive: impl Fn(u32) -> bool,
    ) -> PollResult {
        let hdr = map.header();
        for _ in 0..MAX_READ_RETRIES {
            let packed = hdr.published.load(Ordering::Acquire);
            if (packed & VISIBLE_BIT) == 0 {
                return PollResult::Hidden;
            }
            if cached_token == Some(packed) {
                return PollResult::Unchanged;
            }

            let slot = (packed & SLOT_MASK) as usize;
            let meta = &hdr.slots[slot];
            let s1 = meta.slot_seq.load(Ordering::Acquire);
            if (s1 & 1) != 0 {
                std::hint::spin_loop();
                continue;
            }

            let crtc_w = meta.crtc_w.load(Ordering::Relaxed);
            let crtc_h = meta.crtc_h.load(Ordering::Relaxed);
            let x = meta.x.load(Ordering::Relaxed);
            let y = meta.y.load(Ordering::Relaxed);
            let w = meta.w.load(Ordering::Relaxed);
            let h = meta.h.load(Ordering::Relaxed);
            let owner_pid = meta.owner_pid.load(Ordering::Relaxed);

            if !validate_geometry(crtc_w, crtc_h, x, y, w, h) || owner_pid == 0 || !check_alive(owner_pid) {
                fence(Ordering::Acquire);
                if meta.slot_seq.load(Ordering::Acquire) != s1 {
                    continue;
                }
                return PollResult::Hidden;
            }

            let count = (w as usize) * (h as usize);
            let src = &map.slot_pixels(slot)[..count];
            frame_buf.pixels.resize(count, 0);
            for (dst_px, src_px) in frame_buf.pixels.iter_mut().zip(src.iter()) {
                *dst_px = src_px.load(Ordering::Relaxed);
            }

            fence(Ordering::Acquire);
            let s2 = meta.slot_seq.load(Ordering::Acquire);
            if s1 != s2 {
                continue;
            }

            // Re-verify the published token wasn't cleared to hidden while we read.
            let packed_after = hdr.published.load(Ordering::Acquire);
            if (packed_after & VISIBLE_BIT) == 0 {
                return PollResult::Hidden;
            }

            frame_buf.crtc_w = crtc_w;
            frame_buf.crtc_h = crtc_h;
            frame_buf.x = x;
            frame_buf.y = y;
            frame_buf.w = w;
            frame_buf.h = h;
            return PollResult::Updated { token: packed, owner_pid };
        }

        // Writer flipped repeatedly during read: keep the previously cached frame
        // rather than flickering the OSD off for a single video frame.
        if cached_token.is_some() {
            PollResult::Unchanged
        } else {
            PollResult::Hidden
        }
    }

    /// Removes a stale `osd-mirror.shm` left behind by a crashed `gizlet-castd`.
    pub fn remove_stale(prefix: &Path) {
        remove_stale_at(&mirror_path(prefix));
    }

    pub fn remove_stale_at(path: &Path) {
        let Ok(st) = lstat_path(path) else {
            return;
        };
        let should_remove = match open_verified(path, false) {
            Ok(map) => {
                let host_pid = map.header().host_pid.load(Ordering::Acquire);
                host_pid == 0 || !gizlet_base::process::alive(host_pid)
            }
            // Corrupt or wrong-size leftover owned by us.
            Err(_) => {
                let my_uid = unsafe { libc::geteuid() };
                st.st_uid == my_uid
            }
        };
        if should_remove {
            if let Ok(cur) = lstat_path(path) {
                if cur.st_dev == st.st_dev && cur.st_ino == st.st_ino {
                    let _ = fs::remove_file(path);
                }
            }
        }
    }

    /// Owned shared-memory mirror created by `gizlet-castd` for one active
    /// `CastMode::Screen` session (survives AirPlay reconnects; unlinked on drop).
    pub struct OsdMirrorHost {
        path: PathBuf,
        map: ShmMap,
    }

    impl OsdMirrorHost {
        /// Creates a fresh `0600` sparse shared-memory mirror at `mirror_path(prefix)`.
        pub fn create(prefix: &Path) -> io::Result<Self> {
            Self::create_at(mirror_path(prefix))
        }

        /// Creates a fresh `0600` sparse shared-memory mirror at `path`.
        pub fn create_at(path: PathBuf) -> io::Result<Self> {
            if let Some(dir) = path.parent() {
                fs::create_dir_all(dir)?;
            }
            let pid = std::process::id();
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
            let file_name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("osd-mirror.shm");
            let tmp_path = path.with_file_name(format!(".{file_name}.{pid}.{seq}.tmp"));
            let _ = fs::remove_file(&tmp_path);

            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(&tmp_path)?;

            let init = (|| -> io::Result<Self> {
                file.set_permissions(fs::Permissions::from_mode(0o600))?;
                reserve_backing_pages(&file)?;
                let st = fstat_file(&file)?;
                let (dev, ino) = validate_stat(&st)?;

                // Initialize header via a temporary RW mapping before exposing the path.
                {
                    let rw_file = file.try_clone()?;
                    let rw = ShmMap::map(rw_file, true, dev, ino)?;
                    let hdr = rw.header();
                    hdr.version.store(VERSION, Ordering::Relaxed);
                    hdr.slot_bytes.store(SLOT_BYTES as u32, Ordering::Relaxed);
                    hdr.host_pid.store(pid, Ordering::Relaxed);
                    hdr._pad.store(0, Ordering::Relaxed);
                    hdr.published.store(0, Ordering::Relaxed);
                    for slot in &hdr.slots {
                        slot.slot_seq.store(0, Ordering::Relaxed);
                        slot.crtc_w.store(0, Ordering::Relaxed);
                        slot.crtc_h.store(0, Ordering::Relaxed);
                        slot.x.store(0, Ordering::Relaxed);
                        slot.y.store(0, Ordering::Relaxed);
                        slot.w.store(0, Ordering::Relaxed);
                        slot.h.store(0, Ordering::Relaxed);
                        slot.owner_pid.store(0, Ordering::Relaxed);
                    }
                    hdr.magic.store(MAGIC, Ordering::Release);
                }

                fs::rename(&tmp_path, &path)?;
                let ro = ShmMap::map(file, false, dev, ino)?;
                Ok(Self { path, map: ro })
            })();

            if init.is_err() {
                let _ = fs::remove_file(&tmp_path);
            }
            init
        }

        pub fn path(&self) -> &Path {
            &self.path
        }

        /// Polls the mirror for an updated OSD frame, copying pixels into `frame_buf`
        /// only when the published token changed.
        pub fn poll_into(&self, cached_token: Option<u64>, frame_buf: &mut OsdFrame) -> PollResult {
            poll_map_into(&self.map, cached_token, frame_buf, gizlet_base::process::alive)
        }

        #[cfg(test)]
        pub(crate) fn poll_into_with_alive(
            &self,
            cached_token: Option<u64>,
            frame_buf: &mut OsdFrame,
            check_alive: impl Fn(u32) -> bool,
        ) -> PollResult {
            poll_map_into(&self.map, cached_token, frame_buf, check_alive)
        }
    }

    impl Drop for OsdMirrorHost {
        fn drop(&mut self) {
            if let Ok(st) = lstat_path(&self.path) {
                if st.st_dev as u64 == self.map.dev && st.st_ino as u64 == self.map.ino {
                    let _ = fs::remove_file(&self.path);
                }
            }
        }
    }

    /// Standalone read-only attachment to an existing OSD mirror file.
    pub struct OsdMirrorReader {
        map: ShmMap,
    }

    impl OsdMirrorReader {
        pub fn open(path: &Path) -> io::Result<Self> {
            Ok(Self { map: open_verified(path, false)? })
        }

        pub fn poll_into(&self, cached_token: Option<u64>, frame_buf: &mut OsdFrame) -> PollResult {
            poll_map_into(&self.map, cached_token, frame_buf, gizlet_base::process::alive)
        }
    }

    /// Lazy writer embedded in [`crate::osd::linux::HardwareOsd`].
    ///
    /// Does nothing when no screen-casting mirror exists; automatically attaches
    /// and follows inode rotations when `gizlet-castd` starts or restarts, and
    /// unmaps immediately when the mirror disappears or its host dies.
    pub struct OsdMirrorWriter {
        path: PathBuf,
        map: Option<ShmMap>,
    }

    impl OsdMirrorWriter {
        pub fn new(path: PathBuf) -> Self {
            Self { path, map: None }
        }

        fn ensure_attached(&mut self) -> Option<&ShmMap> {
            let st = match lstat_path(&self.path) {
                Ok(st) => st,
                Err(_) => {
                    self.map = None;
                    return None;
                }
            };
            let target_dev = st.st_dev as u64;
            let target_ino = st.st_ino as u64;
            let need_open = self.map.as_ref().is_none_or(|m| m.dev != target_dev || m.ino != target_ino);
            if need_open {
                self.map = open_verified(&self.path, true).ok();
            }
            if let Some(m) = self.map.as_ref() {
                let host_pid = m.header().host_pid.load(Ordering::Acquire);
                if host_pid == 0 || !gizlet_base::process::alive(host_pid) {
                    self.map = None;
                    return None;
                }
            }
            self.map.as_ref()
        }

        /// Mirrors a premultiplied ARGB8888 `base` canvas (with optional fade `alpha`
        /// and vertical shift `dy`) into the inactive ping-pong slot and publishes it.
        pub fn publish(
            &mut self,
            crtc_w: u32,
            crtc_h: u32,
            win_x: i32,
            win_y: i32,
            base: &Canvas,
            alpha: u8,
            dy: i32,
        ) {
            if alpha == 0 {
                self.hide();
                return;
            }
            let w = base.w;
            let h = base.h;
            if !validate_geometry(crtc_w, crtc_h, win_x, win_y, w, h)
                || base.px.len() < (w as usize).saturating_mul(h as usize)
            {
                return;
            }
            let Some(map) = self.ensure_attached() else {
                return;
            };
            Self::publish_into_map(map, crtc_w, crtc_h, win_x, win_y, base, alpha, dy, std::process::id());
        }

        #[allow(clippy::too_many_arguments)]
        fn publish_into_map(
            map: &ShmMap,
            crtc_w: u32,
            crtc_h: u32,
            win_x: i32,
            win_y: i32,
            base: &Canvas,
            alpha: u8,
            dy: i32,
            owner_pid: u32,
        ) {
            let hdr = map.header();
            // Always write into the slot that is NOT currently published so readers
            // on the live slot never contend with pixel writes (even after a prior crash).
            let prev_pub = hdr.published.load(Ordering::Relaxed);
            let active_slot = (prev_pub & SLOT_MASK) as usize;
            let slot = 1 - active_slot;
            let meta = &hdr.slots[slot];

            // Mark slot as writing (strictly greater odd sequence) before touching pixels.
            let prev_seq = meta.slot_seq.load(Ordering::Relaxed);
            let writing_seq = prev_seq.wrapping_add(1) | 1;
            meta.slot_seq.store(writing_seq, Ordering::Release);
            fence(Ordering::SeqCst);

            let w = base.w as usize;
            let h = base.h as usize;
            let dst = map.slot_pixels(slot);
            if alpha == 255 && dy == 0 {
                let n = w * h;
                for (d, &px) in dst[..n].iter().zip(base.px[..n].iter()) {
                    d.store(px, Ordering::Relaxed);
                }
            } else {
                let a = u32::from(alpha);
                for dst_y in 0..h {
                    let dst_row = &dst[dst_y * w..(dst_y + 1) * w];
                    let src_y = dst_y as i32 - dy;
                    if src_y < 0 || src_y >= h as i32 {
                        for d in dst_row {
                            d.store(0, Ordering::Relaxed);
                        }
                        continue;
                    }
                    let src_row = &base.px[(src_y as usize) * w..(src_y as usize + 1) * w];
                    if alpha == 255 {
                        for (d, &px) in dst_row.iter().zip(src_row.iter()) {
                            d.store(px, Ordering::Relaxed);
                        }
                    } else {
                        for (d, &px) in dst_row.iter().zip(src_row.iter()) {
                            d.store(crate::osd::scale_premul_pixel(px, a), Ordering::Relaxed);
                        }
                    }
                }
            }

            meta.crtc_w.store(crtc_w, Ordering::Relaxed);
            meta.crtc_h.store(crtc_h, Ordering::Relaxed);
            meta.x.store(win_x, Ordering::Relaxed);
            meta.y.store(win_y, Ordering::Relaxed);
            meta.w.store(base.w, Ordering::Relaxed);
            meta.h.store(base.h, Ordering::Relaxed);
            meta.owner_pid.store(owner_pid, Ordering::Relaxed);

            fence(Ordering::Release);
            meta.slot_seq.store(writing_seq.wrapping_add(1), Ordering::Release);

            // Atomically publish `(next_seq, visible=1, active_slot=slot)`.
            let next_pub_seq = (prev_pub >> SEQ_SHIFT).wrapping_add(1);
            let packed = (next_pub_seq << SEQ_SHIFT) | VISIBLE_BIT | (slot as u64 & SLOT_MASK);
            hdr.published.store(packed, Ordering::Release);
        }

        /// Marks the mirrored OSD as hidden.
        pub fn hide(&mut self) {
            let Some(map) = self.ensure_attached() else {
                return;
            };
            let hdr = map.header();
            let prev_pub = hdr.published.load(Ordering::Relaxed);
            let next_pub_seq = (prev_pub >> SEQ_SHIFT).wrapping_add(1);
            hdr.published.store(next_pub_seq << SEQ_SHIFT, Ordering::Release);
        }

        #[cfg(test)]
        #[allow(clippy::too_many_arguments)]
        pub(crate) fn publish_with_pid(
            &mut self,
            crtc_w: u32,
            crtc_h: u32,
            win_x: i32,
            win_y: i32,
            base: &Canvas,
            alpha: u8,
            dy: i32,
            owner_pid: u32,
        ) {
            if let Some(map) = self.ensure_attached() {
                Self::publish_into_map(map, crtc_w, crtc_h, win_x, win_y, base, alpha, dy, owner_pid);
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;

        fn temp_path(tag: &str) -> PathBuf {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("gizlet-osd-mirror-{tag}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            dir.join("osd-mirror.shm")
        }

        #[test]
        fn host_create_publish_read_cache_hide_and_drop_lifecycle() {
            let path = temp_path("lifecycle");
            let mut writer = OsdMirrorWriter::new(path.clone());

            // Before host starts, writer is a silent no-op and never creates the file.
            let mut canvas = Canvas::new(8, 4);
            canvas.px.fill(0xff11_2233);
            writer.publish(640, 480, 16, 20, &canvas, 255, 0);
            assert!(!path.exists());

            let host = OsdMirrorHost::create_at(path.clone()).unwrap();
            let meta = fs::symlink_metadata(&path).unwrap();
            assert_eq!(meta.permissions().mode() & 0o777, 0o600);

            let mut frame = OsdFrame::default();
            assert_eq!(host.poll_into(None, &mut frame), PollResult::Hidden);

            writer.publish(640, 480, 16, 20, &canvas, 255, 0);
            let token1 = match host.poll_into(None, &mut frame) {
                PollResult::Updated { token, owner_pid } => {
                    assert_eq!(owner_pid, std::process::id());
                    token
                }
                other => panic!("expected Updated, got {other:?}"),
            };
            assert_eq!((frame.crtc_w, frame.crtc_h, frame.x, frame.y, frame.w, frame.h), (640, 480, 16, 20, 8, 4));
            assert_eq!(frame.pixels.len(), 32);
            assert!(frame.pixels.iter().all(|&p| p == 0xff11_2233));

            // Polling with the same token hits the O(1) cache path.
            assert_eq!(host.poll_into(Some(token1), &mut frame), PollResult::Unchanged);

            // Standalone read-only reader sees the same frame.
            let reader = OsdMirrorReader::open(&path).unwrap();
            let mut rframe = OsdFrame::default();
            assert!(matches!(reader.poll_into(None, &mut rframe), PollResult::Updated { .. }));
            assert_eq!(rframe, frame);

            // Faded & shifted publish matches blit_scaled_shifted semantics.
            writer.publish(640, 480, 16, 20, &canvas, 128, 1);
            let token2 = match host.poll_into(Some(token1), &mut frame) {
                PollResult::Updated { token, .. } => token,
                other => panic!("expected Updated after fade/shift, got {other:?}"),
            };
            assert_ne!(token1, token2);
            // Row 0 shifted out -> transparent; row 1 scaled by 128/255.
            assert!(frame.pixels[..8].iter().all(|&p| p == 0));
            let expected = crate::osd::scale_premul_pixel(0xff11_2233, 128);
            assert!(frame.pixels[8..].iter().all(|&p| p == expected));

            // Hide transitions back to Hidden immediately.
            writer.hide();
            assert_eq!(host.poll_into(Some(token2), &mut frame), PollResult::Hidden);

            // Dropping the host removes the mirror file.
            drop(host);
            assert!(!path.exists());
            let _ = fs::remove_dir_all(path.parent().unwrap());
        }

        #[test]
        fn writer_follows_host_restart_and_ignores_dead_owner_pid() {
            let path = temp_path("restart");
            let mut writer = OsdMirrorWriter::new(path.clone());
            let mut canvas = Canvas::new(4, 4);
            canvas.px.fill(0xffaa_bbcc);

            let host1 = OsdMirrorHost::create_at(path.clone()).unwrap();
            writer.publish(640, 480, 0, 0, &canvas, 255, 0);
            let mut frame = OsdFrame::default();
            assert!(matches!(host1.poll_into(None, &mut frame), PollResult::Updated { .. }));

            // Replace with a second host (new inode) before dropping host1:
            // dropping host1 must NOT unlink host2's file.
            let host2 = OsdMirrorHost::create_at(path.clone()).unwrap();
            drop(host1);
            assert!(path.exists());

            // Existing writer automatically detects the new inode and publishes to host2.
            canvas.px.fill(0xff44_5566);
            writer.publish(640, 480, 0, 0, &canvas, 255, 0);
            assert!(matches!(host2.poll_into(None, &mut frame), PollResult::Updated { .. }));
            assert!(frame.pixels.iter().all(|&p| p == 0xff44_5566));

            // Dead writer PID is treated as hidden so crashes never leave a stuck OSD.
            writer.publish_with_pid(640, 480, 0, 0, &canvas, 255, 0, 999_999);
            assert_eq!(
                host2.poll_into_with_alive(None, &mut frame, |_| false),
                PollResult::Hidden
            );

            drop(host2);
            assert!(!path.exists());
            let _ = fs::remove_dir_all(path.parent().unwrap());
        }

        #[test]
        fn writer_refuses_symlinks_and_world_readable_files() {
            let path = temp_path("security");
            let dir = path.parent().unwrap();
            fs::create_dir_all(dir).unwrap();

            // 1. Symlink trap must be rejected.
            let real = dir.join("decoy");
            fs::write(&real, b"decoy").unwrap();
            std::os::unix::fs::symlink(&real, &path).unwrap();
            assert!(open_verified(&path, true).is_err());

            // 2. Host creation replaces a pre-existing symlink atomically with a 0600 regular file.
            let host = OsdMirrorHost::create_at(path.clone()).unwrap();
            assert!(fs::symlink_metadata(&path).unwrap().file_type().is_file());
            assert_eq!(fs::read(&real).unwrap(), b"decoy");

            // 3. Widening permissions to 0644 causes open_verified to refuse.
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            assert!(open_verified(&path, true).is_err());
            assert!(open_verified(&path, false).is_err());

            drop(host);
            let _ = fs::remove_dir_all(dir);
        }

        #[test]
        fn concurrent_ping_pong_reads_never_observe_torn_frames() {
            let path = temp_path("concurrent");
            let host = Arc::new(OsdMirrorHost::create_at(path.clone()).unwrap());
            let done = Arc::new(AtomicBool::new(false));

            let reader_host = Arc::clone(&host);
            let reader_done = Arc::clone(&done);
            let reader = std::thread::spawn(move || {
                let mut frame = OsdFrame::default();
                let mut token = None;
                let mut observed = 0usize;
                while !reader_done.load(Ordering::Relaxed) {
                    if let PollResult::Updated { token: next, .. } = reader_host.poll_into(token, &mut frame) {
                        token = Some(next);
                        observed += 1;
                        // Every pixel in a published frame is identical; a torn frame would mix colors.
                        let first = frame.pixels[0];
                        assert!(
                            frame.pixels.iter().all(|&p| p == first),
                            "torn OSD frame observed after {observed} snapshots"
                        );
                    }
                }
                observed
            });

            let mut writer = OsdMirrorWriter::new(path.clone());
            let mut canvas = Canvas::new(64, 32);
            for i in 1u32..=200 {
                let color = 0xff00_0000 | ((i & 0xff) << 16) | (((i * 3) & 0xff) << 8) | ((i * 7) & 0xff);
                canvas.px.fill(color);
                writer.publish(640, 480, 0, 0, &canvas, 255, 0);
            }
            done.store(true, Ordering::Relaxed);
            let _ = reader.join().unwrap();

            drop(host);
            let _ = fs::remove_dir_all(path.parent().unwrap());
        }
    }
}

#[cfg(unix)]
pub use unix::{remove_stale, remove_stale_at, OsdMirrorHost, OsdMirrorReader, OsdMirrorWriter};
