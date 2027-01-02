//! Shared Linux DRM/KMS device discovery, non-master opening, and UAPI helpers.
//!
//! Single source of truth for enumerating `/dev/dri/card<N>` nodes, opening DRM
//! cards without stealing `DRM_MASTER`, querying CRTCs and universal planes,
//! and selecting an active KMS card across multi-GPU SoCs (e.g. Allwinner H700
//! where `/dev/dri/card0` is render-only `panfrost` and `/dev/dri/card1` is
//! `sun4i-drm`).

use std::path::{Path, PathBuf};

/// Linux UAPI `enum drm_plane_type` values from the DRM plane `"type"` property.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaneType {
    Overlay,
    Primary,
    Cursor,
    Unknown(u64),
}

impl PlaneType {
    pub fn from_uapi(value: u64) -> Self {
        match value {
            0 => Self::Overlay,
            1 => Self::Primary,
            2 => Self::Cursor,
            other => Self::Unknown(other),
        }
    }
}

/// Returns `/dev/dri/cardN` entries under `dri_dir`, sorted numerically by `N`.
pub fn discover_cards(dri_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dri_dir) else {
        return Vec::new();
    };
    let mut cards: Vec<(u32, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let text = name.to_str()?;
            let suffix = text.strip_prefix("card")?;
            if suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let idx = suffix.parse::<u32>().ok()?;
            Some((idx, entry.path()))
        })
        .collect();
    cards.sort_by_key(|(idx, _)| *idx);
    cards.into_iter().map(|(_, path)| path).collect()
}

/// Extracts the NUL-terminated ASCII name from a fixed-size DRM property buffer.
pub fn cstr_bytes(buf: &[u8]) -> &[u8] {
    let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    &buf[..len]
}

/// Readiness rank of a KMS-capable DRM card during multi-card selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum KmsCardRank {
    /// Has universal planes (`count_planes > 0`), but none currently scans out a framebuffer.
    Idle = 0,
    /// Has an active non-primary plane (`fb_id != 0`), such as an overlay or cursor.
    ActiveOther = 1,
    /// Has an active `DRM_PLANE_TYPE_PRIMARY` scanout plane (`fb_id != 0`).
    ActivePrimary = 2,
}

/// A probed KMS card candidate returned by `probe` inside [`select_kms_card`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KmsCardCandidate<T> {
    pub handle: T,
    /// Universal plane IDs on this card with `Primary` planes ordered first.
    pub plane_ids: Vec<u32>,
    pub rank: KmsCardRank,
}

/// Selects the best usable KMS card from numerically sorted `cards`.
///
/// Short-circuits immediately on the first [`KmsCardRank::ActivePrimary`] card
/// so single-KMS systems (e.g. RK3326 `card0`) and H700 (`card1`) perform no
/// extra probes. Otherwise keeps the highest-ranked card (earliest card wins
/// ties), dropping superseded handles immediately so no file descriptor leaks.
pub fn select_kms_card<T, F>(
    cards: &[PathBuf],
    mut probe: F,
) -> Result<KmsCardCandidate<T>, String>
where
    F: FnMut(&Path) -> Result<KmsCardCandidate<T>, String>,
{
    if cards.is_empty() {
        return Err("no /dev/dri/card* devices found".into());
    }
    let mut best: Option<KmsCardCandidate<T>> = None;
    let mut attempts = Vec::new();

    for path in cards {
        match probe(path) {
            Ok(cand) if cand.plane_ids.is_empty() => {
                attempts.push(format!("{}: 0 DRM planes", path.display()));
            }
            Ok(cand) if cand.rank == KmsCardRank::ActivePrimary => {
                return Ok(cand);
            }
            Ok(cand) => {
                if best.as_ref().is_none_or(|cur| cand.rank > cur.rank) {
                    best = Some(cand);
                }
            }
            Err(err) => {
                attempts.push(format!("{}: {err}", path.display()));
            }
        }
    }

    best.ok_or_else(|| format!("no usable DRM KMS device found ({})", attempts.join("; ")))
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::ffi::CString;
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::ffi::OsStrExt;

    pub const IOC_NONE: u32 = 0;
    pub const IOC_WRITE: u32 = 1;
    pub const IOC_READ: u32 = 2;

    pub const fn ioc(dir: u32, ty: u8, nr: u8, size: usize) -> libc::c_ulong {
        ((dir << 30) | ((size as u32) << 16) | ((ty as u32) << 8) | (nr as u32)) as libc::c_ulong
    }

    pub const fn io_none(ty: u8, nr: u8) -> libc::c_ulong {
        ioc(IOC_NONE, ty, nr, 0)
    }

    pub const fn iow<T>(ty: u8, nr: u8) -> libc::c_ulong {
        ioc(IOC_WRITE, ty, nr, std::mem::size_of::<T>())
    }

    pub const fn iowr<T>(ty: u8, nr: u8) -> libc::c_ulong {
        ioc(IOC_READ | IOC_WRITE, ty, nr, std::mem::size_of::<T>())
    }

    pub const DRM_IOCTL_SET_CLIENT_CAP: libc::c_ulong = iow::<DrmSetClientCap>(b'd', 0x0d);
    pub const DRM_IOCTL_SET_MASTER: libc::c_ulong = io_none(b'd', 0x1e);
    pub const DRM_IOCTL_DROP_MASTER: libc::c_ulong = io_none(b'd', 0x1f);
    pub const DRM_IOCTL_MODE_GETRESOURCES: libc::c_ulong = iowr::<DrmModeCardRes>(b'd', 0xA0);
    pub const DRM_IOCTL_MODE_GETCRTC: libc::c_ulong = iowr::<DrmModeCrtc>(b'd', 0xA1);
    pub const DRM_IOCTL_MODE_GETPROPERTY: libc::c_ulong = iowr::<DrmModeGetProperty>(b'd', 0xAA);
    pub const DRM_IOCTL_MODE_GETPLANERESOURCES: libc::c_ulong = iowr::<DrmModeGetPlaneRes>(b'd', 0xB5);
    pub const DRM_IOCTL_MODE_GETPLANE: libc::c_ulong = iowr::<DrmModeGetPlane>(b'd', 0xB6);
    pub const DRM_IOCTL_MODE_OBJ_GETPROPERTIES: libc::c_ulong = iowr::<DrmModeObjGetProperties>(b'd', 0xB9);

    pub const DRM_CLIENT_CAP_UNIVERSAL_PLANES: u64 = 2;
    pub const DRM_MODE_OBJECT_PLANE: u32 = 0xeeee_eeee;
    pub const DRM_PROP_NAME_LEN: usize = 32;

    pub const MAX_CRTCS: usize = 32;
    pub const MAX_PLANES: usize = 128;
    pub const MAX_PROPS: usize = 256;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct DrmSetClientCap {
        pub capability: u64,
        pub value: u64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct DrmModeCardRes {
        pub fb_id_ptr: u64,
        pub crtc_id_ptr: u64,
        pub connector_id_ptr: u64,
        pub encoder_id_ptr: u64,
        pub count_fbs: u32,
        pub count_crtcs: u32,
        pub count_connectors: u32,
        pub count_encoders: u32,
        pub min_width: u32,
        pub max_width: u32,
        pub min_height: u32,
        pub max_height: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct DrmModeGetPlaneRes {
        pub plane_id_ptr: u64,
        pub count_planes: u32,
        pub _pad: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct DrmModeGetPlane {
        pub plane_id: u32,
        pub crtc_id: u32,
        pub fb_id: u32,
        pub possible_crtcs: u32,
        pub gamma_size: u32,
        pub count_format_types: u32,
        pub format_type_ptr: u64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct DrmModeObjGetProperties {
        pub props_ptr: u64,
        pub prop_values_ptr: u64,
        pub count_props: u32,
        pub obj_id: u32,
        pub obj_type: u32,
        pub _pad: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct DrmModeGetProperty {
        pub values_ptr: u64,
        pub enum_blob_ptr: u64,
        pub prop_id: u32,
        pub flags: u32,
        pub name: [u8; DRM_PROP_NAME_LEN],
        pub count_values: u32,
        pub count_enum_blobs: u32,
    }

    impl Default for DrmModeGetProperty {
        fn default() -> Self {
            Self {
                values_ptr: 0,
                enum_blob_ptr: 0,
                prop_id: 0,
                flags: 0,
                name: [0; DRM_PROP_NAME_LEN],
                count_values: 0,
                count_enum_blobs: 0,
            }
        }
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct DrmModeModeInfo {
        pub clock: u32,
        pub hdisplay: u16,
        pub hsync_start: u16,
        pub hsync_end: u16,
        pub htotal: u16,
        pub hskew: u16,
        pub vdisplay: u16,
        pub vsync_start: u16,
        pub vsync_end: u16,
        pub vtotal: u16,
        pub vscan: u16,
        pub vrefresh: u32,
        pub flags: u32,
        pub type_: u32,
        pub name: [u8; 32],
    }

    impl Default for DrmModeModeInfo {
        fn default() -> Self {
            Self {
                clock: 0,
                hdisplay: 0,
                hsync_start: 0,
                hsync_end: 0,
                htotal: 0,
                hskew: 0,
                vdisplay: 0,
                vsync_start: 0,
                vsync_end: 0,
                vtotal: 0,
                vscan: 0,
                vrefresh: 0,
                flags: 0,
                type_: 0,
                name: [0; 32],
            }
        }
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct DrmModeCrtc {
        pub set_connectors_ptr: u64,
        pub count_connectors: u32,
        pub crtc_id: u32,
        pub fb_id: u32,
        pub x: u32,
        pub y: u32,
        pub gamma_size: u32,
        pub mode_valid: u32,
        pub mode: DrmModeModeInfo,
    }

    // Kernel UAPI ABI layout assertions matching <drm/drm.h> & <drm/drm_mode.h>.
    const _: () = assert!(std::mem::size_of::<DrmSetClientCap>() == 16);
    const _: () = assert!(std::mem::size_of::<DrmModeCardRes>() == 64);
    const _: () = assert!(std::mem::size_of::<DrmModeModeInfo>() == 68);
    const _: () = assert!(std::mem::size_of::<DrmModeCrtc>() == 104);
    const _: () = assert!(std::mem::size_of::<DrmModeGetPlaneRes>() == 16);
    const _: () = assert!(std::mem::size_of::<DrmModeGetPlane>() == 32);
    const _: () = assert!(std::mem::size_of::<DrmModeObjGetProperties>() == 32);
    const _: () = assert!(std::mem::size_of::<DrmModeGetProperty>() == 64);

    /// Invokes a pointer-argument DRM/DMA-BUF ioctl, retrying on `EINTR`.
    pub unsafe fn ioctl_ptr<T>(fd: RawFd, req: libc::c_ulong, arg: *mut T) -> Result<(), i32> {
        loop {
            if libc::ioctl(fd, req, arg) == 0 {
                return Ok(());
            }
            let err = io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
            if err != libc::EINTR {
                return Err(err);
            }
        }
    }

    /// Invokes a no-argument DRM ioctl, retrying on `EINTR`.
    pub unsafe fn ioctl_none(fd: RawFd, req: libc::c_ulong) -> Result<(), i32> {
        loop {
            if libc::ioctl(fd, req, 0 as libc::c_ulong) == 0 {
                return Ok(());
            }
            let err = io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
            if err != libc::EINTR {
                return Err(err);
            }
        }
    }

    /// Opens a `/dev/dri/cardN` node with `O_RDWR | O_CLOEXEC` and immediately
    /// drops `DRM_MASTER` if the kernel auto-granted it on open.
    pub fn open_non_master(path: &Path) -> io::Result<OwnedFd> {
        let cpath = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "DRM device path contains NUL"))?;
        let fd = unsafe { libc::open(cpath.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let owned = unsafe { OwnedFd::from_raw_fd(fd) };
        let _ = unsafe { ioctl_none(owned.as_raw_fd(), DRM_IOCTL_DROP_MASTER) };
        Ok(owned)
    }

    /// Returns all CRTC IDs on `fd`, or an empty list on non-KMS nodes.
    pub fn list_crtcs(fd: RawFd) -> Vec<u32> {
        let mut res = DrmModeCardRes::default();
        if unsafe { ioctl_ptr(fd, DRM_IOCTL_MODE_GETRESOURCES, &mut res) }.is_err() {
            return Vec::new();
        }
        let count = (res.count_crtcs as usize).min(MAX_CRTCS);
        if count == 0 {
            return Vec::new();
        }
        let mut crtcs = vec![0u32; count];
        let mut fetch = DrmModeCardRes {
            crtc_id_ptr: crtcs.as_mut_ptr() as u64,
            count_crtcs: count as u32,
            ..Default::default()
        };
        if unsafe { ioctl_ptr(fd, DRM_IOCTL_MODE_GETRESOURCES, &mut fetch) }.is_err() {
            return Vec::new();
        }
        crtcs.truncate((fetch.count_crtcs as usize).min(count));
        crtcs
    }

    /// Queries a single CRTC by ID using `DRM_IOCTL_MODE_GETCRTC`.
    pub fn query_crtc(fd: RawFd, crtc_id: u32) -> Option<DrmModeCrtc> {
        let mut crtc = DrmModeCrtc { crtc_id, ..Default::default() };
        unsafe { ioctl_ptr(fd, DRM_IOCTL_MODE_GETCRTC, &mut crtc) }.ok()?;
        Some(crtc)
    }

    /// Finds an active CRTC (`mode_valid != 0`) on `fd`, preferring one with a bound `fb_id != 0`.
    pub fn find_active_crtc(fd: RawFd) -> Option<(u32, bool)> {
        let mut fallback = None;
        for crtc_id in list_crtcs(fd) {
            if let Some(crtc) = query_crtc(fd, crtc_id) {
                if crtc.mode_valid != 0 {
                    if crtc.fb_id != 0 {
                        return Some((crtc_id, true));
                    }
                    fallback.get_or_insert((crtc_id, false));
                }
            }
        }
        fallback
    }

    /// Reads the active CRTC's physical display dimensions `(width, height)` across
    /// `/dev/dri/card*` without acquiring `DRM_MASTER`. Prefers a CRTC with a live
    /// framebuffer, falling back to any CRTC carrying a valid mode.
    pub fn active_crtc_mode_size(dri_dir: &Path) -> Option<(u32, u32)> {
        let mut fallback: Option<(u32, u32)> = None;
        for path in discover_cards(dri_dir) {
            let Ok(fd) = open_non_master(&path) else {
                continue;
            };
            for crtc_id in list_crtcs(fd.as_raw_fd()) {
                let Some(crtc) = query_crtc(fd.as_raw_fd(), crtc_id) else {
                    continue;
                };
                if crtc.mode_valid != 0 && crtc.mode.hdisplay > 0 && crtc.mode.vdisplay > 0 {
                    let size = (u32::from(crtc.mode.hdisplay), u32::from(crtc.mode.vdisplay));
                    if crtc.fb_id != 0 {
                        return Some(size);
                    }
                    fallback.get_or_insert(size);
                }
            }
        }
        fallback
    }

    /// Enables universal planes (best-effort) and enumerates DRM plane IDs on `fd`.
    pub fn list_plane_ids(fd: RawFd) -> io::Result<Vec<u32>> {
        let mut cap = DrmSetClientCap {
            capability: DRM_CLIENT_CAP_UNIVERSAL_PLANES,
            value: 1,
        };
        let _ = unsafe { ioctl_ptr(fd, DRM_IOCTL_SET_CLIENT_CAP, &mut cap) };

        let mut pres = DrmModeGetPlaneRes::default();
        unsafe { ioctl_ptr(fd, DRM_IOCTL_MODE_GETPLANERESOURCES, &mut pres) }
            .map_err(io::Error::from_raw_os_error)?;
        let count = (pres.count_planes as usize).min(MAX_PLANES);
        if count == 0 {
            return Ok(Vec::new());
        }
        let mut plane_ids = vec![0u32; count];
        let mut fetch = DrmModeGetPlaneRes {
            plane_id_ptr: plane_ids.as_mut_ptr() as u64,
            count_planes: count as u32,
            _pad: 0,
        };
        unsafe { ioctl_ptr(fd, DRM_IOCTL_MODE_GETPLANERESOURCES, &mut fetch) }
            .map_err(io::Error::from_raw_os_error)?;
        plane_ids.truncate((fetch.count_planes as usize).min(count));
        Ok(plane_ids)
    }

    /// Queries the `"type"` property of `plane_id`, caching the card's `"type"` property ID.
    pub fn query_plane_type(fd: RawFd, plane_id: u32, type_prop_id: &mut Option<u32>) -> Option<PlaneType> {
        let mut query = DrmModeObjGetProperties {
            obj_id: plane_id,
            obj_type: DRM_MODE_OBJECT_PLANE,
            ..Default::default()
        };
        unsafe { ioctl_ptr(fd, DRM_IOCTL_MODE_OBJ_GETPROPERTIES, &mut query) }.ok()?;
        let count = (query.count_props as usize).min(MAX_PROPS);
        if count == 0 {
            return None;
        }
        let mut props = vec![0u32; count];
        let mut values = vec![0u64; count];
        let mut fetch = DrmModeObjGetProperties {
            props_ptr: props.as_mut_ptr() as u64,
            prop_values_ptr: values.as_mut_ptr() as u64,
            count_props: count as u32,
            obj_id: plane_id,
            obj_type: DRM_MODE_OBJECT_PLANE,
            _pad: 0,
        };
        unsafe { ioctl_ptr(fd, DRM_IOCTL_MODE_OBJ_GETPROPERTIES, &mut fetch) }.ok()?;
        let n = (fetch.count_props as usize).min(count);

        if let Some(known_id) = *type_prop_id {
            for i in 0..n {
                if props[i] == known_id {
                    return Some(PlaneType::from_uapi(values[i]));
                }
            }
        }
        for i in 0..n {
            let mut prop = DrmModeGetProperty { prop_id: props[i], ..Default::default() };
            if unsafe { ioctl_ptr(fd, DRM_IOCTL_MODE_GETPROPERTY, &mut prop) }.is_ok()
                && cstr_bytes(&prop.name) == b"type"
            {
                *type_prop_id = Some(props[i]);
                return Some(PlaneType::from_uapi(values[i]));
            }
        }
        None
    }

    /// An open non-master KMS DRM card with its universal planes ordered primary-first.
    pub struct KmsCard {
        pub fd: OwnedFd,
        pub path: PathBuf,
        pub plane_ids: Vec<u32>,
    }

    /// Probes `/dev/dri/card*` under `dri_dir` in numeric order, skipping render-only
    /// nodes (e.g. `panfrost` on Allwinner H700 `card0`) and returning the highest-ranked
    /// KMS card with `DRM_PLANE_TYPE_PRIMARY` planes ordered ahead of overlays/cursors.
    pub fn open_kms_card(dri_dir: &Path) -> Result<KmsCard, String> {
        let cards = discover_cards(dri_dir);
        let chosen = select_kms_card(&cards, |path| {
            let fd = open_non_master(path).map_err(|e| format!("open failed: {e}"))?;
            let raw_planes = list_plane_ids(fd.as_raw_fd())
                .map_err(|e| format!("GETPLANERESOURCES failed: {e}"))?;
            if raw_planes.is_empty() {
                return Ok(KmsCardCandidate {
                    handle: (fd, path.to_path_buf()),
                    plane_ids: Vec::new(),
                    rank: KmsCardRank::Idle,
                });
            }

            let mut type_prop_id = None;
            let mut primary = Vec::with_capacity(raw_planes.len());
            let mut others = Vec::with_capacity(raw_planes.len());
            let mut rank = KmsCardRank::Idle;

            for pid in raw_planes {
                let is_primary = query_plane_type(fd.as_raw_fd(), pid, &mut type_prop_id)
                    == Some(PlaneType::Primary);
                if is_primary {
                    primary.push(pid);
                } else {
                    others.push(pid);
                }
                let want_probe = (is_primary && rank < KmsCardRank::ActivePrimary)
                    || (!is_primary && rank < KmsCardRank::ActiveOther);
                if want_probe {
                    let mut pl = DrmModeGetPlane { plane_id: pid, ..Default::default() };
                    if unsafe { ioctl_ptr(fd.as_raw_fd(), DRM_IOCTL_MODE_GETPLANE, &mut pl) }.is_ok()
                        && pl.fb_id != 0
                    {
                        rank = if is_primary {
                            KmsCardRank::ActivePrimary
                        } else {
                            KmsCardRank::ActiveOther
                        };
                    }
                }
            }
            primary.extend(others);

            Ok(KmsCardCandidate {
                handle: (fd, path.to_path_buf()),
                plane_ids: primary,
                rank,
            })
        })?;

        Ok(KmsCard {
            fd: chosen.handle.0,
            path: chosen.handle.1,
            plane_ids: chosen.plane_ids,
        })
    }
}

#[cfg(target_os = "linux")]
pub use linux::*;

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    /// Tracks handle drops to prove non-selected card descriptors are always closed.
    struct TrackedHandle {
        name: &'static str,
        dropped: Rc<RefCell<Vec<&'static str>>>,
    }

    impl Drop for TrackedHandle {
        fn drop(&mut self) {
            self.dropped.borrow_mut().push(self.name);
        }
    }

    fn tracked(name: &'static str, dropped: &Rc<RefCell<Vec<&'static str>>>) -> TrackedHandle {
        TrackedHandle { name, dropped: Rc::clone(dropped) }
    }

    #[test]
    fn discover_cards_filters_and_sorts_numerically() {
        let dir = std::env::temp_dir().join(format!("gizlet-drm-cards-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["card10", "card2", "card0", "renderD128", "card", "card0a", "by-path"] {
            std::fs::write(dir.join(name), b"").unwrap();
        }
        let found: Vec<String> = discover_cards(&dir)
            .into_iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(found, vec!["card0", "card2", "card10"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cstr_bytes_stops_at_first_nul() {
        let mut buf = [b'x'; 32];
        buf[..5].copy_from_slice(b"type\0");
        assert_eq!(cstr_bytes(&buf), b"type");
    }

    #[test]
    fn select_kms_card_h700_skips_render_only_card0_and_picks_sun4i_card1() {
        let cards = vec![PathBuf::from("/dev/dri/card0"), PathBuf::from("/dev/dri/card1")];
        let dropped = Rc::new(RefCell::new(Vec::new()));
        let mut probed = Vec::new();

        let chosen = select_kms_card(&cards, |path| {
            probed.push(path.to_path_buf());
            if path.ends_with("card0") {
                Err("GETPLANERESOURCES failed: Operation not supported (os error 95)".into())
            } else {
                Ok(KmsCardCandidate {
                    handle: tracked("card1", &dropped),
                    plane_ids: vec![41, 39],
                    rank: KmsCardRank::ActivePrimary,
                })
            }
        })
        .unwrap();

        assert_eq!(probed, cards);
        assert_eq!(chosen.handle.name, "card1");
        assert_eq!(chosen.plane_ids, vec![41, 39]);
        assert!(dropped.borrow().is_empty());
        drop(chosen);
        assert_eq!(*dropped.borrow(), vec!["card1"]);
    }

    #[test]
    fn select_kms_card_rk3326_short_circuits_on_active_primary_card0() {
        let cards = vec![PathBuf::from("/dev/dri/card0"), PathBuf::from("/dev/dri/card1")];
        let dropped = Rc::new(RefCell::new(Vec::new()));
        let mut probed = Vec::new();

        let chosen = select_kms_card(&cards, |path| {
            probed.push(path.to_path_buf());
            Ok(KmsCardCandidate {
                handle: tracked("card0", &dropped),
                plane_ids: vec![31, 33],
                rank: KmsCardRank::ActivePrimary,
            })
        })
        .unwrap();

        assert_eq!(probed, vec![PathBuf::from("/dev/dri/card0")]);
        assert_eq!(chosen.handle.name, "card0");
        drop(chosen);
        assert_eq!(*dropped.borrow(), vec!["card0"]);
    }

    #[test]
    fn select_kms_card_prefers_active_primary_over_idle_kms_and_closes_idle() {
        let cards = vec![PathBuf::from("/dev/dri/card0"), PathBuf::from("/dev/dri/card1")];
        let dropped = Rc::new(RefCell::new(Vec::new()));

        let chosen = select_kms_card(&cards, |path| {
            if path.ends_with("card0") {
                Ok(KmsCardCandidate {
                    handle: tracked("card0", &dropped),
                    plane_ids: vec![10],
                    rank: KmsCardRank::Idle,
                })
            } else {
                Ok(KmsCardCandidate {
                    handle: tracked("card1", &dropped),
                    plane_ids: vec![20, 21],
                    rank: KmsCardRank::ActivePrimary,
                })
            }
        })
        .unwrap();

        assert_eq!(chosen.handle.name, "card1");
        assert_eq!(*dropped.borrow(), vec!["card0"]);
    }

    #[test]
    fn select_kms_card_prefers_active_primary_over_active_other_and_closes_other() {
        let cards = vec![PathBuf::from("/dev/dri/card0"), PathBuf::from("/dev/dri/card1")];
        let dropped = Rc::new(RefCell::new(Vec::new()));

        let chosen = select_kms_card(&cards, |path| {
            if path.ends_with("card0") {
                Ok(KmsCardCandidate {
                    handle: tracked("card0", &dropped),
                    plane_ids: vec![10],
                    rank: KmsCardRank::ActiveOther,
                })
            } else {
                Ok(KmsCardCandidate {
                    handle: tracked("card1", &dropped),
                    plane_ids: vec![20],
                    rank: KmsCardRank::ActivePrimary,
                })
            }
        })
        .unwrap();

        assert_eq!(chosen.handle.name, "card1");
        assert_eq!(*dropped.borrow(), vec!["card0"]);
    }

    #[test]
    fn select_kms_card_breaks_equal_rank_ties_by_earliest_card_and_drops_later() {
        let cards = vec![PathBuf::from("/dev/dri/card0"), PathBuf::from("/dev/dri/card1")];
        let dropped = Rc::new(RefCell::new(Vec::new()));

        let chosen = select_kms_card(&cards, |path| {
            let name = if path.ends_with("card0") { "card0" } else { "card1" };
            Ok(KmsCardCandidate {
                handle: tracked(name, &dropped),
                plane_ids: vec![1],
                rank: KmsCardRank::Idle,
            })
        })
        .unwrap();

        assert_eq!(chosen.handle.name, "card0");
        assert_eq!(*dropped.borrow(), vec!["card1"]);
    }

    #[test]
    fn select_kms_card_falls_back_to_idle_kms_card_during_blank_transition() {
        let cards = vec![PathBuf::from("/dev/dri/card0"), PathBuf::from("/dev/dri/card1")];
        let dropped = Rc::new(RefCell::new(Vec::new()));

        let chosen = select_kms_card(&cards, |path| {
            if path.ends_with("card0") {
                Err("GETPLANERESOURCES failed: Operation not supported (os error 95)".into())
            } else {
                Ok(KmsCardCandidate {
                    handle: tracked("card1", &dropped),
                    plane_ids: vec![41, 39],
                    rank: KmsCardRank::Idle,
                })
            }
        })
        .unwrap();

        assert_eq!(chosen.handle.name, "card1");
        assert_eq!(chosen.rank, KmsCardRank::Idle);
    }

    #[test]
    fn select_kms_card_skips_zero_plane_cards_and_drops_handle() {
        let cards = vec![PathBuf::from("/dev/dri/card0"), PathBuf::from("/dev/dri/card1")];
        let dropped = Rc::new(RefCell::new(Vec::new()));

        let chosen = select_kms_card(&cards, |path| {
            if path.ends_with("card0") {
                Ok(KmsCardCandidate {
                    handle: tracked("card0", &dropped),
                    plane_ids: Vec::new(),
                    rank: KmsCardRank::Idle,
                })
            } else {
                Ok(KmsCardCandidate {
                    handle: tracked("card1", &dropped),
                    plane_ids: vec![50],
                    rank: KmsCardRank::ActivePrimary,
                })
            }
        })
        .unwrap();

        assert_eq!(chosen.handle.name, "card1");
        assert_eq!(*dropped.borrow(), vec!["card0"]);
    }

    #[test]
    fn select_kms_card_reports_empty_dir_and_per_card_errors() {
        let empty_err = select_kms_card::<(), _>(&[], |_| unreachable!()).unwrap_err();
        assert!(empty_err.contains("no /dev/dri/card*"), "err={empty_err}");

        let cards = vec![PathBuf::from("/dev/dri/card0"), PathBuf::from("/dev/dri/card1")];
        let err = select_kms_card::<(), _>(&cards, |path| {
            if path.ends_with("card0") {
                Err("GETPLANERESOURCES failed: Operation not supported (os error 95)".into())
            } else {
                Err("open failed: Permission denied (os error 13)".into())
            }
        })
        .unwrap_err();
        assert!(err.contains("/dev/dri/card0"), "err={err}");
        assert!(err.contains("Operation not supported"), "err={err}");
        assert!(err.contains("/dev/dri/card1"), "err={err}");
        assert!(err.contains("Permission denied"), "err={err}");
    }
}
