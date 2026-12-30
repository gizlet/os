//! Resets leftover non-primary DRM/KMS planes when a foreground program ends.
//!
//! Gizlet OS hands `/dev/dri/card*` directly between programs without a
//! persistent display server. Normal `drmModeAddFB2` framebuffers are reaped
//! by the kernel when a process closes its DRM file descriptor, but two cases
//! can leave auxiliary planes lit on screen across subsequent programs:
//!
//! 1. Legacy cursor ioctls (`drmModeSetCursor` / `drmModeSetCursor2`, used by
//!    SDL2/SDL3 KMSDRM) wrap the cursor BO in an internal framebuffer that the
//!    kernel does not attach to `file_priv->fbs`, so the cursor plane survives
//!    process exit, crash, or `SIGKILL` indefinitely.
//! 2. Backgrounded apps (such as `flutter-pi` keeping audio alive after
//!    `drmDropMaster`) keep their DRM fd open, so any cursor or overlay plane
//!    they left enabled remains visible.
//!
//! Clearing `DRM_PLANE_TYPE_CURSOR` and `DRM_PLANE_TYPE_OVERLAY` planes at the
//! `gizlet run` / `gizlet session` handoff boundary removes stale cursors and
//! overlays without touching `DRM_PLANE_TYPE_PRIMARY` (no black flash) or the
//! kernel-private `/dev/gizlet-osd` overlay plane.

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

    fn is_auxiliary(self) -> bool {
        matches!(self, Self::Cursor | Self::Overlay)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlaneInfo {
    pub plane_id: u32,
    pub crtc_id: u32,
    pub fb_id: u32,
    pub possible_crtcs: u32,
    pub plane_type: PlaneType,
}

impl PlaneInfo {
    fn is_active(self) -> bool {
        self.fb_id != 0 || self.crtc_id != 0
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResetPlan {
    pub planes_to_disable: Vec<PlaneInfo>,
    pub legacy_cursor_crtcs: Vec<u32>,
}

impl ResetPlan {
    pub fn is_empty(&self) -> bool {
        self.planes_to_disable.is_empty() && self.legacy_cursor_crtcs.is_empty()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ResetStats {
    pub planes_disabled: usize,
    pub legacy_cursors_cleared: usize,
}

/// Computes which planes and CRTCs need clearing on a DRM card.
///
/// Only planes positively identified as `Cursor` or `Overlay` that are
/// currently active (`fb_id != 0 || crtc_id != 0`) are disabled. `Primary` and
/// `Unknown` planes are never touched. Any CRTC not covered by a universal
/// `Cursor` plane falls back to legacy `DRM_IOCTL_MODE_CURSOR`.
pub fn plan_reset(crtcs: &[u32], planes: &[PlaneInfo]) -> ResetPlan {
    let mut planes_to_disable = Vec::new();
    let mut universal_cursor_crtcs = 0u32;

    for &plane in planes {
        if plane.plane_type == PlaneType::Cursor {
            universal_cursor_crtcs |= plane.possible_crtcs;
        }
        if plane.plane_type.is_auxiliary() && plane.is_active() {
            planes_to_disable.push(plane);
        }
    }

    let mut legacy_cursor_crtcs = Vec::new();
    for (idx, &crtc_id) in crtcs.iter().enumerate() {
        let covered = idx < 32 && (universal_cursor_crtcs & (1u32 << idx)) != 0;
        if !covered {
            legacy_cursor_crtcs.push(crtc_id);
        }
    }

    ResetPlan { planes_to_disable, legacy_cursor_crtcs }
}

pub trait DrmOps {
    fn list_crtcs(&mut self) -> Vec<u32>;
    fn list_planes(&mut self) -> Vec<PlaneInfo>;
    fn acquire_master(&mut self) -> Result<(), i32>;
    fn disable_plane(&mut self, plane_id: u32) -> Result<(), i32>;
    fn clear_legacy_cursor(&mut self, crtc_id: u32) -> Result<(), i32>;
}

/// Executes the non-primary plane reset plan against one DRM card.
pub fn reset_card(ops: &mut impl DrmOps) -> ResetStats {
    let crtcs = ops.list_crtcs();
    if crtcs.is_empty() {
        return ResetStats::default();
    }
    let planes = ops.list_planes();
    let plan = plan_reset(&crtcs, &planes);
    if plan.is_empty() {
        return ResetStats::default();
    }
    if ops.acquire_master().is_err() {
        // Another live foreground client holds DRM master; do not disturb it.
        return ResetStats::default();
    }

    let mut stats = ResetStats::default();
    let mut fallback_crtcs = Vec::new();
    for plane in plan.planes_to_disable {
        if ops.disable_plane(plane.plane_id).is_ok() {
            stats.planes_disabled += 1;
        } else if plane.plane_type == PlaneType::Cursor && plane.crtc_id != 0 {
            if !fallback_crtcs.contains(&plane.crtc_id) && !plan.legacy_cursor_crtcs.contains(&plane.crtc_id) {
                fallback_crtcs.push(plane.crtc_id);
            }
        }
    }
    for crtc_id in plan.legacy_cursor_crtcs.into_iter().chain(fallback_crtcs) {
        if ops.clear_legacy_cursor(crtc_id).is_ok() {
            stats.legacy_cursors_cleared += 1;
        }
    }
    stats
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
#[cfg(any(test, target_os = "linux"))]
fn cstr_bytes(buf: &[u8]) -> &[u8] {
    let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    &buf[..len]
}

/// Clears any leftover hardware cursor or user overlay planes across DRM cards.
///
/// Best-effort: silently skips cards without display CRTCs or cards whose
/// DRM master is held by another active client.
pub fn clear_non_primary_planes() {
    #[cfg(target_os = "linux")]
    linux::clear_all_cards();
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::RawFd;
    use std::time::Duration;

    const IOC_NONE: u32 = 0;
    const IOC_WRITE: u32 = 1;
    const IOC_READ: u32 = 2;

    const fn ioc(dir: u32, ty: u8, nr: u8, size: usize) -> libc::c_ulong {
        (((dir) << 30) | ((size as u32) << 16) | ((ty as u32) << 8) | (nr as u32)) as libc::c_ulong
    }
    const fn io_none(ty: u8, nr: u8) -> libc::c_ulong {
        ioc(IOC_NONE, ty, nr, 0)
    }
    const fn iow<T>(ty: u8, nr: u8) -> libc::c_ulong {
        ioc(IOC_WRITE, ty, nr, std::mem::size_of::<T>())
    }
    const fn iowr<T>(ty: u8, nr: u8) -> libc::c_ulong {
        ioc(IOC_READ | IOC_WRITE, ty, nr, std::mem::size_of::<T>())
    }

    const DRM_IOCTL_SET_CLIENT_CAP: libc::c_ulong = iow::<DrmSetClientCap>(b'd', 0x0d);
    const DRM_IOCTL_SET_MASTER: libc::c_ulong = io_none(b'd', 0x1e);
    const DRM_IOCTL_DROP_MASTER: libc::c_ulong = io_none(b'd', 0x1f);
    const DRM_IOCTL_MODE_GETRESOURCES: libc::c_ulong = iowr::<DrmModeCardRes>(b'd', 0xA0);
    const DRM_IOCTL_MODE_CURSOR: libc::c_ulong = iowr::<DrmModeCursor>(b'd', 0xA3);
    const DRM_IOCTL_MODE_GETPROPERTY: libc::c_ulong = iowr::<DrmModeGetProperty>(b'd', 0xAA);
    const DRM_IOCTL_MODE_GETPLANERESOURCES: libc::c_ulong = iowr::<DrmModeGetPlaneRes>(b'd', 0xB5);
    const DRM_IOCTL_MODE_GETPLANE: libc::c_ulong = iowr::<DrmModeGetPlane>(b'd', 0xB6);
    const DRM_IOCTL_MODE_SETPLANE: libc::c_ulong = iowr::<DrmModeSetPlane>(b'd', 0xB7);
    const DRM_IOCTL_MODE_OBJ_GETPROPERTIES: libc::c_ulong = iowr::<DrmModeObjGetProperties>(b'd', 0xB9);

    const DRM_CLIENT_CAP_UNIVERSAL_PLANES: u64 = 2;
    const DRM_MODE_OBJECT_PLANE: u32 = 0xeeee_eeee;
    const DRM_MODE_CURSOR_BO: u32 = 0x01;
    const DRM_PROP_NAME_LEN: usize = 32;

    const MAX_CRTCS: usize = 32;
    const MAX_PLANES: usize = 128;
    const MAX_PROPS: usize = 256;
    const MASTER_RETRY_ATTEMPTS: usize = 5;
    const MASTER_RETRY_DELAY: Duration = Duration::from_millis(10);

    #[allow(dead_code)]
    #[repr(C)]
    #[derive(Default)]
    pub(super) struct DrmSetClientCap {
        capability: u64,
        value: u64,
    }

    #[allow(dead_code)]
    #[repr(C)]
    #[derive(Default)]
    pub(super) struct DrmModeCardRes {
        fb_id_ptr: u64,
        crtc_id_ptr: u64,
        connector_id_ptr: u64,
        encoder_id_ptr: u64,
        count_fbs: u32,
        count_crtcs: u32,
        count_connectors: u32,
        count_encoders: u32,
        min_width: u32,
        max_width: u32,
        min_height: u32,
        max_height: u32,
    }

    #[allow(dead_code)]
    #[repr(C)]
    #[derive(Default)]
    pub(super) struct DrmModeGetPlaneRes {
        plane_id_ptr: u64,
        count_planes: u32,
        _pad: u32,
    }

    #[allow(dead_code)]
    #[repr(C)]
    #[derive(Default)]
    pub(super) struct DrmModeGetPlane {
        plane_id: u32,
        crtc_id: u32,
        fb_id: u32,
        possible_crtcs: u32,
        gamma_size: u32,
        count_format_types: u32,
        format_type_ptr: u64,
    }

    #[allow(dead_code)]
    #[repr(C)]
    #[derive(Default)]
    pub(super) struct DrmModeSetPlane {
        plane_id: u32,
        crtc_id: u32,
        fb_id: u32,
        flags: u32,
        crtc_x: i32,
        crtc_y: i32,
        crtc_w: u32,
        crtc_h: u32,
        src_x: u32,
        src_y: u32,
        src_h: u32,
        src_w: u32,
    }

    #[allow(dead_code)]
    #[repr(C)]
    #[derive(Default)]
    pub(super) struct DrmModeObjGetProperties {
        props_ptr: u64,
        prop_values_ptr: u64,
        count_props: u32,
        obj_id: u32,
        obj_type: u32,
        _pad: u32,
    }

    #[allow(dead_code)]
    #[repr(C)]
    pub(super) struct DrmModeGetProperty {
        values_ptr: u64,
        enum_blob_ptr: u64,
        prop_id: u32,
        flags: u32,
        name: [u8; DRM_PROP_NAME_LEN],
        count_values: u32,
        count_enum_blobs: u32,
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

    #[allow(dead_code)]
    #[repr(C)]
    #[derive(Default)]
    pub(super) struct DrmModeCursor {
        flags: u32,
        crtc_id: u32,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        handle: u32,
    }

    unsafe fn ioctl_ptr<T>(fd: RawFd, req: libc::c_ulong, arg: *mut T) -> Result<(), i32> {
        loop {
            if libc::ioctl(fd, req, arg) == 0 {
                return Ok(());
            }
            let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
            if err != libc::EINTR {
                return Err(err);
            }
        }
    }

    unsafe fn ioctl_none(fd: RawFd, req: libc::c_ulong) -> Result<(), i32> {
        loop {
            if libc::ioctl(fd, req, 0 as libc::c_ulong) == 0 {
                return Ok(());
            }
            let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
            if err != libc::EINTR {
                return Err(err);
            }
        }
    }

    struct DrmCard {
        fd: RawFd,
        type_prop_id: Option<u32>,
    }

    impl DrmCard {
        fn open(path: &Path) -> Option<Self> {
            let cpath = CString::new(path.as_os_str().as_bytes()).ok()?;
            let fd = unsafe { libc::open(cpath.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
            (fd >= 0).then_some(Self { fd, type_prop_id: None })
        }

        fn plane_type(&mut self, plane_id: u32) -> Option<PlaneType> {
            let mut query = DrmModeObjGetProperties {
                obj_id: plane_id,
                obj_type: DRM_MODE_OBJECT_PLANE,
                ..Default::default()
            };
            unsafe { ioctl_ptr(self.fd, DRM_IOCTL_MODE_OBJ_GETPROPERTIES, &mut query) }.ok()?;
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
            unsafe { ioctl_ptr(self.fd, DRM_IOCTL_MODE_OBJ_GETPROPERTIES, &mut fetch) }.ok()?;
            let n = (fetch.count_props as usize).min(count);

            if let Some(known_id) = self.type_prop_id {
                for i in 0..n {
                    if props[i] == known_id {
                        return Some(PlaneType::from_uapi(values[i]));
                    }
                }
            }
            for i in 0..n {
                let mut prop = DrmModeGetProperty { prop_id: props[i], ..Default::default() };
                if unsafe { ioctl_ptr(self.fd, DRM_IOCTL_MODE_GETPROPERTY, &mut prop) }.is_ok()
                    && cstr_bytes(&prop.name) == b"type"
                {
                    self.type_prop_id = Some(props[i]);
                    return Some(PlaneType::from_uapi(values[i]));
                }
            }
            None
        }
    }

    impl Drop for DrmCard {
        fn drop(&mut self) {
            unsafe {
                let _ = ioctl_none(self.fd, DRM_IOCTL_DROP_MASTER);
                libc::close(self.fd);
            }
        }
    }

    impl DrmOps for DrmCard {
        fn list_crtcs(&mut self) -> Vec<u32> {
            let mut res = DrmModeCardRes::default();
            if unsafe { ioctl_ptr(self.fd, DRM_IOCTL_MODE_GETRESOURCES, &mut res) }.is_err() {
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
            if unsafe { ioctl_ptr(self.fd, DRM_IOCTL_MODE_GETRESOURCES, &mut fetch) }.is_err() {
                return Vec::new();
            }
            crtcs.truncate((fetch.count_crtcs as usize).min(count));
            crtcs
        }

        fn list_planes(&mut self) -> Vec<PlaneInfo> {
            let mut cap = DrmSetClientCap {
                capability: DRM_CLIENT_CAP_UNIVERSAL_PLANES,
                value: 1,
            };
            if unsafe { ioctl_ptr(self.fd, DRM_IOCTL_SET_CLIENT_CAP, &mut cap) }.is_err() {
                return Vec::new();
            }
            let mut pres = DrmModeGetPlaneRes::default();
            if unsafe { ioctl_ptr(self.fd, DRM_IOCTL_MODE_GETPLANERESOURCES, &mut pres) }.is_err() {
                return Vec::new();
            }
            let count = (pres.count_planes as usize).min(MAX_PLANES);
            if count == 0 {
                return Vec::new();
            }
            let mut plane_ids = vec![0u32; count];
            let mut fetch = DrmModeGetPlaneRes {
                plane_id_ptr: plane_ids.as_mut_ptr() as u64,
                count_planes: count as u32,
                _pad: 0,
            };
            if unsafe { ioctl_ptr(self.fd, DRM_IOCTL_MODE_GETPLANERESOURCES, &mut fetch) }.is_err() {
                return Vec::new();
            }
            plane_ids.truncate((fetch.count_planes as usize).min(count));

            let mut out = Vec::with_capacity(plane_ids.len());
            for plane_id in plane_ids {
                let mut pl = DrmModeGetPlane { plane_id, ..Default::default() };
                if unsafe { ioctl_ptr(self.fd, DRM_IOCTL_MODE_GETPLANE, &mut pl) }.is_err() {
                    continue;
                }
                let plane_type = self.plane_type(plane_id).unwrap_or(PlaneType::Unknown(u64::MAX));
                out.push(PlaneInfo {
                    plane_id,
                    crtc_id: pl.crtc_id,
                    fb_id: pl.fb_id,
                    possible_crtcs: pl.possible_crtcs,
                    plane_type,
                });
            }
            out
        }

        fn acquire_master(&mut self) -> Result<(), i32> {
            for attempt in 0..=MASTER_RETRY_ATTEMPTS {
                match unsafe { ioctl_none(self.fd, DRM_IOCTL_SET_MASTER) } {
                    Ok(()) => return Ok(()),
                    Err(libc::EBUSY) if attempt < MASTER_RETRY_ATTEMPTS => {
                        std::thread::sleep(MASTER_RETRY_DELAY);
                    }
                    Err(err) => return Err(err),
                }
            }
            Err(libc::EBUSY)
        }

        fn disable_plane(&mut self, plane_id: u32) -> Result<(), i32> {
            let mut req = DrmModeSetPlane { plane_id, ..Default::default() };
            unsafe { ioctl_ptr(self.fd, DRM_IOCTL_MODE_SETPLANE, &mut req) }
        }

        fn clear_legacy_cursor(&mut self, crtc_id: u32) -> Result<(), i32> {
            let mut req = DrmModeCursor {
                flags: DRM_MODE_CURSOR_BO,
                crtc_id,
                handle: 0,
                ..Default::default()
            };
            unsafe { ioctl_ptr(self.fd, DRM_IOCTL_MODE_CURSOR, &mut req) }
        }
    }

    pub(super) fn clear_all_cards() {
        for path in discover_cards(Path::new("/dev/dri")) {
            let Some(mut card) = DrmCard::open(&path) else {
                continue;
            };
            let stats = reset_card(&mut card);
            if stats.planes_disabled > 0 {
                eprintln!(
                    "gizlet: cleared {} leftover DRM auxiliary plane(s) on {}",
                    stats.planes_disabled,
                    path.display()
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeDrm {
        crtcs: Vec<u32>,
        planes: Vec<PlaneInfo>,
        master_result: Result<(), i32>,
        fail_disable_planes: Vec<u32>,
        master_acquired: usize,
        disabled_planes: Vec<u32>,
        cleared_cursors: Vec<u32>,
    }

    impl FakeDrm {
        fn new(crtcs: Vec<u32>, planes: Vec<PlaneInfo>) -> Self {
            Self {
                crtcs,
                planes,
                master_result: Ok(()),
                fail_disable_planes: Vec::new(),
                master_acquired: 0,
                disabled_planes: Vec::new(),
                cleared_cursors: Vec::new(),
            }
        }
    }

    impl DrmOps for FakeDrm {
        fn list_crtcs(&mut self) -> Vec<u32> {
            self.crtcs.clone()
        }

        fn list_planes(&mut self) -> Vec<PlaneInfo> {
            self.planes.clone()
        }

        fn acquire_master(&mut self) -> Result<(), i32> {
            self.master_acquired += 1;
            self.master_result
        }

        fn disable_plane(&mut self, plane_id: u32) -> Result<(), i32> {
            if self.fail_disable_planes.contains(&plane_id) {
                return Err(libc::EINVAL);
            }
            self.disabled_planes.push(plane_id);
            Ok(())
        }

        fn clear_legacy_cursor(&mut self, crtc_id: u32) -> Result<(), i32> {
            self.cleared_cursors.push(crtc_id);
            Ok(())
        }
    }

    #[test]
    fn rk3326_plan_disables_active_cursor_and_overlay_never_primary_or_unknown() {
        let crtcs = vec![35];
        let planes = vec![
            PlaneInfo { plane_id: 31, crtc_id: 35, fb_id: 42, possible_crtcs: 0x1, plane_type: PlaneType::Primary },
            PlaneInfo { plane_id: 33, crtc_id: 35, fb_id: 99, possible_crtcs: 0x1, plane_type: PlaneType::Cursor },
            PlaneInfo { plane_id: 34, crtc_id: 35, fb_id: 100, possible_crtcs: 0x1, plane_type: PlaneType::Overlay },
            PlaneInfo { plane_id: 36, crtc_id: 0, fb_id: 0, possible_crtcs: 0x1, plane_type: PlaneType::Overlay },
            PlaneInfo { plane_id: 37, crtc_id: 35, fb_id: 101, possible_crtcs: 0x1, plane_type: PlaneType::Unknown(99) },
        ];
        let mut drm = FakeDrm::new(crtcs, planes);
        let stats = reset_card(&mut drm);

        assert_eq!(drm.master_acquired, 1);
        assert_eq!(drm.disabled_planes, vec![33, 34]);
        assert!(drm.cleared_cursors.is_empty());
        assert_eq!(stats, ResetStats { planes_disabled: 2, legacy_cursors_cleared: 0 });
    }

    #[test]
    fn clean_universal_card_is_noop_and_does_not_acquire_master() {
        let crtcs = vec![35];
        let planes = vec![
            PlaneInfo { plane_id: 31, crtc_id: 35, fb_id: 42, possible_crtcs: 0x1, plane_type: PlaneType::Primary },
            PlaneInfo { plane_id: 33, crtc_id: 0, fb_id: 0, possible_crtcs: 0x1, plane_type: PlaneType::Cursor },
        ];
        let mut drm = FakeDrm::new(crtcs, planes);
        let stats = reset_card(&mut drm);

        assert_eq!(drm.master_acquired, 0);
        assert!(drm.disabled_planes.is_empty());
        assert!(drm.cleared_cursors.is_empty());
        assert_eq!(stats, ResetStats::default());
    }

    #[test]
    fn render_only_node_with_no_crtcs_is_skipped() {
        let mut drm = FakeDrm::new(Vec::new(), Vec::new());
        let stats = reset_card(&mut drm);

        assert_eq!(drm.master_acquired, 0);
        assert_eq!(stats, ResetStats::default());
    }

    #[test]
    fn crtc_without_universal_cursor_falls_back_to_legacy_cursor_ioctl() {
        let crtcs = vec![50, 51];
        let planes = vec![
            PlaneInfo { plane_id: 60, crtc_id: 50, fb_id: 1, possible_crtcs: 0x1, plane_type: PlaneType::Primary },
            PlaneInfo { plane_id: 61, crtc_id: 0, fb_id: 0, possible_crtcs: 0x1, plane_type: PlaneType::Cursor },
            PlaneInfo { plane_id: 62, crtc_id: 51, fb_id: 2, possible_crtcs: 0x2, plane_type: PlaneType::Primary },
        ];
        let mut drm = FakeDrm::new(crtcs, planes);
        let stats = reset_card(&mut drm);

        assert_eq!(drm.master_acquired, 1);
        assert!(drm.disabled_planes.is_empty());
        assert_eq!(drm.cleared_cursors, vec![51]);
        assert_eq!(stats, ResetStats { planes_disabled: 0, legacy_cursors_cleared: 1 });
    }

    #[test]
    fn failed_cursor_setplane_falls_back_to_legacy_cursor_on_its_crtc() {
        let crtcs = vec![35];
        let planes = vec![
            PlaneInfo { plane_id: 31, crtc_id: 35, fb_id: 42, possible_crtcs: 0x1, plane_type: PlaneType::Primary },
            PlaneInfo { plane_id: 33, crtc_id: 35, fb_id: 99, possible_crtcs: 0x1, plane_type: PlaneType::Cursor },
        ];
        let mut drm = FakeDrm::new(crtcs, planes);
        drm.fail_disable_planes.push(33);
        let stats = reset_card(&mut drm);

        assert!(drm.disabled_planes.is_empty());
        assert_eq!(drm.cleared_cursors, vec![35]);
        assert_eq!(stats, ResetStats { planes_disabled: 0, legacy_cursors_cleared: 1 });
    }

    #[test]
    fn busy_master_aborts_without_modifying_planes() {
        let crtcs = vec![35];
        let planes = vec![
            PlaneInfo { plane_id: 33, crtc_id: 35, fb_id: 99, possible_crtcs: 0x1, plane_type: PlaneType::Cursor },
        ];
        let mut drm = FakeDrm::new(crtcs, planes);
        drm.master_result = Err(libc::EBUSY);
        let stats = reset_card(&mut drm);

        assert_eq!(drm.master_acquired, 1);
        assert!(drm.disabled_planes.is_empty());
        assert!(drm.cleared_cursors.is_empty());
        assert_eq!(stats, ResetStats::default());
    }

    #[test]
    fn cursor_attached_to_crtc_with_zero_fb_id_still_disables() {
        let crtcs = vec![35];
        let planes = vec![
            PlaneInfo { plane_id: 33, crtc_id: 35, fb_id: 0, possible_crtcs: 0x1, plane_type: PlaneType::Cursor },
        ];
        let mut drm = FakeDrm::new(crtcs, planes);
        let stats = reset_card(&mut drm);

        assert_eq!(drm.disabled_planes, vec![33]);
        assert_eq!(stats.planes_disabled, 1);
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

    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    #[test]
    fn linux_uapi_struct_sizes_match_kernel_abi() {
        use linux::*;
        assert_eq!(std::mem::size_of::<DrmSetClientCap>(), 16);
        assert_eq!(std::mem::size_of::<DrmModeCardRes>(), 64);
        assert_eq!(std::mem::size_of::<DrmModeGetPlaneRes>(), 16);
        assert_eq!(std::mem::size_of::<DrmModeGetPlane>(), 32);
        assert_eq!(std::mem::size_of::<DrmModeSetPlane>(), 48);
        assert_eq!(std::mem::size_of::<DrmModeObjGetProperties>(), 32);
        assert_eq!(std::mem::size_of::<DrmModeGetProperty>(), 64);
        assert_eq!(std::mem::size_of::<DrmModeCursor>(), 28);
    }
}
