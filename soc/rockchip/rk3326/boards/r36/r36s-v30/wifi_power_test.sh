#!/bin/sh
set -eu

src=$1
FIXTURE=$(mktemp -d "${TMPDIR:-/tmp}/wifi-power-test.XXXXXX")
trap 'rm -rf "$FIXTURE"' EXIT

# Static contract checks on wifi-power.c:
# 1. Must never guess onboard Wi-Fi presence from the display panel profile.
if grep -qE 'r36_is_panel0_st7703|gizlet_r36s_panel_profile_name|dw_mipi_dsi\.h' "$src"; then
    echo "FAIL: wifi-power.c still depends on panel profile heuristics" >&2
    exit 1
fi
# 2. Must not hardcode single PID 0x0179.
if grep -q '0x0179' "$src"; then
    echo "FAIL: wifi-power.c still hardcodes single PID 0x0179" >&2
    exit 1
fi
# 3. Must autoresume USB devices/root hub before control transfers (avoids -113 -EHOSTUNREACH).
if ! grep -q 'pm_runtime_resume_and_get' "$src" || ! grep -q 'pm_runtime_put_sync_autosuspend' "$src"; then
    echo "FAIL: wifi-power.c must use runtime PM resume/put around USB control transfers" >&2
    exit 1
fi
# 4. Must read extcon VBUS state via of_property_present (not of_property_read_bool on phandle).
if ! grep -q 'extcon_get_edev_by_phandle' "$src" || ! grep -q 'extcon_get_state' "$src"; then
    echo "FAIL: wifi-power.c must query extcon VBUS state" >&2
    exit 1
fi
if grep -q 'of_property_read_bool(dev->of_node, "extcon")' "$src" || ! grep -q 'of_property_present(dev->of_node, "extcon")' "$src"; then
    echo "FAIL: wifi-power.c must check extcon phandle with of_property_present" >&2
    exit 1
fi
# 5. Must request the 4-byte USB 2.0 port status, never sizeof(*ps) / sizeof(struct usb_port_status) in code.
if sed '/^[[:space:]]*\/\*/,/\*\//d; /^[[:space:]]*\*/d; s/\/\/.*//' "$src" | grep -qE 'sizeof\(\*ps\)|sizeof\(struct usb_port_status\)' || ! grep -q 'R36_USB2_PORT_STATUS_LEN' "$src"; then
    echo "FAIL: wifi-power.c must use 4-byte R36_USB2_PORT_STATUS_LEN for USB 2.0 GetPortStatus" >&2
    exit 1
fi
# 6. Must implement sleep PM ops so LDO9 powers down in normal suspend and stays up in quiesced Device mode.
if ! grep -q 'DEFINE_SIMPLE_DEV_PM_OPS' "$src" || ! grep -q 'pm_sleep_ptr(&r36_wifi_pm_ops)' "$src"; then
    echo "FAIL: wifi-power.c must register sleep PM ops" >&2
    exit 1
fi
# 7. Must power-cycle LDO9 in err_restore after an attempted REG_SYS_FUNC soft-disconnect write.
if ! grep -q 'r36_quiesce_fail_needs_power_cycle' "$src" || ! grep -q 'r36_wifi_power_cycle' "$src"; then
    echo "FAIL: wifi-power.c must power-cycle LDO9 after failed soft-disconnect" >&2
    exit 1
fi

# Extract verbatim pure logic block from wifi-power.c so host tests execute the
# exact C code built into the RK3326 kernel.
awk '
/^\/\* GIZLET_WIFI_POWER_LOGIC_BEGIN \*\/$/ { inside = 1; next }
inside && /^\/\* GIZLET_WIFI_POWER_LOGIC_END \*\/$/ { inside = 0; found = 1; exit }
inside { print }
END { if (!found) exit 1 }
' "$src" > "$FIXTURE/logic.inc.c"

if [ ! -s "$FIXTURE/logic.inc.c" ]; then
    echo "FAIL: extracted wifi-power logic snippet is empty" >&2
    exit 1
fi

cat > "$FIXTURE/test.c" <<'EOF'
#include <errno.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef uint8_t u8;
typedef uint16_t u16;

#include "logic.inc.c"

static void expect_bool(const char *name, bool got, bool want)
{
	if (got != want) {
		fprintf(stderr, "FAIL %s: got=%d want=%d\n", name, got, want);
		exit(1);
	}
}

static void expect_int(const char *name, int got, int want)
{
	if (got != want) {
		fprintf(stderr, "FAIL %s: got=%d want=%d\n", name, got, want);
		exit(1);
	}
}

static void expect_u8(const char *name, u8 got, u8 want)
{
	if (got != want) {
		fprintf(stderr, "FAIL %s: got=0x%02x want=0x%02x\n", name, got, want);
		exit(1);
	}
}

static void expect_err(const char *name, enum r36_wifi_error got,
		       enum r36_wifi_error want)
{
	if (got != want) {
		fprintf(stderr, "FAIL %s: got=%d want=%d\n", name, got, want);
		exit(1);
	}
}

int main(void)
{
	/* USB 2.0 GetPortStatus 4-byte contract (fixes #132) */
	expect_int("usb2-port-status-len-4", R36_USB2_PORT_STATUS_LEN, 4);
	expect_int("port1-idle-4byte-empty", r36_port_status_is_idle(4, 0x0100, 0x0000), 1);
	expect_int("port1-busy-connected", r36_port_status_is_idle(4, 0x0101, 0x0000), 0);
	expect_int("port1-busy-change", r36_port_status_is_idle(4, 0x0100, 0x0001), 0);
	expect_int("port1-short-read-eio", r36_port_status_is_idle(3, 0x0000, 0x0000), -EIO);
	expect_int("port1-zero-read-eio", r36_port_status_is_idle(0, 0x0000, 0x0000), -EIO);
	expect_int("port1-errno-preserved", r36_port_status_is_idle(-EHOSTUNREACH, 0, 0), -EHOSTUNREACH);

	/* Failed quiesce recovery & sleep PM LDO9 gating (fixes #133, #152) */
	expect_bool("quiesce-fail-before-write-no-cycle",
		    r36_quiesce_fail_needs_power_cycle(false, true), false);
	expect_bool("quiesce-fail-after-write-cycles-ldo9",
		    r36_quiesce_fail_needs_power_cycle(true, true), true);
	expect_bool("quiesce-fail-wifi-off-no-cycle",
		    r36_quiesce_fail_needs_power_cycle(true, false), false);

	expect_int("suspend-disabled-wifi-on-cuts-ldo9",
		   r36_suspend_wifi_decide(R36_WIFI_DISABLED, true, false),
		   R36_SUSPEND_WIFI_DISABLE_AND_RESUME);
	expect_int("suspend-disabled-mid-retry-still-resumes-ldo9",
		   r36_suspend_wifi_decide(R36_WIFI_DISABLED, false, true),
		   R36_SUSPEND_WIFI_RESUME_ONLY);
	expect_int("suspend-disabled-preboot-wifi-off-noop",
		   r36_suspend_wifi_decide(R36_WIFI_DISABLED, false, false),
		   R36_SUSPEND_WIFI_KEEP);
	expect_int("suspend-device-quiesced-keeps-ldo9",
		   r36_suspend_wifi_decide(R36_WIFI_DEVICE, true, false),
		   R36_SUSPEND_WIFI_KEEP);
	expect_int("suspend-device-wifiless-keeps-off",
		   r36_suspend_wifi_decide(R36_WIFI_DEVICE, false, false),
		   R36_SUSPEND_WIFI_KEEP);
	expect_int("suspend-host-keeps-off",
		   r36_suspend_wifi_decide(R36_WIFI_HOST, false, false),
		   R36_SUSPEND_WIFI_KEEP);

	/* REG_SYS_FUNC bit definitions and read-only probe validation */
	expect_u8("usba-bit", RTL_SYS_FUNC_USBA, 0x04);
	expect_u8("upll-bit", RTL_SYS_FUNC_UPLL, 0x08);
	expect_u8("usbd-bit", RTL_SYS_FUNC_USBD, 0x10);
	expect_bool("probe-rtl8188eu-normal-0x17", r36_rtl_sys_func_supported(0x17), true);
	expect_bool("probe-rtl8188eu-with-upll-0x1f", r36_rtl_sys_func_supported(0x1f), true);
	expect_bool("probe-rtl8188f-0x57", r36_rtl_sys_func_supported(0x57), true);
	expect_bool("probe-zero-unsupported", r36_rtl_sys_func_supported(0x00), false);
	expect_bool("probe-already-quiesced-0x03", r36_rtl_sys_func_supported(0x03), false);
	expect_bool("probe-missing-usbd-0x07", r36_rtl_sys_func_supported(0x07), false);
	expect_bool("probe-missing-usba-0x13", r36_rtl_sys_func_supported(0x13), false);
	expect_bool("probe-bus-float-0xff-rejected", r36_rtl_sys_func_supported(0xff), false);

	/* Read-modify-write preserves non-USB bits; attempt 2 also clears UPLL */
	expect_u8("rmw-attempt1-0x1f", r36_rtl_sys_func_quiesce_val(0x1f, false), 0x0b);
	expect_u8("rmw-attempt2-0x1f", r36_rtl_sys_func_quiesce_val(0x1f, true), 0x03);
	expect_u8("rmw-attempt1-0x17", r36_rtl_sys_func_quiesce_val(0x17, false), 0x03);
	expect_u8("rmw-attempt1-preserves-hi", r36_rtl_sys_func_quiesce_val(0xd7, false), 0xc3);
	expect_u8("rmw-attempt2-preserves-hi", r36_rtl_sys_func_quiesce_val(0xdf, true), 0xc3);

	/* Realtek PID and driver/class filtering */
	expect_bool("pid-0179-allowed", r36_realtek_pid_excluded(0x0179), false);
	expect_bool("pid-8179-allowed", r36_realtek_pid_excluded(0x8179), false);
	expect_bool("pid-f179-allowed", r36_realtek_pid_excluded(0xf179), false);
	expect_bool("pid-b720-allowed", r36_realtek_pid_excluded(0xb720), false);
	expect_bool("pid-1a2b-zerocd-excluded", r36_realtek_pid_excluded(0x1a2b), true);
	expect_bool("pid-8152-eth-excluded", r36_realtek_pid_excluded(0x8152), true);
	expect_bool("pid-8153-eth-excluded", r36_realtek_pid_excluded(0x8153), true);

	expect_bool("drv-rtl8xxxu", r36_is_realtek_wifi_driver("rtl8xxxu"), true);
	expect_bool("drv-rtw88-8821cu", r36_is_realtek_wifi_driver("rtw88_8821cu"), true);
	expect_bool("drv-r8152-not-wifi", r36_is_realtek_wifi_driver("r8152"), false);
	expect_bool("drv-r8152-non-wifi", r36_is_known_non_wifi_driver("r8152"), true);
	expect_bool("drv-usb-storage-non-wifi", r36_is_known_non_wifi_driver("usb-storage"), true);

	/* Candidate classification before and after udev loads rtl8xxxu.ko */
	expect_bool("cand-unbound-vendor-spec",
		    r36_realtek_candidate_decide(false, false, true, false), true);
	expect_bool("cand-bound-rtl8xxxu",
		    r36_realtek_candidate_decide(true, false, true, false), true);
	expect_bool("cand-bound-r8152-rejected",
		    r36_realtek_candidate_decide(false, true, true, false), false);
	expect_bool("cand-mass-storage-rejected",
		    r36_realtek_candidate_decide(false, false, false, true), false);
	expect_bool("cand-mixed-vendor-cdc-rejected",
		    r36_realtek_candidate_decide(false, false, true, true), false);

	/* No-child Device-mode decision truth table */
	expect_err("no-wifi-v12-idle-vbus0-allowed",
		   r36_no_child_decision(0, 1, false, false, false), R36_ERR_NONE);
	expect_err("pc-cable-vbus1-unvalidated-blocked",
		   r36_no_child_decision(1, 1, false, false, false), R36_ERR_CABLE_ATTACHED);
	expect_err("pc-cable-vbus1-persisted-absent-idle-allowed",
		   r36_no_child_decision(1, 1, false, false, true), R36_ERR_NONE);
	expect_err("pc-cable-vbus1-persisted-absent-collision-blocked",
		   r36_no_child_decision(1, 0, false, false, true), R36_ERR_CABLE_ATTACHED);
	expect_err("pc-cable-vbus1-persisted-absent-seen-onboard-blocked",
		   r36_no_child_decision(1, 1, false, true, true), R36_ERR_CABLE_ATTACHED);
	expect_err("port1-busy-collision-blocked",
		   r36_no_child_decision(0, 0, false, false, false), R36_ERR_CABLE_ATTACHED);
	expect_err("seen-onboard-passive-clamp-blocked",
		   r36_no_child_decision(0, 1, false, true, false), R36_ERR_QUIESCE_FAILED);
	expect_err("unconfigured-child-blocked",
		   r36_no_child_decision(0, 1, true, false, false), R36_ERR_QUIESCE_FAILED);
	expect_err("extcon-unavailable-conservative",
		   r36_no_child_decision(-19, 1, false, false, false), R36_ERR_QUIESCE_FAILED);
	expect_err("extcon-unavailable-even-persisted-absent-conservative",
		   r36_no_child_decision(-19, 1, false, false, true), R36_ERR_QUIESCE_FAILED);
	expect_err("root-hub-status-error-conservative",
		   r36_no_child_decision(0, -113, false, false, false), R36_ERR_QUIESCE_FAILED);

	/* Non-Realtek direct OTG child decision & onboard latching truth table */
	expect_err("onboard-hub-vbus0",
		   r36_non_rtl_child_decision(R36_ONBOARD_HUB, 0), R36_ERR_USB_HUB);
	expect_err("external-powered-hub-vbus1",
		   r36_non_rtl_child_decision(R36_ONBOARD_HUB, 1), R36_ERR_CABLE_ATTACHED);
	expect_err("onboard-unsupported-vbus0",
		   r36_non_rtl_child_decision(R36_ONBOARD_UNSUPPORTED, 0),
		   R36_ERR_UNSUPPORTED_DEVICE);
	expect_err("external-powered-other-vbus1",
		   r36_non_rtl_child_decision(R36_ONBOARD_UNSUPPORTED, 1),
		   R36_ERR_CABLE_ATTACHED);

	/* Attach external powered hub/Realtek (VBUS=1) -> unplug (VBUS=0) -> Device mode recovery */
	expect_bool("latch-external-powered-hub-false",
		    r36_should_latch_onboard(R36_ONBOARD_HUB, 1), false);
	expect_bool("latch-external-powered-other-false",
		    r36_should_latch_onboard(R36_ONBOARD_UNSUPPORTED, 1), false);
	expect_bool("latch-external-powered-rtl-false",
		    r36_should_latch_onboard(R36_ONBOARD_RTL_SOFTDISCON, 1), false);
	expect_bool("latch-extcon-unavail-false",
		    r36_should_latch_onboard(R36_ONBOARD_RTL_SOFTDISCON, -19), false);
	expect_bool("latch-onboard-hub-vbus0-true",
		    r36_should_latch_onboard(R36_ONBOARD_HUB, 0), true);
	expect_bool("latch-onboard-rtl-vbus0-true",
		    r36_should_latch_onboard(R36_ONBOARD_RTL_SOFTDISCON, 0), true);
	{
		bool seen_onboard = false;
		/* 1. External powered hub attached while VBUS=1: does not latch seen_onboard. */
		if (r36_should_latch_onboard(R36_ONBOARD_HUB, 1))
			seen_onboard = true;
		expect_bool("ext-hub-does-not-latch", seen_onboard, false);
		expect_err("ext-hub-attached-returns-cable",
			   r36_non_rtl_child_decision(R36_ONBOARD_HUB, 1),
			   R36_ERR_CABLE_ATTACHED);
		/* 2. External powered Realtek adapter attached while VBUS=1: also does not latch. */
		if (r36_should_latch_onboard(R36_ONBOARD_RTL_SOFTDISCON, 1))
			seen_onboard = true;
		expect_bool("ext-rtl-does-not-latch", seen_onboard, false);
		/* 3. Unplugged (VBUS=0, port1 idle): Device mode succeeds cleanly. */
		expect_err("ext-devices-unplugged-device-succeeds",
			   r36_no_child_decision(0, 1, false, seen_onboard, false),
			   R36_ERR_NONE);
	}

	printf("wifi_power_test: all cases passed\n");
	return 0;
}
EOF

cc -std=c99 -Wall -Wextra -Werror -O2 -I "$FIXTURE" "$FIXTURE/test.c" -o "$FIXTURE/test"
"$FIXTURE/test"
