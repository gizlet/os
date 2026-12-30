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

pub use crate::drm::{discover_cards, PlaneType};

fn is_auxiliary(plane_type: PlaneType) -> bool {
    matches!(plane_type, PlaneType::Cursor | PlaneType::Overlay)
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
        if is_auxiliary(plane.plane_type) && plane.is_active() {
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
    use crate::drm::{
        ioctl_none, ioctl_ptr, iowr, list_crtcs, list_plane_ids, open_non_master,
        query_plane_type, DrmModeGetPlane, DrmSetClientCap, DRM_CLIENT_CAP_UNIVERSAL_PLANES,
        DRM_IOCTL_DROP_MASTER, DRM_IOCTL_MODE_GETPLANE, DRM_IOCTL_SET_CLIENT_CAP,
        DRM_IOCTL_SET_MASTER,
    };
    use std::os::fd::{AsRawFd, OwnedFd};
    use std::path::Path;
    use std::time::Duration;

    const DRM_IOCTL_MODE_CURSOR: libc::c_ulong = iowr::<DrmModeCursor>(b'd', 0xA3);
    const DRM_IOCTL_MODE_SETPLANE: libc::c_ulong = iowr::<DrmModeSetPlane>(b'd', 0xB7);

    const DRM_MODE_CURSOR_BO: u32 = 0x01;

    const MASTER_RETRY_ATTEMPTS: usize = 5;
    const MASTER_RETRY_DELAY: Duration = Duration::from_millis(10);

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
    pub(super) struct DrmModeCursor {
        flags: u32,
        crtc_id: u32,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        handle: u32,
    }

    struct DrmCard {
        fd: OwnedFd,
        type_prop_id: Option<u32>,
    }

    impl DrmCard {
        fn open(path: &Path) -> Option<Self> {
            open_non_master(path)
                .ok()
                .map(|fd| Self { fd, type_prop_id: None })
        }
    }

    impl Drop for DrmCard {
        fn drop(&mut self) {
            unsafe {
                let _ = ioctl_none(self.fd.as_raw_fd(), DRM_IOCTL_DROP_MASTER);
            }
        }
    }

    impl DrmOps for DrmCard {
        fn list_crtcs(&mut self) -> Vec<u32> {
            list_crtcs(self.fd.as_raw_fd())
        }

        fn list_planes(&mut self) -> Vec<PlaneInfo> {
            let mut cap = DrmSetClientCap {
                capability: DRM_CLIENT_CAP_UNIVERSAL_PLANES,
                value: 1,
            };
            if unsafe { ioctl_ptr(self.fd.as_raw_fd(), DRM_IOCTL_SET_CLIENT_CAP, &mut cap) }.is_err() {
                return Vec::new();
            }
            let Ok(plane_ids) = list_plane_ids(self.fd.as_raw_fd()) else {
                return Vec::new();
            };

            let mut out = Vec::with_capacity(plane_ids.len());
            for plane_id in plane_ids {
                let mut pl = DrmModeGetPlane { plane_id, ..Default::default() };
                if unsafe { ioctl_ptr(self.fd.as_raw_fd(), DRM_IOCTL_MODE_GETPLANE, &mut pl) }.is_err() {
                    continue;
                }
                let plane_type = query_plane_type(self.fd.as_raw_fd(), plane_id, &mut self.type_prop_id)
                    .unwrap_or(PlaneType::Unknown(u64::MAX));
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
                match unsafe { ioctl_none(self.fd.as_raw_fd(), DRM_IOCTL_SET_MASTER) } {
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
            unsafe { ioctl_ptr(self.fd.as_raw_fd(), DRM_IOCTL_MODE_SETPLANE, &mut req) }
        }

        fn clear_legacy_cursor(&mut self, crtc_id: u32) -> Result<(), i32> {
            let mut req = DrmModeCursor {
                flags: DRM_MODE_CURSOR_BO,
                crtc_id,
                handle: 0,
                ..Default::default()
            };
            unsafe { ioctl_ptr(self.fd.as_raw_fd(), DRM_IOCTL_MODE_CURSOR, &mut req) }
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

    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    #[test]
    fn linux_uapi_struct_sizes_match_kernel_abi() {
        use linux::*;
        assert_eq!(std::mem::size_of::<DrmModeSetPlane>(), 48);
        assert_eq!(std::mem::size_of::<DrmModeCursor>(), 28);
    }
}
