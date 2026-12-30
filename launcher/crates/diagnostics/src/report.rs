//! Comprehensive live hardware, boot, and sleep/wakeup diagnostics collector.
//!
//! Designed to run purely from the OTA-updatable Launcher/CLI (without modifying
//! the read-only base rootfs) and produce a privacy-redacted structured report
//! plus a human-readable text snapshot suitable for:
//! - On-device viewing in `Settings -> System -> Hardware Diagnostics`
//! - Auto-saved latest snapshot to `/data/device/diagnostics/hw-report-latest.txt` and
//!   `GIZLETBOOT/diagnostics/hw-report.txt` on view (automatically picked up by Gizlet Desktop)
//! - Remote Connection Web UI (`/api/diagnostics`)
//! - CLI (`gizlet diag [--json]`, `gizlet diag save`)
//!
//! `model` holds the report's data and collects it through `probes`, which
//! read the hardware, the logs and the boot partition. `redact` takes private
//! values out of what they read, `view` lays the report out for the
//! handheld's tabs and the text export, `simulated` stands in for the
//! hardware on a computer, and `snapshot` saves the text export, mounting
//! GIZLETBOOT to overwrite the single latest `hw-report.txt` copy there.

mod model;
mod probes;
mod redact;
mod simulated;
mod snapshot;
#[cfg(test)]
mod tests;
mod view;

pub use model::{
    collect_from, collect_live, AdcDeviceInfo, BacklightInfo, BlockDeviceInfo, BoardSection, ComputeSection,
    ConnectivitySection, CpuPolicyInfo, DevfreqInfo, DisplaySection, DrmConnectorInfo, HardwareReport,
    I2cDeviceInfo, InputDeviceDiag, LedDiag, MmcIosInfo, NetInterfaceDiag, PeripheralsSection, PowerSection,
    PowerSupplyInfo, RegulatorEntry, ReportMeta, ReportPaths, RfkillDiag, SavedSnapshot,
    SdioDeviceInfo, SleepSection, StorageSection, ThermalInfo, UBootSection, UsbDeviceDiag, WakeupDeviceInfo,
    REPORT_SCHEMA_VERSION,
};
pub use redact::redact_text;
pub use simulated::simulated_report;
pub use snapshot::{save_snapshot, write_boot_file, write_boot_files, BOOT_HW_REPORT_NAME};
pub use view::ReportTab;

/// The video command needs the connectors without the full boot and sleep report.
pub(super) fn drm_connectors() -> Vec<DrmConnectorInfo> {
    probes::collect_display(&ReportPaths::default(), &[]).drm_connectors
}
