//! How the report reads: the rows of the handheld's tabs, the one-line sleep
//! summary and the text export.

use std::fmt::Write as _;

use super::model::HardwareReport;

/// Tabs for the on-device Launcher hardware/sleep inspector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportTab {
    Overview,
    Sleep,
    Hardware,
    Boot,
}

impl ReportTab {
    pub const ALL: &'static [Self] = &[Self::Overview, Self::Sleep, Self::Hardware, Self::Boot];
}

impl HardwareReport {
    /// Short human-readable sleep health line (for cards / top headers).
    pub fn sleep_summary_line(&self) -> String {
        let succ = self
            .sleep
            .suspend_stats
            .get("success")
            .map(String::as_str)
            .unwrap_or("0");
        let fail = self
            .sleep
            .suspend_stats
            .get("fail")
            .map(String::as_str)
            .unwrap_or("0");
        let last_dev = self
            .sleep
            .suspend_stats
            .get("last_failed_dev")
            .map(String::as_str)
            .filter(|s| !s.is_empty());
        let last_err = self
            .sleep
            .suspend_stats
            .get("last_failed_errno")
            .map(String::as_str)
            .filter(|s| !s.is_empty() && *s != "0");
        let mut s = format!("ok={succ} fail={fail}");
        if let Some(dev) = last_dev {
            let _ = write!(s, " last_fail={dev}");
            if let Some(err) = last_err {
                let _ = write!(s, "({err})");
            }
        }
        if let Some(top) = self
            .sleep
            .wakeup_devices
            .iter()
            .find(|w| w.wakeup_count > 0 || w.event_count > 0)
        {
            let _ = write!(s, " top_wake={}(w={} e={})", top.name, top.wakeup_count, top.event_count);
        }
        s
    }

    /// Key-value display lines grouped by tab for the handheld Launcher inspector.
    pub fn tab_lines(&self, tab: ReportTab) -> Vec<(String, String)> {
        let mut rows = Vec::new();
        let push = |rows: &mut Vec<(String, String)>, k: &str, v: String| {
            if !v.is_empty() {
                rows.push((k.to_string(), v));
            }
        };
        match tab {
            ReportTab::Overview => {
                push(&mut rows, "Board", self.board.detected.clone());
                if let Some(m) = &self.board.dt_model {
                    push(&mut rows, "DT Model", m.clone());
                }
                if !self.board.dt_compatible.is_empty() {
                    push(&mut rows, "Compatible", self.board.dt_compatible.join(", "));
                }
                if let Some(dtb) = &self.uboot.gizlet_dtb {
                    let sel = self.uboot.gizlet_selection.as_deref().unwrap_or("?");
                    let hwrev = self.uboot.hwrev.as_deref().unwrap_or("?");
                    push(&mut rows, "U-Boot DTB", format!("{dtb} ({sel}, hwrev={hwrev})"));
                }
                if let Some(soc) = self
                    .board
                    .soc_id
                    .as_deref()
                    .or(self.board.soc_family.as_deref())
                {
                    let rev = self
                        .board
                        .soc_revision
                        .as_deref()
                        .map(|r| format!(" ({r})"))
                        .unwrap_or_default();
                    push(&mut rows, "SoC", format!("{soc}{rev}"));
                }
                if let Some(kb) = self.board.mem_total_kb {
                    let avail = self
                        .board
                        .mem_available_kb
                        .map(|a| format!(" (free {} MiB)", a / 1024))
                        .unwrap_or_default();
                    push(&mut rows, "Memory", format!("{} MiB{avail}", kb / 1024));
                }
                push(&mut rows, "Kernel", self.meta.kernel.clone());
                push(
                    &mut rows,
                    "Versions",
                    format!(
                        "Launcher {} · Runtime {}",
                        self.meta.launcher_version, self.meta.runtime_version
                    ),
                );
                if let Some(os) = &self.meta.os_version {
                    push(&mut rows, "OS", os.clone());
                }
                if let Some(dsi) = self.display.dsi_probe.first() {
                    push(&mut rows, "Panel DSI", dsi.clone());
                }
                if !self.display.drm_connectors.is_empty() {
                    let s = self
                        .display
                        .drm_connectors
                        .iter()
                        .map(|c| {
                            let mode = c.modes.first().map(String::as_str).unwrap_or("-");
                            format!("{}:{} {}", c.name, c.status.as_deref().unwrap_or("?"), mode)
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    push(&mut rows, "DRM", s);
                }
                if let Some(pmic) = &self.power.pmic_id {
                    push(&mut rows, "PMIC ID", pmic.clone());
                }
                if let Some(bat) = self
                    .power
                    .supplies
                    .iter()
                    .find(|s| s.supply_type.as_deref() == Some("Battery") && s.scope.as_deref() != Some("Device"))
                {
                    let cap = bat.capacity_pct.as_deref().unwrap_or("?");
                    let mv = bat.voltage_mv.map(|v| format!(" {v}mV")).unwrap_or_default();
                    let ma = bat.current_ma.map(|c| format!(" {c:+}mA")).unwrap_or_default();
                    let st = bat.status.as_deref().unwrap_or("?");
                    push(&mut rows, "Battery", format!("{cap}%{mv}{ma} ({st})"));
                }
                push(&mut rows, "Sleep", self.sleep_summary_line());
                let failed = if self.connectivity.failed_units.is_empty() {
                    "none".into()
                } else {
                    self.connectivity.failed_units.join(", ")
                };
                push(&mut rows, "Failed Units", failed);
            }
            ReportTab::Sleep => {
                push(
                    &mut rows,
                    "Power State",
                    format!(
                        "states={} · mem_sleep={}",
                        self.sleep.power_states.as_deref().unwrap_or("-"),
                        self.sleep.mem_sleep.as_deref().unwrap_or("-")
                    ),
                );
                push(
                    &mut rows,
                    "Wakeup Totals",
                    format!(
                        "active={} events={} wakeups={}",
                        self.sleep.active_wakeup_sources,
                        self.sleep.total_wakeup_events,
                        self.sleep.total_wakeup_aborts
                    ),
                );
                if let Some(st) = &self.sleep.power_service_state {
                    push(&mut rows, "gizlet-power", st.clone());
                }
                if self.sleep.suspend_stats.is_empty() {
                    push(&mut rows, "suspend_stats", "unavailable".into());
                } else {
                    for (k, v) in &self.sleep.suspend_stats {
                        if !v.is_empty() && v != "0" || matches!(k.as_str(), "success" | "fail") {
                            push(&mut rows, &format!("stat.{k}"), v.clone());
                        }
                    }
                }
                if !self.sleep.enabled_wake_attrs.is_empty() {
                    push(&mut rows, "Wake Enabled", self.sleep.enabled_wake_attrs.join(", "));
                }
                for w in self.sleep.wakeup_devices.iter().take(12) {
                    let dev = w.device.as_deref().unwrap_or("-");
                    push(
                        &mut rows,
                        &format!("wake:{}", w.name),
                        format!(
                            "wake={} evt={} act={} prevent={}ms ({})",
                            w.wakeup_count, w.event_count, w.active_count, w.prevent_suspend_time_ms, dev
                        ),
                    );
                }
                for line in self.sleep.power_journal.iter().rev().take(12).rev() {
                    push(&mut rows, "power.log", line.clone());
                }
                for line in self.sleep.pm_dmesg.iter().rev().take(12).rev() {
                    push(&mut rows, "pm.dmesg", line.clone());
                }
            }
            ReportTab::Hardware => {
                for p in &self.compute.cpufreq {
                    let avail = p
                        .available_mhz
                        .iter()
                        .map(|m| m.to_string())
                        .collect::<Vec<_>>()
                        .join("/");
                    push(
                        &mut rows,
                        &format!("CPU {}", p.policy),
                        format!(
                            "{} MHz [{}] ({})",
                            p.cur_mhz.unwrap_or(0),
                            p.governor.as_deref().unwrap_or("?"),
                            avail
                        ),
                    );
                }
                for g in &self.compute.devfreq {
                    push(
                        &mut rows,
                        &format!("GPU {}", g.name),
                        format!(
                            "{} MHz [{}]",
                            g.cur_mhz.unwrap_or(0),
                            g.governor.as_deref().unwrap_or("?")
                        ),
                    );
                }
                for adc in &self.compute.iio_adc {
                    let ch = adc
                        .channels
                        .iter()
                        .map(|(k, v)| format!("{}={v}", k.trim_start_matches("in_voltage").trim_end_matches("_raw")))
                        .collect::<Vec<_>>()
                        .join(" ");
                    push(&mut rows, &format!("ADC {}", adc.name), ch);
                }
                for blk in &self.storage.blocks {
                    push(
                        &mut rows,
                        &format!("Disk {}", blk.name),
                        format!(
                            "{} {} MiB ({})",
                            blk.dev_type.as_deref().unwrap_or("?"),
                            blk.size_mib.unwrap_or(0),
                            blk.hw_name.as_deref().unwrap_or("-")
                        ),
                    );
                }
                for ios in &self.storage.mmc_ios {
                    push(&mut rows, &format!("MMC {}", ios.host), ios.summary.clone());
                }
                for s in &self.storage.sdio_devices {
                    push(
                        &mut rows,
                        &format!("SDIO {}", s.id),
                        format!(
                            "{}:{} drv={}",
                            s.vendor.as_deref().unwrap_or("?"),
                            s.device.as_deref().unwrap_or("?"),
                            s.driver.as_deref().unwrap_or("none")
                        ),
                    );
                }
                push(&mut rows, "USB Route", self.connectivity.usb_route_summary.clone());
                for u in &self.connectivity.usb_devices {
                    let drv = if u.drivers.is_empty() {
                        "no-drv".into()
                    } else {
                        u.drivers.join(",")
                    };
                    let prod = u.product.as_deref().or(u.manufacturer.as_deref()).unwrap_or("");
                    let wk = u.power_wakeup.as_deref().unwrap_or("-");
                    push(
                        &mut rows,
                        &format!("USB {}", u.bus_path),
                        format!("{} {prod} [{drv}] wake={wk}", u.vid_pid),
                    );
                }
                for n in &self.connectivity.net_interfaces {
                    push(
                        &mut rows,
                        &format!("Net {}", n.name),
                        format!(
                            "{} drv={} state={}",
                            n.kind,
                            n.driver.as_deref().unwrap_or("-"),
                            n.operstate.as_deref().unwrap_or("?")
                        ),
                    );
                }
                if !self.connectivity.bluetooth.is_empty() {
                    push(&mut rows, "Bluetooth", self.connectivity.bluetooth.join(", "));
                }
                for i2c in &self.power.i2c_devices {
                    push(
                        &mut rows,
                        &format!("I2C {}", i2c.addr),
                        format!("{} ({})", i2c.name, i2c.driver.as_deref().unwrap_or("unbound")),
                    );
                }
                for card in &self.peripherals.audio_cards {
                    push(&mut rows, "Audio", card.clone());
                }
                for inp in &self.peripherals.input_devices {
                    push(
                        &mut rows,
                        "Input",
                        format!("{} ({})", inp.name, inp.handlers.as_deref().unwrap_or("-")),
                    );
                }
            }
            ReportTab::Boot => {
                push(&mut rows, "Source", self.uboot.source.clone());
                if let Some(v) = &self.uboot.hwrev {
                    push(&mut rows, "hwrev", v.clone());
                }
                if let Some(v) = &self.uboot.gizlet_select_mode {
                    let file = self
                        .uboot
                        .gizlet_select_file
                        .as_deref()
                        .map(|f| format!(" ({f})"))
                        .unwrap_or_default();
                    push(&mut rows, "select_mode", format!("{v}{file}"));
                }
                if let Some(v) = &self.uboot.gizlet_selection {
                    push(&mut rows, "selection", v.clone());
                }
                if let Some(v) = &self.uboot.gizlet_dtb {
                    push(&mut rows, "gizlet_dtb", v.clone());
                }
                if let Some(v) = &self.uboot.gizlet_emmc {
                    let sz = self
                        .uboot
                        .gizlet_emmc_size
                        .as_deref()
                        .map(|s| format!(" ({s})"))
                        .unwrap_or_default();
                    push(&mut rows, "gizlet_emmc", format!("{v}{sz}"));
                }
                if let Some(v) = &self.uboot.gizlet_lcd_rst {
                    push(&mut rows, "lcd_rst", v.clone());
                }
                if let Some(v) = &self.uboot.gizlet_diag {
                    push(&mut rows, "gizlet_diag", v.clone());
                }
                if !self.uboot.active_overrides.is_empty() {
                    push(&mut rows, "Overrides", self.uboot.active_overrides.join(", "));
                }
                if !self.uboot.boot_files.is_empty() {
                    push(&mut rows, "Boot Files", self.uboot.boot_files.join(", "));
                }
                if let Some(raw) = &self.uboot.raw {
                    for line in raw.lines().take(48) {
                        let trimmed = line.trim();
                        if !trimmed.is_empty() {
                            push(&mut rows, "uboot.log", trimmed.to_string());
                        }
                    }
                }
            }
        }
        rows
    }

    /// Formats the complete lossless, privacy-redacted plain-text diagnostic report.
    pub fn render_text(&self) -> String {
        let mut out = String::with_capacity(16 * 1024);
        let _ = writeln!(out, "# GIZLET HARDWARE & SLEEP DIAGNOSTICS v{}", self.meta.schema);
        let _ = writeln!(out, "captured_at_utc={}", self.meta.captured_at_utc);
        let _ = writeln!(out, "os_version={}", self.meta.os_version.as_deref().unwrap_or("unknown"));
        let _ = writeln!(out, "launcher_version={}", self.meta.launcher_version);
        let _ = writeln!(out, "runtime_version={}", self.meta.runtime_version);
        let _ = writeln!(out, "kernel={}", self.meta.kernel);
        if let Some(u) = self.meta.uptime_s {
            let _ = writeln!(out, "uptime_s={u}");
        }
        if let Some(c) = &self.meta.cmdline {
            let _ = writeln!(out, "cmdline={c}");
        }

        let _ = writeln!(out, "\n== Board & SoC");
        let _ = writeln!(out, "detected_board={}", self.board.detected);
        let _ = writeln!(out, "dt_model={}", self.board.dt_model.as_deref().unwrap_or("unknown"));
        let _ = writeln!(out, "dt_compatible={}", self.board.dt_compatible.join(","));
        if let Some(v) = &self.board.soc_id {
            let _ = writeln!(out, "soc_id={v}");
        }
        if let Some(v) = &self.board.soc_family {
            let _ = writeln!(out, "soc_family={v}");
        }
        if let Some(v) = &self.board.soc_revision {
            let _ = writeln!(out, "soc_revision={v}");
        }
        if let Some(v) = &self.board.soc_machine {
            let _ = writeln!(out, "soc_machine={v}");
        }
        if let Some(v) = &self.board.cpu_summary {
            let _ = writeln!(out, "cpu={v}");
        }
        if let Some(kb) = self.board.mem_total_kb {
            let _ = writeln!(
                out,
                "mem_kb=total:{kb} available:{}",
                self.board.mem_available_kb.map(|a| a.to_string()).unwrap_or_else(|| "?".into())
            );
        }

        let _ = writeln!(out, "\n== Sleep & Wakeup");
        let _ = writeln!(out, "summary={}", self.sleep_summary_line());
        let _ = writeln!(out, "power_states={}", self.sleep.power_states.as_deref().unwrap_or("unavailable"));
        let _ = writeln!(out, "mem_sleep={}", self.sleep.mem_sleep.as_deref().unwrap_or("unavailable"));
        let _ = writeln!(
            out,
            "wakeup_totals=active:{} events:{} wakeups:{}",
            self.sleep.active_wakeup_sources,
            self.sleep.total_wakeup_events,
            self.sleep.total_wakeup_aborts
        );
        let _ = writeln!(out, "gizlet_power_service={}", self.sleep.power_service_state.as_deref().unwrap_or("unknown"));
        if let Some(cfg) = &self.sleep.power_config {
            let _ = writeln!(out, "power_ini={}", cfg.replace('\n', "; "));
        }
        if !self.sleep.suspend_stats.is_empty() {
            let _ = writeln!(out, "-- suspend_stats");
            for (k, v) in &self.sleep.suspend_stats {
                let _ = writeln!(out, "{k}={v}");
            }
        }
        if !self.sleep.enabled_wake_attrs.is_empty() {
            let _ = writeln!(out, "-- power/wakeup enabled");
            for d in &self.sleep.enabled_wake_attrs {
                let _ = writeln!(out, "  {d}");
            }
        }
        if !self.sleep.wakeup_devices.is_empty() {
            let _ = writeln!(out, "-- /sys/class/wakeup (sorted by wakeup/event activity)");
            for w in &self.sleep.wakeup_devices {
                let _ = writeln!(
                    out,
                    "  {} name={} dev={} active={} events={} wakeups={} expire={} active_ms={} total_ms={} max_ms={} prevent_ms={}",
                    w.id,
                    w.name,
                    w.device.as_deref().unwrap_or("-"),
                    w.active_count,
                    w.event_count,
                    w.wakeup_count,
                    w.expire_count,
                    w.active_time_ms,
                    w.total_time_ms,
                    w.max_time_ms,
                    w.prevent_suspend_time_ms,
                );
            }
        }
        if !self.sleep.debugfs_wakeup_sources.is_empty() {
            let _ = writeln!(out, "-- debugfs wakeup_sources (non-zero)");
            for line in &self.sleep.debugfs_wakeup_sources {
                let _ = writeln!(out, "  {line}");
            }
        }
        if !self.sleep.power_journal.is_empty() {
            let _ = writeln!(out, "-- journalctl -b -u gizlet-power");
            for line in &self.sleep.power_journal {
                let _ = writeln!(out, "  {line}");
            }
        }
        if !self.sleep.pm_dmesg.is_empty() {
            let _ = writeln!(out, "-- PM / DSI / MMC / USB / Wi-Fi dmesg");
            for line in &self.sleep.pm_dmesg {
                let _ = writeln!(out, "  {line}");
            }
        }
        if !self.sleep.interrupts.is_empty() {
            let _ = writeln!(out, "-- /proc/interrupts");
            for line in &self.sleep.interrupts {
                let _ = writeln!(out, "  {line}");
            }
        }

        let _ = writeln!(out, "\n== Display & Backlight");
        if self.display.dsi_probe.is_empty() {
            let _ = writeln!(out, "dsi_probe=none");
        } else {
            for line in &self.display.dsi_probe {
                let _ = writeln!(out, "dsi_probe={line}");
            }
        }
        for c in &self.display.drm_connectors {
            let _ = writeln!(
                out,
                "drm={} status={} enabled={} dpms={} modes={}",
                c.name,
                c.status.as_deref().unwrap_or("?"),
                c.enabled.as_deref().unwrap_or("?"),
                c.dpms.as_deref().unwrap_or("?"),
                c.modes.join(",")
            );
        }
        for b in &self.display.backlights {
            let _ = writeln!(
                out,
                "backlight={} cur={} actual={} max={} bl_power={}",
                b.name,
                b.brightness.as_deref().unwrap_or("?"),
                b.actual_brightness.as_deref().unwrap_or("?"),
                b.max_brightness.as_deref().unwrap_or("?"),
                b.bl_power.as_deref().unwrap_or("?")
            );
        }

        let _ = writeln!(out, "\n== Compute, Thermal & SARADC");
        for p in &self.compute.cpufreq {
            let avail = p
                .available_mhz
                .iter()
                .map(|m| m.to_string())
                .collect::<Vec<_>>()
                .join(",");
            let _ = writeln!(
                out,
                "cpufreq.{} cur={}MHz min={}MHz max={}MHz gov={} opp=[{}]",
                p.policy,
                p.cur_mhz.unwrap_or(0),
                p.min_mhz.unwrap_or(0),
                p.max_mhz.unwrap_or(0),
                p.governor.as_deref().unwrap_or("?"),
                avail
            );
        }
        for d in &self.compute.devfreq {
            let avail = d
                .available_mhz
                .iter()
                .map(|m| m.to_string())
                .collect::<Vec<_>>()
                .join(",");
            let _ = writeln!(
                out,
                "devfreq.{} cur={}MHz min={}MHz max={}MHz gov={} opp=[{}]",
                d.name,
                d.cur_mhz.unwrap_or(0),
                d.min_mhz.unwrap_or(0),
                d.max_mhz.unwrap_or(0),
                d.governor.as_deref().unwrap_or("?"),
                avail
            );
        }
        for t in &self.compute.thermals {
            let _ = writeln!(out, "thermal.{}={:.1}C", t.name, t.temp_c);
        }
        for adc in &self.compute.iio_adc {
            let ch = adc
                .channels
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(" ");
            let _ = writeln!(
                out,
                "adc.{} scale={} {ch}",
                adc.name,
                adc.scale.as_deref().unwrap_or("?")
            );
        }

        let _ = writeln!(out, "\n== Power, PMIC, I2C & Regulators");
        if let Some(pid) = &self.power.pmic_id {
            let _ = writeln!(out, "pmic_id={pid}");
        }
        for s in &self.power.supplies {
            let _ = writeln!(
                out,
                "supply.{} type={} scope={} status={} online={} present={} cap={}% level={} v={}mV i={}mA p={}mW full={}mAh design={}mAh now={}mAh",
                s.name,
                s.supply_type.as_deref().unwrap_or("?"),
                s.scope.as_deref().unwrap_or("-"),
                s.status.as_deref().unwrap_or("?"),
                s.online.as_deref().unwrap_or("-"),
                s.present.as_deref().unwrap_or("-"),
                s.capacity_pct.as_deref().unwrap_or("?"),
                s.capacity_level.as_deref().unwrap_or("-"),
                s.voltage_mv.map(|v| v.to_string()).unwrap_or_else(|| "?".into()),
                s.current_ma.map(|v| v.to_string()).unwrap_or_else(|| "?".into()),
                s.power_mw.map(|v| v.to_string()).unwrap_or_else(|| "?".into()),
                s.charge_full_mah.map(|v| v.to_string()).unwrap_or_else(|| "?".into()),
                s.charge_full_design_mah.map(|v| v.to_string()).unwrap_or_else(|| "?".into()),
                s.charge_now_mah.map(|v| v.to_string()).unwrap_or_else(|| "?".into()),
            );
        }
        for i2c in &self.power.i2c_devices {
            let _ = writeln!(
                out,
                "i2c.{} name={} driver={}",
                i2c.addr,
                i2c.name,
                i2c.driver.as_deref().unwrap_or("none")
            );
        }
        for r in &self.power.regulators {
            let _ = writeln!(
                out,
                "regulator.{} state={} uV={} users={}",
                r.name,
                r.state.as_deref().unwrap_or("?"),
                r.microvolts.as_deref().unwrap_or("?"),
                r.num_users.as_deref().unwrap_or("?")
            );
        }
        if !self.power.regulator_summary.is_empty() {
            let _ = writeln!(out, "-- regulator_summary");
            for line in &self.power.regulator_summary {
                let _ = writeln!(out, "  {line}");
            }
        }
        if !self.power.pmic_registers.is_empty() {
            let _ = writeln!(out, "-- pmic_registers (0-0020)");
            for line in &self.power.pmic_registers {
                let _ = writeln!(out, "  {line}");
            }
        }

        let _ = writeln!(out, "\n== Storage & SDIO");
        for b in &self.storage.blocks {
            let _ = writeln!(
                out,
                "block.{} type={} size_mib={} name={} manfid={} oemid={}",
                b.name,
                b.dev_type.as_deref().unwrap_or("?"),
                b.size_mib.map(|v| v.to_string()).unwrap_or_else(|| "?".into()),
                b.hw_name.as_deref().unwrap_or("-"),
                b.manfid.as_deref().unwrap_or("-"),
                b.oemid.as_deref().unwrap_or("-")
            );
        }
        for ios in &self.storage.mmc_ios {
            let _ = writeln!(out, "mmc_ios.{}={}", ios.host, ios.summary);
        }
        for s in &self.storage.sdio_devices {
            let _ = writeln!(
                out,
                "sdio.{} vendor={} device={} class={} driver={}",
                s.id,
                s.vendor.as_deref().unwrap_or("?"),
                s.device.as_deref().unwrap_or("?"),
                s.class.as_deref().unwrap_or("?"),
                s.driver.as_deref().unwrap_or("none")
            );
        }
        for m in &self.storage.mounts {
            let _ = writeln!(out, "mount={m}");
        }

        let _ = writeln!(out, "\n== USB, Wi-Fi, Bluetooth & Services");
        let _ = writeln!(out, "usb_route={}", self.connectivity.usb_route_summary);
        for u in &self.connectivity.usb_devices {
            let _ = writeln!(
                out,
                "usb.{} id={} speed={} class={} mfg={} prod={} drivers={} wakeup={} control={} runtime={}",
                u.bus_path,
                u.vid_pid,
                u.speed.as_deref().unwrap_or("?"),
                u.device_class.as_deref().unwrap_or("?"),
                u.manufacturer.as_deref().unwrap_or("-"),
                u.product.as_deref().unwrap_or("-"),
                if u.drivers.is_empty() { "none".into() } else { u.drivers.join(",") },
                u.power_wakeup.as_deref().unwrap_or("-"),
                u.power_control.as_deref().unwrap_or("-"),
                u.runtime_status.as_deref().unwrap_or("-")
            );
        }
        for n in &self.connectivity.net_interfaces {
            let _ = writeln!(
                out,
                "net.{} kind={} driver={} operstate={} carrier={} modalias={}",
                n.name,
                n.kind,
                n.driver.as_deref().unwrap_or("none"),
                n.operstate.as_deref().unwrap_or("?"),
                n.carrier.as_deref().unwrap_or("?"),
                n.modalias.as_deref().unwrap_or("-")
            );
        }
        for rf in &self.connectivity.rfkill {
            let _ = writeln!(
                out,
                "rfkill.{} type={} soft={} hard={}",
                rf.name,
                rf.rfkill_type.as_deref().unwrap_or("?"),
                rf.soft.as_deref().unwrap_or("?"),
                rf.hard.as_deref().unwrap_or("?")
            );
        }
        let _ = writeln!(
            out,
            "bluetooth={}",
            if self.connectivity.bluetooth.is_empty() {
                "none".into()
            } else {
                self.connectivity.bluetooth.join(",")
            }
        );
        for (svc, st) in &self.connectivity.services {
            let _ = writeln!(out, "service.{svc}={st}");
        }
        let _ = writeln!(
            out,
            "failed_units={}",
            if self.connectivity.failed_units.is_empty() {
                "none".into()
            } else {
                self.connectivity.failed_units.join(",")
            }
        );
        if !self.connectivity.ip_addrs.is_empty() {
            let _ = writeln!(out, "-- ip addr");
            for line in &self.connectivity.ip_addrs {
                let _ = writeln!(out, "  {line}");
            }
        }
        if !self.connectivity.ip_routes.is_empty() {
            let _ = writeln!(out, "-- ip route");
            for line in &self.connectivity.ip_routes {
                let _ = writeln!(out, "  {line}");
            }
        }
        if !self.connectivity.ip_neigh.is_empty() {
            let _ = writeln!(out, "-- ip neigh");
            for line in &self.connectivity.ip_neigh {
                let _ = writeln!(out, "  {line}");
            }
        }
        if !self.connectivity.listening_ports.is_empty() {
            let _ = writeln!(out, "-- ss -tln");
            for line in &self.connectivity.listening_ports {
                let _ = writeln!(out, "  {line}");
            }
        }
        if !self.connectivity.resolved_status.is_empty() {
            let _ = writeln!(out, "-- resolvectl status");
            for line in &self.connectivity.resolved_status {
                let _ = writeln!(out, "  {line}");
            }
        }
        if !self.connectivity.wifi_station.is_empty() {
            let _ = writeln!(out, "-- iwctl station");
            for line in &self.connectivity.wifi_station {
                let _ = writeln!(out, "  {line}");
            }
        }
        if !self.connectivity.network_journal.is_empty() {
            let _ = writeln!(out, "-- network & ssh journal");
            for line in &self.connectivity.network_journal {
                let _ = writeln!(out, "  {line}");
            }
        }

        let _ = writeln!(out, "\n== Audio, Input, LEDs & GPIO");
        for c in &self.peripherals.audio_cards {
            let _ = writeln!(out, "audio={c}");
        }
        if !self.peripherals.audio_mixer.is_empty() {
            let _ = writeln!(out, "mixer={}", self.peripherals.audio_mixer.join(", "));
        }
        for inp in &self.peripherals.input_devices {
            let _ = writeln!(
                out,
                "input={} id={} handlers={}",
                inp.name,
                inp.bus_id.as_deref().unwrap_or("-"),
                inp.handlers.as_deref().unwrap_or("-")
            );
        }
        for led in &self.peripherals.leds {
            let _ = writeln!(
                out,
                "led.{} brightness={}/{} trigger={}",
                led.name,
                led.brightness,
                led.max_brightness,
                led.trigger.as_deref().unwrap_or("none")
            );
        }
        if !self.peripherals.gpio_debug.is_empty() {
            let _ = writeln!(out, "-- /sys/kernel/debug/gpio");
            for line in &self.peripherals.gpio_debug {
                let _ = writeln!(out, "  {line}");
            }
        }

        let _ = writeln!(out, "\n== Boot Partition & U-Boot Log");
        let _ = writeln!(out, "source={}", self.uboot.source);
        if let Some(v) = &self.uboot.hwrev {
            let _ = writeln!(out, "hwrev={v}");
        }
        if let Some(v) = &self.uboot.gizlet_select_mode {
            let _ = writeln!(out, "gizlet_select_mode={v}");
        }
        if let Some(v) = &self.uboot.gizlet_select_file {
            let _ = writeln!(out, "gizlet_select_file={v}");
        }
        if let Some(v) = &self.uboot.gizlet_selection {
            let _ = writeln!(out, "gizlet_selection={v}");
        }
        if let Some(v) = &self.uboot.gizlet_dtb {
            let _ = writeln!(out, "gizlet_dtb={v}");
        }
        if let Some(v) = &self.uboot.gizlet_stage {
            let _ = writeln!(out, "gizlet_stage={v}");
        }
        if let Some(v) = &self.uboot.gizlet_emmc {
            let _ = writeln!(out, "gizlet_emmc={v}");
        }
        if let Some(v) = &self.uboot.gizlet_emmc_size {
            let _ = writeln!(out, "gizlet_emmc_size={v}");
        }
        if let Some(v) = &self.uboot.gizlet_lcd_rst {
            let _ = writeln!(out, "gizlet_lcd_rst={v}");
        }
        if let Some(v) = &self.uboot.gizlet_diag {
            let _ = writeln!(out, "gizlet_diag={v}");
        }
        if !self.uboot.active_overrides.is_empty() {
            let _ = writeln!(out, "overrides={}", self.uboot.active_overrides.join(","));
        }
        if !self.uboot.boot_files.is_empty() {
            let _ = writeln!(out, "boot_files={}", self.uboot.boot_files.join(", "));
        }
        if let Some(raw) = &self.uboot.raw {
            let _ = writeln!(out, "-- uboot.log");
            out.push_str(raw);
            if !raw.ends_with('\n') {
                out.push('\n');
            }
        }

        if !self.dmesg_tail.is_empty() {
            let _ = writeln!(out, "\n== dmesg tail");
            for line in &self.dmesg_tail {
                let _ = writeln!(out, "{line}");
            }
        }

        out
    }
}
