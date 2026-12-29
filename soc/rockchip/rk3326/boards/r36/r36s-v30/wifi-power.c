#include <linux/atomic.h>
#include <linux/build_bug.h>
#include <linux/cleanup.h>
#include <linux/delay.h>
#include <linux/device.h>
#include <linux/errno.h>
#include <linux/extcon.h>
#include <linux/ktime.h>
#include <linux/minmax.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/notifier.h>
#include <linux/of.h>
#include <linux/platform_device.h>
#include <linux/pm.h>
#include <linux/pm_runtime.h>
#include <linux/regulator/consumer.h>
#include <linux/slab.h>
#include <linux/string.h>
#include <linux/sysfs.h>
#include <linux/usb.h>
#include <linux/usb/ch9.h>
#include <linux/usb/ch11.h>
#include <linux/usb/role.h>
#include <linux/workqueue.h>

/* GIZLET_WIFI_POWER_LOGIC_BEGIN */
#define REALTEK_VID			0x0bda
#define REALTEK_PID_ZEROCD		0x1a2b
#define REALTEK_PID_RTL8150		0x8150
#define REALTEK_PID_RTL8152		0x8152
#define REALTEK_PID_RTL8153		0x8153
#define REALTEK_PID_RTL8156		0x8156

/*
 * Standard USB 2.0 Hub GetPortStatus (wValue = 0) always returns 4 bytes
 * (wPortStatus + wPortChange). Linux's struct usb_port_status grew to 8 bytes
 * with USB 3.1 dwExtPortStatus, so requesting sizeof(struct usb_port_status)
 * on a USB 2.0 DWC2 root hub always receives 4 bytes and fails a length == 8
 * check.
 */
#define R36_USB2_PORT_STATUS_LEN	4
#define R36_USB_PORT_STAT_CONNECTION	0x0001U
#define R36_USB_PORT_STAT_C_CONNECTION	0x0001U

/*
 * Realtek rtl8xxxu/rtw88 REG_SYS_FUNC (0x0002) bit layout:
 *   BIT(0): SYS_FUNC_BBRSTB
 *   BIT(1): SYS_FUNC_BB_GLB_RSTN
 *   BIT(2): SYS_FUNC_USBA  (0x04, USB analog PHY)
 *   BIT(3): SYS_FUNC_UPLL  (0x08, USB PLL)
 *   BIT(4): SYS_FUNC_USBD  (0x10, USB digital core)
 * Clearing SYS_FUNC_USBD | SYS_FUNC_USBA via read-modify-write releases D+/D-
 * to Hi-Z while LDO9 stays at 3.3 V so internal ESD clamp diodes remain
 * reverse-biased and do not pull the shared usb20_otg D+ pull-up down in USB
 * Device mode.
 */
#define RTL_SYS_FUNC_USBA		(1U << 2)
#define RTL_SYS_FUNC_UPLL		(1U << 3)
#define RTL_SYS_FUNC_USBD		(1U << 4)
#define RTL_SYS_FUNC_USB_MASK		(RTL_SYS_FUNC_USBD | RTL_SYS_FUNC_USBA)

enum r36_wifi_mode {
	R36_WIFI_DISABLED = 0,
	R36_WIFI_HOST,
	R36_WIFI_DEVICE,
};

enum r36_onboard_kind {
	R36_ONBOARD_UNKNOWN = 0,
	R36_ONBOARD_NONE,
	R36_ONBOARD_RTL_SOFTDISCON,
	R36_ONBOARD_HUB,
	R36_ONBOARD_UNSUPPORTED,
};

enum r36_wifi_error {
	R36_ERR_NONE = 0,
	R36_ERR_NOT_HOST,
	R36_ERR_CABLE_ATTACHED,
	R36_ERR_USB_HUB,
	R36_ERR_UNSUPPORTED_DEVICE,
	R36_ERR_QUIESCE_FAILED,
};

enum r36_suspend_wifi_action {
	R36_SUSPEND_WIFI_KEEP = 0,
	R36_SUSPEND_WIFI_DISABLE_AND_RESUME,
	R36_SUSPEND_WIFI_RESUME_ONLY,
};

static int r36_port_status_is_idle(int xfer_ret, u16 w_port_status,
				   u16 w_port_change)
{
	if (xfer_ret < 0)
		return xfer_ret;
	if (xfer_ret < R36_USB2_PORT_STATUS_LEN)
		return -EIO;
	return !(w_port_status & R36_USB_PORT_STAT_CONNECTION) &&
	       !(w_port_change & R36_USB_PORT_STAT_C_CONNECTION);
}

static bool r36_quiesce_fail_needs_power_cycle(bool quiesce_attempted,
					       bool wifi_on)
{
	return quiesce_attempted && wifi_on;
}

static enum r36_suspend_wifi_action r36_suspend_wifi_decide(enum r36_wifi_mode mode,
							    bool wifi_on,
							    bool probe_retrying)
{
	if (mode != R36_WIFI_DISABLED)
		return R36_SUSPEND_WIFI_KEEP;
	if (wifi_on)
		return R36_SUSPEND_WIFI_DISABLE_AND_RESUME;
	if (probe_retrying)
		return R36_SUSPEND_WIFI_RESUME_ONLY;
	return R36_SUSPEND_WIFI_KEEP;
}

static bool r36_rtl_sys_func_supported(u8 val)
{
	return val != 0xff && (val & RTL_SYS_FUNC_USB_MASK) == RTL_SYS_FUNC_USB_MASK;
}

static u8 r36_rtl_sys_func_quiesce_val(u8 orig, bool also_clear_upll)
{
	u8 target = orig & (u8)~RTL_SYS_FUNC_USB_MASK;

	if (also_clear_upll)
		target &= (u8)~RTL_SYS_FUNC_UPLL;
	return target;
}

static bool r36_realtek_pid_excluded(u16 pid)
{
	return pid == REALTEK_PID_ZEROCD ||
	       pid == REALTEK_PID_RTL8150 ||
	       pid == REALTEK_PID_RTL8152 ||
	       pid == REALTEK_PID_RTL8153 ||
	       pid == REALTEK_PID_RTL8156;
}

static bool r36_is_known_non_wifi_driver(const char *name)
{
	return !strcmp(name, "r8152") ||
	       !strcmp(name, "rtl8150") ||
	       !strcmp(name, "usb-storage") ||
	       !strcmp(name, "uas") ||
	       !strcmp(name, "cdc_ether") ||
	       !strcmp(name, "cdc_ncm") ||
	       !strcmp(name, "rndis_host") ||
	       !strcmp(name, "usbhid") ||
	       !strcmp(name, "snd-usb-audio") ||
	       !strcmp(name, "hub");
}

static bool r36_is_realtek_wifi_driver(const char *name)
{
	return !strcmp(name, "rtl8xxxu") ||
	       !strcmp(name, "r8188eu") ||
	       !strncmp(name, "rtw88", 5);
}

static bool r36_realtek_candidate_decide(bool has_wifi_driver,
					 bool has_non_wifi_driver,
					 bool has_vendor_if,
					 bool has_non_wifi_class)
{
	if (has_non_wifi_driver)
		return false;
	if (has_wifi_driver)
		return true;
	if (has_non_wifi_class)
		return false;
	return has_vendor_if;
}

static enum r36_wifi_error r36_no_child_decision(int vbus_state, int port_idle,
						 bool any_child, bool seen_onboard,
						 bool persisted_absent)
{
	if (port_idle == 1 && !any_child && !seen_onboard) {
		if (vbus_state == 0)
			return R36_ERR_NONE;
		if (vbus_state > 0 && persisted_absent)
			return R36_ERR_NONE;
	}
	if (vbus_state > 0 || port_idle == 0)
		return R36_ERR_CABLE_ATTACHED;
	return R36_ERR_QUIESCE_FAILED;
}

static bool r36_should_latch_onboard(enum r36_onboard_kind kind, int vbus_state)
{
	if (kind == R36_ONBOARD_RTL_SOFTDISCON ||
	    kind == R36_ONBOARD_HUB ||
	    kind == R36_ONBOARD_UNSUPPORTED)
		return vbus_state == 0;
	return false;
}

static enum r36_wifi_error r36_non_rtl_child_decision(enum r36_onboard_kind kind,
						      int vbus_state)
{
	if (vbus_state > 0)
		return R36_ERR_CABLE_ATTACHED;
	if (kind == R36_ONBOARD_HUB)
		return R36_ERR_USB_HUB;
	return R36_ERR_UNSUPPORTED_DEVICE;
}
/* GIZLET_WIFI_POWER_LOGIC_END */

#define RTL_USB_CMD_REQ			0x05
#define RTL_USB_READ			(USB_DIR_IN | USB_TYPE_VENDOR | USB_RECIP_DEVICE)
#define RTL_USB_WRITE			(USB_DIR_OUT | USB_TYPE_VENDOR | USB_RECIP_DEVICE)
#define RTL_REG_SYS_FUNC		0x0002

#define R36_WIFI_POWER_CYCLE_MS		300
#define R36_WIFI_HOST_DROP_TIMEOUT_MS	1500
#define R36_WIFI_ENUM_TIMEOUT_MS	2500
#define R36_WIFI_RECHECK_TIMEOUT_MS	500
#define R36_WIFI_VBUS_SETTLE_MS		2200
#define R36_WIFI_DISCONNECT_TIMEOUT_MS	1000
#define R36_WIFI_POLL_STEP_MS		50
#define R36_WIFI_CTRL_TIMEOUT_MS	1000

struct r36_wifi_power {
	struct device *dev;
	struct regulator *wifi;
	struct regulator *vbus;
	struct extcon_dev *edev;
	struct notifier_block usb_nb;
	/*
	 * Lock order: mode_lock -> cancel_work_sync(probe_work) -> state_lock.
	 * probe_work never acquires mode_lock and never holds state_lock across
	 * sleeps or USB control transfers.
	 */
	struct mutex mode_lock;
	struct mutex state_lock;
	struct work_struct probe_work;
	atomic_t probe_cancel;
	bool probe_allow_retry;
	bool probe_retrying;
	bool resume_wifi;
	enum r36_wifi_mode mode;
	enum r36_onboard_kind onboard;
	enum r36_wifi_error last_error;
	u16 onboard_vid;
	u16 onboard_pid;
	bool wifi_on;
	bool vbus_on;
	bool ever_disabled;
	bool seen_onboard;
	bool hotplug_seen;
	bool persisted_absent;
	ktime_t enabled_at;
	ktime_t disabled_at;
};

struct r36_usb_find {
	struct usb_device *udev;
	bool ready_only;
	bool take_ref;
	bool root_hub;
	bool found;
};

static const char *r36_wifi_mode_name(enum r36_wifi_mode mode)
{
	switch (mode) {
	case R36_WIFI_DISABLED:
		return "disabled";
	case R36_WIFI_HOST:
		return "host";
	case R36_WIFI_DEVICE:
		return "device";
	}
	return "unknown";
}

static const char *r36_wifi_error_name(enum r36_wifi_error err)
{
	switch (err) {
	case R36_ERR_NONE:
		return "none";
	case R36_ERR_NOT_HOST:
		return "not_host";
	case R36_ERR_CABLE_ATTACHED:
		return "cable_attached";
	case R36_ERR_USB_HUB:
		return "usb_hub_conflict";
	case R36_ERR_UNSUPPORTED_DEVICE:
		return "unsupported_onboard_device";
	case R36_ERR_QUIESCE_FAILED:
		return "wifi_quiesce_failed";
	}
	return "unknown";
}

static bool r36_is_otg_bus(struct usb_bus *bus)
{
	struct device *ctrl;

	if (!bus || !bus->controller)
		return false;
	ctrl = bus->controller;
	if (ctrl->of_node && of_property_read_bool(ctrl->of_node, "usb-role-switch"))
		return true;
	if (ctrl->parent && ctrl->parent->of_node &&
	    of_property_read_bool(ctrl->parent->of_node, "usb-role-switch"))
		return true;
	return !strcmp(dev_name(ctrl), "ff300000.usb");
}

static void r36_set_error(struct r36_wifi_power *pwr, enum r36_wifi_error err)
{
	guard(mutex)(&pwr->state_lock);
	pwr->last_error = err;
}

static void r36_record_onboard(struct r36_wifi_power *pwr,
			       enum r36_onboard_kind kind, u16 vid, u16 pid)
{
	guard(mutex)(&pwr->state_lock);
	pwr->onboard = kind;
	pwr->onboard_vid = vid;
	pwr->onboard_pid = pid;
	if (kind != R36_ONBOARD_NONE && kind != R36_ONBOARD_UNKNOWN)
		pwr->persisted_absent = false;
	WRITE_ONCE(pwr->hotplug_seen, false);
}

static struct extcon_dev *r36_get_extcon(struct r36_wifi_power *pwr)
{
	struct extcon_dev *edev;
	struct device_node *np, *phy_np, *u2phy_np;

	{
		guard(mutex)(&pwr->state_lock);
		edev = pwr->edev;
	}
	if (edev)
		return edev;

	/*
	 * Fallback for older DTBs that omit extcon = <&u2phy> on r36-wifi-power:
	 * walk from the OTG controller's phys phandle (otg-port) to its parent
	 * usb2phy node, which registers the Rockchip USB2 PHY extcon device.
	 */
	for_each_node_with_property(np, "usb-role-switch") {
		if (!of_device_is_available(np))
			continue;
		phy_np = of_parse_phandle(np, "phys", 0);
		if (!phy_np)
			continue;
		u2phy_np = of_get_parent(phy_np);
		of_node_put(phy_np);
		if (!u2phy_np)
			continue;
		edev = extcon_find_edev_by_node(u2phy_np);
		of_node_put(u2phy_np);
		if (!IS_ERR(edev)) {
			of_node_put(np);
			guard(mutex)(&pwr->state_lock);
			if (!pwr->edev)
				pwr->edev = edev;
			return pwr->edev;
		}
	}

	return NULL;
}

/*
 * Returns:
 *   1 if external VBUS (computer / powered hub) is detected on OTG
 *   0 if extcon confirms VBUS is absent
 *  -ENODEV if extcon is unavailable
 */
static int r36_extcon_vbus_state(struct r36_wifi_power *pwr)
{
	struct extcon_dev *edev = r36_get_extcon(pwr);

	if (!edev)
		return -ENODEV;

	if (extcon_get_state(edev, EXTCON_USB) > 0 ||
	    extcon_get_state(edev, EXTCON_CHG_USB_SDP) > 0 ||
	    extcon_get_state(edev, EXTCON_CHG_USB_CDP) > 0)
		return 1;

	return 0;
}

/* --- Hardware power rail primitives --- */

static int r36_wifi_regulator_enable(struct r36_wifi_power *pwr)
{
	bool ever_disabled;
	ktime_t disabled_at;
	int ret;

	{
		guard(mutex)(&pwr->state_lock);
		if (pwr->wifi_on)
			return 0;
		ever_disabled = pwr->ever_disabled;
		disabled_at = pwr->disabled_at;
	}

	if (ever_disabled) {
		s64 elapsed = ktime_ms_delta(ktime_get_boottime(), disabled_at);

		if (elapsed >= 0 && elapsed < R36_WIFI_POWER_CYCLE_MS)
			msleep(R36_WIFI_POWER_CYCLE_MS - elapsed);
	}

	guard(mutex)(&pwr->state_lock);
	if (pwr->wifi_on)
		return 0;
	ret = regulator_enable(pwr->wifi);
	if (!ret) {
		WRITE_ONCE(pwr->wifi_on, true);
		pwr->enabled_at = ktime_get_boottime();
	}
	return ret;
}

static int r36_wifi_regulator_disable(struct r36_wifi_power *pwr)
{
	int ret;

	guard(mutex)(&pwr->state_lock);
	if (!pwr->wifi_on)
		return 0;

	ret = regulator_disable(pwr->wifi);
	if (!ret) {
		WRITE_ONCE(pwr->wifi_on, false);
		pwr->ever_disabled = true;
		pwr->disabled_at = ktime_get_boottime();
	}
	return ret;
}

static int r36_wifi_power_cycle(struct r36_wifi_power *pwr)
{
	int ret;

	ret = r36_wifi_regulator_disable(pwr);
	if (ret)
		return ret;
	return r36_wifi_regulator_enable(pwr);
}

static int r36_vbus_enable(struct r36_wifi_power *pwr)
{
	int ret;

	guard(mutex)(&pwr->state_lock);
	if (pwr->vbus_on)
		return 0;

	ret = regulator_enable(pwr->vbus);
	if (!ret)
		WRITE_ONCE(pwr->vbus_on, true);
	return ret;
}

static int r36_vbus_disable(struct r36_wifi_power *pwr)
{
	int ret;

	guard(mutex)(&pwr->state_lock);
	if (!pwr->vbus_on)
		return 0;

	ret = regulator_disable(pwr->vbus);
	if (!ret)
		WRITE_ONCE(pwr->vbus_on, false);
	return ret;
}

/* --- USB OTG topology & control transfer helpers --- */

static bool r36_otg_in_host_mode(void)
{
	struct device_node *np;
	struct usb_role_switch *sw;
	enum usb_role role;

	for_each_node_with_property(np, "usb-role-switch") {
		if (!of_device_is_available(np))
			continue;
		sw = usb_role_switch_find_by_fwnode(of_fwnode_handle(np));
		if (!sw)
			continue;
		role = usb_role_switch_get_role(sw);
		usb_role_switch_put(sw);
		of_node_put(np);
		return role == USB_ROLE_HOST;
	}
	return false;
}

static int r36_match_usb_dev(struct usb_device *udev, void *data)
{
	struct r36_usb_find *find = data;

	if (!r36_is_otg_bus(udev->bus))
		return 0;

	if (find->root_hub) {
		if (udev->parent)
			return 0;
		if (find->take_ref)
			find->udev = usb_get_dev(udev);
		find->found = true;
		return 1;
	}

	/* Match any direct child of the OTG root hub (port 1). */
	if (!udev->parent || udev->parent->parent)
		return 0;
	if (udev->state == USB_STATE_NOTATTACHED)
		return 0;
	if (find->ready_only &&
	    udev->state != USB_STATE_CONFIGURED &&
	    udev->state != USB_STATE_SUSPENDED)
		return 0;

	if (find->take_ref)
		find->udev = usb_get_dev(udev);
	find->found = true;
	return 1;
}

static struct usb_device *r36_find_otg_root_hub(void)
{
	struct r36_usb_find find = {
		.root_hub = true,
		.take_ref = true,
	};

	usb_for_each_dev(&find, r36_match_usb_dev);
	return find.udev;
}

static struct usb_device *r36_find_otg_child(bool ready_only)
{
	struct r36_usb_find find = {
		.ready_only = ready_only,
		.take_ref = true,
	};

	usb_for_each_dev(&find, r36_match_usb_dev);
	return find.udev;
}

static bool r36_otg_child_present(void)
{
	struct r36_usb_find find = {
		.ready_only = false,
		.take_ref = false,
	};

	usb_for_each_dev(&find, r36_match_usb_dev);
	return find.found;
}

/*
 * Perform a single USB control transfer while holding usb_lock_device() and
 * waking any autosuspended device/root hub via runtime PM so idle ports do
 * not fail with -EHOSTUNREACH (-113).
 */
static int r36_usb_ctrl_xfer(struct usb_device *udev, bool dir_in,
			     u8 req, u8 req_type, u16 value, u16 index,
			     void *buf, u16 size)
{
	unsigned int pipe = dir_in ? usb_rcvctrlpipe(udev, 0) :
				     usb_sndctrlpipe(udev, 0);
	int pm_ret, ret;

	usb_lock_device(udev);
	if (udev->state == USB_STATE_NOTATTACHED) {
		usb_unlock_device(udev);
		return -ENODEV;
	}
	pm_ret = pm_runtime_resume_and_get(&udev->dev);
	if (pm_ret < 0) {
		usb_unlock_device(udev);
		return pm_ret;
	}

	ret = usb_control_msg(udev, pipe, req, req_type, value, index,
			      buf, size, R36_WIFI_CTRL_TIMEOUT_MS);
	usb_mark_last_busy(udev);
	pm_runtime_put_sync_autosuspend(&udev->dev);
	usb_unlock_device(udev);
	return ret;
}

/*
 * Check whether the OTG root hub Port 1 shows neither a connected device nor a
 * pending connection change.
 *
 * Returns:
 *   1 if Port 1 is genuinely idle
 *   0 if Port 1 reports a connection or pending connection change
 *  <0 if the root hub could not be queried
 */
static int r36_otg_port1_idle(struct r36_wifi_power *pwr)
{
	struct usb_device *rhdev = r36_find_otg_root_hub();
	__le16 *port_status;
	u16 status = 0, change = 0;
	int ret, idle;

	BUILD_BUG_ON(R36_USB_PORT_STAT_CONNECTION != USB_PORT_STAT_CONNECTION);
	BUILD_BUG_ON(R36_USB_PORT_STAT_C_CONNECTION != USB_PORT_STAT_C_CONNECTION);

	if (!rhdev)
		return -ENODEV;

	port_status = kmalloc(R36_USB2_PORT_STATUS_LEN, GFP_KERNEL);
	if (!port_status) {
		usb_put_dev(rhdev);
		return -ENOMEM;
	}

	ret = r36_usb_ctrl_xfer(rhdev, true, USB_REQ_GET_STATUS,
				USB_DIR_IN | USB_RT_PORT, 0, 1,
				port_status, R36_USB2_PORT_STATUS_LEN);
	usb_put_dev(rhdev);

	if (ret >= R36_USB2_PORT_STATUS_LEN) {
		status = le16_to_cpu(port_status[0]);
		change = le16_to_cpu(port_status[1]);
	}
	kfree(port_status);

	idle = r36_port_status_is_idle(ret, status, change);
	if (idle < 0)
		dev_warn(pwr->dev, "failed to read OTG root hub port 1 status (%d)\n", ret);
	return idle;
}

static bool r36_is_usb_hub(struct usb_device *udev)
{
	struct usb_host_config *cfg;
	bool is_hub = false;
	int i;

	usb_lock_device(udev);
	if (udev->descriptor.bDeviceClass == USB_CLASS_HUB) {
		is_hub = true;
		goto out;
	}
	cfg = udev->actconfig;
	if (!cfg)
		goto out;
	for (i = 0; i < cfg->desc.bNumInterfaces; i++) {
		struct usb_interface *intf = cfg->interface[i];

		if (intf && intf->cur_altsetting &&
		    intf->cur_altsetting->desc.bInterfaceClass == USB_CLASS_HUB) {
			is_hub = true;
			break;
		}
	}
out:
	usb_unlock_device(udev);
	return is_hub;
}

/*
 * Filter out hubs, Realtek Ethernet NICs (which also use vendor req 0x05),
 * ZeroCD mass storage, and non-Wi-Fi standard classes before issuing even a
 * read-only Realtek vendor register read. Works both before and after udev
 * loads rtl8xxxu.ko (e.g. cold boot into persisted device mode).
 */
static bool r36_is_realtek_wifi_candidate(struct usb_device *udev)
{
	u16 vid = le16_to_cpu(udev->descriptor.idVendor);
	u16 pid = le16_to_cpu(udev->descriptor.idProduct);
	struct usb_host_config *cfg;
	bool has_wifi_driver = false;
	bool has_non_wifi_driver = false;
	bool has_vendor_if = false;
	bool has_non_wifi_class = false;
	int i;

	if (vid != REALTEK_VID || r36_realtek_pid_excluded(pid))
		return false;

	usb_lock_device(udev);
	if (udev->state == USB_STATE_NOTATTACHED ||
	    udev->descriptor.bDeviceClass == USB_CLASS_HUB) {
		usb_unlock_device(udev);
		return false;
	}
	cfg = udev->actconfig;
	if (!cfg) {
		usb_unlock_device(udev);
		return false;
	}
	for (i = 0; i < cfg->desc.bNumInterfaces; i++) {
		struct usb_interface *intf = cfg->interface[i];
		const char *drv;
		u8 cls;

		if (!intf)
			continue;
		drv = intf->dev.driver ? intf->dev.driver->name : NULL;
		if (drv) {
			if (r36_is_realtek_wifi_driver(drv))
				has_wifi_driver = true;
			else if (r36_is_known_non_wifi_driver(drv))
				has_non_wifi_driver = true;
		}
		if (!intf->cur_altsetting)
			continue;
		cls = intf->cur_altsetting->desc.bInterfaceClass;
		if (cls == USB_CLASS_VENDOR_SPEC) {
			has_vendor_if = true;
		} else if (cls == USB_CLASS_HUB ||
			   cls == USB_CLASS_MASS_STORAGE ||
			   cls == USB_CLASS_HID ||
			   cls == USB_CLASS_AUDIO ||
			   cls == USB_CLASS_COMM ||
			   cls == USB_CLASS_CDC_DATA) {
			has_non_wifi_class = true;
		}
	}
	usb_unlock_device(udev);

	return r36_realtek_candidate_decide(has_wifi_driver, has_non_wifi_driver,
					    has_vendor_if, has_non_wifi_class);
}

/*
 * Side-effect-free read-only probe of Realtek REG_SYS_FUNC (0x0002) to confirm
 * that the chip responds to vendor request 0x05 and currently has both
 * SYS_FUNC_USBD and SYS_FUNC_USBA enabled (rejecting 0xff bus/unmapped reads).
 */
static int r36_probe_rtl_sys_func(struct r36_wifi_power *pwr,
				  struct usb_device *udev, u8 *out_val)
{
	u8 *val;
	int ret;

	val = kmalloc(1, GFP_KERNEL);
	if (!val)
		return -ENOMEM;

	ret = r36_usb_ctrl_xfer(udev, true, RTL_USB_CMD_REQ, RTL_USB_READ,
				RTL_REG_SYS_FUNC, 0, val, 1);
	if (ret != 1) {
		dev_dbg(pwr->dev, "Realtek REG_SYS_FUNC probe failed (%d)\n", ret);
		kfree(val);
		return ret == -ENODEV ? -ENODEV : -EOPNOTSUPP;
	}

	if (!r36_rtl_sys_func_supported(*val)) {
		dev_dbg(pwr->dev, "Realtek REG_SYS_FUNC unexpected value 0x%02x\n", *val);
		kfree(val);
		return -EOPNOTSUPP;
	}

	if (out_val)
		*out_val = *val;
	kfree(val);
	return 0;
}

static enum r36_onboard_kind r36_classify_otg_child(struct r36_wifi_power *pwr,
						    struct usb_device *udev,
						    u16 *out_vid, u16 *out_pid)
{
	u16 vid = le16_to_cpu(udev->descriptor.idVendor);
	u16 pid = le16_to_cpu(udev->descriptor.idProduct);
	u8 sys_func = 0;
	int ret;

	if (out_vid)
		*out_vid = vid;
	if (out_pid)
		*out_pid = pid;

	if (r36_is_usb_hub(udev))
		return R36_ONBOARD_HUB;

	if (r36_is_realtek_wifi_candidate(udev)) {
		ret = r36_probe_rtl_sys_func(pwr, udev, &sys_func);
		if (ret == 0)
			return R36_ONBOARD_RTL_SOFTDISCON;
		if (ret == -ENODEV)
			return R36_ONBOARD_UNKNOWN;
	}

	return R36_ONBOARD_UNSUPPORTED;
}

static int r36_usb_notify(struct notifier_block *nb, unsigned long action, void *data)
{
	struct r36_wifi_power *pwr = container_of(nb, struct r36_wifi_power, usb_nb);
	struct usb_device *udev = data;

	/*
	 * Mark the bus dirty so a cached R36_ONBOARD_NONE is re-verified live,
	 * but do not permanently latch seen_onboard here: an externally powered
	 * hub attached while Disabled (VBUS=1) must not poison Device mode
	 * after it is unplugged.
	 */
	if (action == USB_DEVICE_ADD && udev && udev->parent && !udev->parent->parent &&
	    r36_is_otg_bus(udev->bus) &&
	    READ_ONCE(pwr->mode) == R36_WIFI_DISABLED &&
	    READ_ONCE(pwr->wifi_on) && !READ_ONCE(pwr->vbus_on))
		WRITE_ONCE(pwr->hotplug_seen, true);

	return NOTIFY_OK;
}

static int r36_send_quiesce(struct r36_wifi_power *pwr, struct usb_device *udev,
			    bool also_clear_upll, bool *wrote_reg)
{
	u8 *val;
	u8 orig, target;
	int pm_ret, ret;

	if (wrote_reg)
		*wrote_reg = false;

	val = kmalloc(1, GFP_KERNEL);
	if (!val)
		return -ENOMEM;

	usb_lock_device(udev);
	if (udev->state == USB_STATE_NOTATTACHED) {
		usb_unlock_device(udev);
		kfree(val);
		return 0;
	}
	pm_ret = pm_runtime_resume_and_get(&udev->dev);
	if (pm_ret < 0) {
		usb_unlock_device(udev);
		kfree(val);
		return pm_ret;
	}

	ret = usb_control_msg(udev, usb_rcvctrlpipe(udev, 0),
			      RTL_USB_CMD_REQ, RTL_USB_READ,
			      RTL_REG_SYS_FUNC, 0, val, 1,
			      R36_WIFI_CTRL_TIMEOUT_MS);
	if (ret != 1) {
		ret = ret < 0 ? ret : -EIO;
		goto out_unlock;
	}

	orig = *val;
	if (orig == 0xff || (!also_clear_upll && !r36_rtl_sys_func_supported(orig))) {
		ret = -EOPNOTSUPP;
		goto out_unlock;
	}

	target = r36_rtl_sys_func_quiesce_val(orig, also_clear_upll);
	*val = target;
	if (wrote_reg)
		*wrote_reg = true;

	ret = usb_control_msg(udev, usb_sndctrlpipe(udev, 0),
			      RTL_USB_CMD_REQ, RTL_USB_WRITE,
			      RTL_REG_SYS_FUNC, 0, val, 1,
			      R36_WIFI_CTRL_TIMEOUT_MS);
	/*
	 * Clearing SYS_FUNC_USBD|SYS_FUNC_USBA drops the chip's D+ pull-up
	 * immediately, so the status stage commonly fails with a disconnect or
	 * bus error. Actual disconnect is verified afterwards by polling the
	 * USB bus.
	 */
	if (ret < 0 && ret != -ECONNRESET && ret != -EPROTO &&
	    ret != -ESHUTDOWN && ret != -ENOENT && ret != -EPIPE &&
	    ret != -ENODEV && ret != -EILSEQ && ret != -ETIMEDOUT)
		dev_warn(pwr->dev,
			 "Realtek quiesce transfer (0x%02x -> 0x%02x) returned %d\n",
			 orig, target, ret);
	ret = 0;

out_unlock:
	usb_mark_last_busy(udev);
	pm_runtime_put_sync_autosuspend(&udev->dev);
	usb_unlock_device(udev);
	kfree(val);
	return ret;
}

/* --- Asynchronous background OTG probe --- */

static bool r36_probe_sleep_ms(struct r36_wifi_power *pwr, unsigned int ms)
{
	unsigned int remaining = ms;

	while (remaining > 0) {
		unsigned int step = min(remaining, (unsigned int)R36_WIFI_POLL_STEP_MS);

		if (atomic_read(&pwr->probe_cancel))
			return false;
		msleep(step);
		remaining -= step;
	}
	return !atomic_read(&pwr->probe_cancel);
}

static struct usb_device *r36_probe_wait_for_child(struct r36_wifi_power *pwr,
						   ktime_t deadline)
{
	for (;;) {
		struct usb_device *udev;

		if (atomic_read(&pwr->probe_cancel) || !r36_otg_in_host_mode())
			return NULL;

		udev = r36_find_otg_child(true);
		if (udev)
			return udev;

		if (!ktime_before(ktime_get_boottime(), deadline))
			return NULL;

		if (!r36_probe_sleep_ms(pwr, R36_WIFI_POLL_STEP_MS))
			return NULL;
	}
}

static void r36_wifi_probe_work(struct work_struct *work)
{
	struct r36_wifi_power *pwr = container_of(work, struct r36_wifi_power, probe_work);
	struct usb_device *udev;
	ktime_t enabled_at, deadline;
	bool allow_retry;
	int vbus_state, port_idle;
	bool any_child;
	u16 vid = 0, pid = 0;
	enum r36_onboard_kind kind;

	{
		guard(mutex)(&pwr->state_lock);
		if (pwr->mode != R36_WIFI_DISABLED || !pwr->wifi_on)
			return;
		enabled_at = pwr->enabled_at;
		allow_retry = pwr->probe_allow_retry;
	}

	deadline = ktime_add_ms(enabled_at, R36_WIFI_ENUM_TIMEOUT_MS);
	udev = r36_probe_wait_for_child(pwr, deadline);

	if (!udev && allow_retry && !atomic_read(&pwr->probe_cancel) &&
	    r36_otg_in_host_mode() && !r36_otg_child_present()) {
		vbus_state = r36_extcon_vbus_state(pwr);
		if (vbus_state <= 0) {
			int ret;

			dev_info(pwr->dev,
				 "no OTG onboard device after initial LDO9 enable; power-cycling once to retry\n");
			{
				guard(mutex)(&pwr->state_lock);
				pwr->probe_retrying = true;
			}
			ret = r36_wifi_regulator_disable(pwr);
			if (!ret && r36_probe_sleep_ms(pwr, R36_WIFI_POWER_CYCLE_MS)) {
				ret = r36_wifi_regulator_enable(pwr);
				if (!ret) {
					{
						guard(mutex)(&pwr->state_lock);
						pwr->probe_retrying = false;
						enabled_at = pwr->enabled_at;
					}
					deadline = ktime_add_ms(enabled_at,
								R36_WIFI_ENUM_TIMEOUT_MS);
					udev = r36_probe_wait_for_child(pwr, deadline);
				} else {
					dev_warn(pwr->dev,
						 "failed to re-enable LDO9 after retry (%d)\n",
						 ret);
					return;
				}
			} else if (ret) {
				{
					guard(mutex)(&pwr->state_lock);
					pwr->probe_retrying = false;
				}
				dev_warn(pwr->dev,
					 "failed to disable LDO9 for retry (%d)\n", ret);
			}
		}
	}

	if (atomic_read(&pwr->probe_cancel)) {
		if (udev)
			usb_put_dev(udev);
		return;
	}

	if (udev) {
		vbus_state = r36_extcon_vbus_state(pwr);
		kind = r36_classify_otg_child(pwr, udev, &vid, &pid);
		usb_put_dev(udev);
		if (kind != R36_ONBOARD_UNKNOWN && !atomic_read(&pwr->probe_cancel) &&
		    r36_should_latch_onboard(kind, vbus_state)) {
			WRITE_ONCE(pwr->seen_onboard, true);
			r36_record_onboard(pwr, kind, vid, pid);
			dev_info(pwr->dev,
				 "detected OTG onboard device %04x:%04x (kind=%d)\n",
				 vid, pid, kind);
		}
		return;
	}

	if (!r36_otg_in_host_mode())
		return;

	any_child = r36_otg_child_present();
	vbus_state = r36_extcon_vbus_state(pwr);
	if (any_child && vbus_state == 0)
		WRITE_ONCE(pwr->seen_onboard, true);
	port_idle = r36_otg_port1_idle(pwr);

	if (vbus_state == 0 && port_idle == 1 && !any_child &&
	    !READ_ONCE(pwr->seen_onboard) && !atomic_read(&pwr->probe_cancel)) {
		r36_record_onboard(pwr, R36_ONBOARD_NONE, 0, 0);
		dev_info(pwr->dev,
			 "no onboard USB device on OTG bus (VBUS=0, port1 idle)\n");
	}
}

static void r36_cancel_probe_work(struct r36_wifi_power *pwr)
{
	atomic_set(&pwr->probe_cancel, 1);
	cancel_work_sync(&pwr->probe_work);
}

static void r36_schedule_probe_work(struct r36_wifi_power *pwr, bool allow_retry)
{
	{
		guard(mutex)(&pwr->state_lock);
		pwr->probe_allow_retry = allow_retry;
	}
	if (r36_otg_in_host_mode()) {
		atomic_set(&pwr->probe_cancel, 0);
		schedule_work(&pwr->probe_work);
	}
}

/* --- Mode state machine --- */

/*
 * After dropping external 5 V VBUS (leaving Host mode), wait briefly for
 * external bus-powered peripherals to disconnect before enabling LDO9 or
 * probing the OTG bus so a discharging external device is never misclassified
 * as onboard hardware.
 */
static void r36_wait_for_host_drop(void)
{
	ktime_t drop_deadline = ktime_add_ms(ktime_get_boottime(),
					     R36_WIFI_HOST_DROP_TIMEOUT_MS);

	while (r36_otg_child_present() &&
	       ktime_before(ktime_get_boottime(), drop_deadline))
		msleep(R36_WIFI_POLL_STEP_MS);
}

static int r36_wifi_quiesce(struct r36_wifi_power *pwr)
{
	enum r36_wifi_mode prev_mode;
	enum r36_onboard_kind cached_kind, kind;
	bool was_wifi_on, was_vbus_on, persisted_absent;
	bool quiesce_attempted = false;
	struct usb_device *udev = NULL;
	ktime_t entry_time = ktime_get_boottime();
	ktime_t enabled_at, deadline, vbus_deadline;
	u16 vid = 0, pid = 0;
	int ret, attempt;

	{
		guard(mutex)(&pwr->state_lock);
		prev_mode = pwr->mode;
		was_wifi_on = pwr->wifi_on;
		was_vbus_on = pwr->vbus_on;
		cached_kind = pwr->onboard;
		persisted_absent = pwr->persisted_absent;
		pwr->probe_retrying = false;
		pwr->resume_wifi = false;
	}

	/* Always cut external 5 V VBUS before probing/quiescing for device mode. */
	ret = r36_vbus_disable(pwr);
	if (ret)
		return ret;

	if (prev_mode == R36_WIFI_DEVICE) {
		r36_set_error(pwr, R36_ERR_NONE);
		return 0;
	}

	if (was_vbus_on && !was_wifi_on)
		r36_wait_for_host_drop();

	/*
	 * Fast path: if we already proved under VBUS=0 that no onboard USB
	 * device sits on OTG (and nothing subsequently hot-enumerated while
	 * LDO9 was on), allow USB Device mode immediately even if the user
	 * already plugged in the computer cable.
	 */
	if (cached_kind == R36_ONBOARD_NONE &&
	    !READ_ONCE(pwr->seen_onboard) &&
	    !READ_ONCE(pwr->hotplug_seen) &&
	    !r36_otg_child_present()) {
		ret = r36_wifi_regulator_disable(pwr);
		if (ret) {
			guard(mutex)(&pwr->state_lock);
			WRITE_ONCE(pwr->mode, R36_WIFI_DISABLED);
			return ret;
		}
		{
			guard(mutex)(&pwr->state_lock);
			WRITE_ONCE(pwr->mode, R36_WIFI_DEVICE);
			pwr->last_error = R36_ERR_NONE;
		}
		dev_info(pwr->dev,
			 "no shared-OTG onboard USB device (cached): entered USB device mode\n");
		return 0;
	}

	/*
	 * Any onboard USB device wired onto usb20_otg can only enumerate and
	 * be inspected/soft-disconnected while the OTG controller is in host mode.
	 */
	if (!r36_otg_in_host_mode()) {
		dev_warn(pwr->dev,
			 "cannot inspect OTG bus for device mode while OTG controller is not in host mode\n");
		r36_set_error(pwr, R36_ERR_NOT_HOST);
		return -EAGAIN;
	}

	ret = r36_wifi_regulator_enable(pwr);
	if (ret)
		return ret;

	{
		guard(mutex)(&pwr->state_lock);
		enabled_at = pwr->enabled_at;
	}

	deadline = ktime_add_ms(enabled_at, R36_WIFI_ENUM_TIMEOUT_MS);
	if (was_wifi_on) {
		ktime_t min_deadline = ktime_add_ms(ktime_get_boottime(),
						    R36_WIFI_RECHECK_TIMEOUT_MS);

		if (ktime_after(min_deadline, deadline))
			deadline = min_deadline;
	}
	/*
	 * Rockchip usb2phy polls falling VBUS (unplug) on a 2 s cadence; if
	 * extcon still reports VBUS=1 after a recent unplug, allow up to
	 * R36_WIFI_VBUS_SETTLE_MS for extcon to refresh before refusing.
	 */
	vbus_deadline = ktime_add_ms(entry_time, R36_WIFI_VBUS_SETTLE_MS);

	for (;;) {
		udev = r36_find_otg_child(true);
		if (udev)
			break;
		if (!ktime_before(ktime_get_boottime(), deadline)) {
			if (!persisted_absent && r36_extcon_vbus_state(pwr) > 0 &&
			    ktime_before(ktime_get_boottime(), vbus_deadline)) {
				msleep(R36_WIFI_POLL_STEP_MS);
				continue;
			}
			break;
		}
		msleep(R36_WIFI_POLL_STEP_MS);
	}

	if (!udev) {
		bool still_host = r36_otg_in_host_mode();
		bool any_child = r36_otg_child_present();
		int vbus_state, port_idle;

		if (!still_host) {
			r36_set_error(pwr, R36_ERR_NOT_HOST);
			ret = -EAGAIN;
			goto err_restore;
		}

		vbus_state = r36_extcon_vbus_state(pwr);
		if (any_child && vbus_state == 0)
			WRITE_ONCE(pwr->seen_onboard, true);
		port_idle = r36_otg_port1_idle(pwr);

		/*
		 * With OTG root hub Port 1 idle and no child present, allow
		 * Device mode when VBUS=0 (proving no onboard OTG device) or
		 * when restoring a previously verified Wi-Fi-less board across
		 * a cable-attached reboot (persisted_absent=1).
		 */
		switch (r36_no_child_decision(vbus_state, port_idle, any_child,
					      READ_ONCE(pwr->seen_onboard),
					      persisted_absent)) {
		case R36_ERR_NONE:
			if (vbus_state == 0)
				r36_record_onboard(pwr, R36_ONBOARD_NONE, 0, 0);
			else
				WRITE_ONCE(pwr->hotplug_seen, false);
			ret = r36_wifi_regulator_disable(pwr);
			if (ret) {
				guard(mutex)(&pwr->state_lock);
				WRITE_ONCE(pwr->mode, R36_WIFI_DISABLED);
				return ret;
			}
			{
				guard(mutex)(&pwr->state_lock);
				WRITE_ONCE(pwr->mode, R36_WIFI_DEVICE);
				pwr->last_error = R36_ERR_NONE;
			}
			dev_info(pwr->dev,
				 "no shared-OTG onboard USB device (vbus=%d port1_idle=%d persisted_absent=%d): entered USB device mode\n",
				 vbus_state, port_idle, persisted_absent);
			return 0;
		case R36_ERR_CABLE_ATTACHED:
			dev_warn(pwr->dev,
				 "refusing USB device mode: external cable/bus activity detected (vbus=%d port1_idle=%d seen=%d any_child=%d persisted_absent=%d)\n",
				 vbus_state, port_idle, READ_ONCE(pwr->seen_onboard),
				 any_child, persisted_absent);
			r36_set_error(pwr, R36_ERR_CABLE_ATTACHED);
			ret = -EBUSY;
			goto err_restore;
		default:
			dev_warn(pwr->dev,
				 "refusing USB device mode: OTG bus not ready for quiesce (vbus=%d port1_idle=%d seen=%d any_child=%d persisted_absent=%d)\n",
				 vbus_state, port_idle, READ_ONCE(pwr->seen_onboard),
				 any_child, persisted_absent);
			r36_set_error(pwr, R36_ERR_QUIESCE_FAILED);
			ret = -ETIMEDOUT;
			goto err_restore;
		}
	}

	kind = r36_classify_otg_child(pwr, udev, &vid, &pid);
	if (kind == R36_ONBOARD_UNKNOWN) {
		usb_put_dev(udev);
		r36_set_error(pwr, R36_ERR_QUIESCE_FAILED);
		ret = -EAGAIN;
		goto err_restore;
	}

	{
		int vbus_state = r36_extcon_vbus_state(pwr);

		if (kind != R36_ONBOARD_RTL_SOFTDISCON) {
			enum r36_wifi_error err = r36_non_rtl_child_decision(kind, vbus_state);

			usb_put_dev(udev);
			if (err == R36_ERR_CABLE_ATTACHED) {
				dev_warn(pwr->dev,
					 "refusing USB device mode: external powered USB device %04x:%04x attached (VBUS=1)\n",
					 vid, pid);
				r36_set_error(pwr, R36_ERR_CABLE_ATTACHED);
				ret = -EBUSY;
				goto err_restore;
			}
			if (r36_should_latch_onboard(kind, vbus_state)) {
				WRITE_ONCE(pwr->seen_onboard, true);
				r36_record_onboard(pwr, kind, vid, pid);
			}
			if (err == R36_ERR_USB_HUB) {
				dev_warn(pwr->dev,
					 "refusing USB device mode: onboard USB hub %04x:%04x occupies OTG bus\n",
					 vid, pid);
			} else {
				dev_warn(pwr->dev,
					 "refusing USB device mode: onboard USB device %04x:%04x on OTG bus does not support soft-disconnect\n",
					 vid, pid);
			}
			r36_set_error(pwr, err);
			ret = -EOPNOTSUPP;
			goto err_restore;
		}

		if (r36_should_latch_onboard(kind, vbus_state)) {
			WRITE_ONCE(pwr->seen_onboard, true);
			r36_record_onboard(pwr, kind, vid, pid);
		}
	}

	for (attempt = 0; attempt < 2; attempt++) {
		ktime_t disc_deadline;
		bool wrote_reg = false;

		if (attempt > 0) {
			udev = r36_find_otg_child(true);
			if (!udev) {
				disc_deadline = ktime_add_ms(ktime_get_boottime(),
							     R36_WIFI_DISCONNECT_TIMEOUT_MS);
				while (r36_otg_child_present() &&
				       ktime_before(ktime_get_boottime(), disc_deadline))
					msleep(R36_WIFI_POLL_STEP_MS);
				break;
			}
		}

		ret = r36_send_quiesce(pwr, udev, attempt > 0, &wrote_reg);
		if (wrote_reg)
			quiesce_attempted = true;
		usb_put_dev(udev);
		udev = NULL;
		if (ret == -EOPNOTSUPP) {
			if (r36_should_latch_onboard(R36_ONBOARD_UNSUPPORTED,
						     r36_extcon_vbus_state(pwr)))
				r36_record_onboard(pwr, R36_ONBOARD_UNSUPPORTED, vid, pid);
			r36_set_error(pwr, R36_ERR_UNSUPPORTED_DEVICE);
			goto err_restore;
		}
		if (ret) {
			r36_set_error(pwr, R36_ERR_QUIESCE_FAILED);
			goto err_restore;
		}

		disc_deadline = ktime_add_ms(ktime_get_boottime(),
					     R36_WIFI_DISCONNECT_TIMEOUT_MS);
		while (r36_otg_child_present() &&
		       ktime_before(ktime_get_boottime(), disc_deadline))
			msleep(R36_WIFI_POLL_STEP_MS);

		if (!r36_otg_child_present())
			break;
	}

	if (r36_otg_child_present()) {
		dev_warn(pwr->dev,
			 "onboard Realtek %04x:%04x did not disconnect after soft-disconnect\n",
			 vid, pid);
		r36_set_error(pwr, R36_ERR_QUIESCE_FAILED);
		ret = -EIO;
		goto err_restore;
	}

	msleep(R36_WIFI_POLL_STEP_MS);
	{
		guard(mutex)(&pwr->state_lock);
		WRITE_ONCE(pwr->mode, R36_WIFI_DEVICE);
		pwr->last_error = R36_ERR_NONE;
	}
	dev_info(pwr->dev, "quiesced onboard Realtek %04x:%04x for USB device mode\n",
		 vid, pid);
	return 0;

err_restore:
	/*
	 * Return cleanly to DISABLED with VBUS off. If we already wrote
	 * REG_SYS_FUNC to soft-disconnect an onboard Realtek chip, power-cycle
	 * LDO9 so the chip cold-resets and re-enumerates instead of remaining
	 * stuck in soft-disconnected limbo.
	 */
	if (r36_quiesce_fail_needs_power_cycle(quiesce_attempted,
					       READ_ONCE(pwr->wifi_on))) {
		int cyc_ret;

		dev_info(pwr->dev,
			 "power-cycling LDO9 to recover onboard Wi-Fi after failed quiesce\n");
		cyc_ret = r36_wifi_power_cycle(pwr);
		if (cyc_ret)
			dev_warn(pwr->dev,
				 "failed to power-cycle LDO9 after quiesce failure (%d)\n",
				 cyc_ret);
	}
	{
		guard(mutex)(&pwr->state_lock);
		WRITE_ONCE(pwr->mode, R36_WIFI_DISABLED);
		pwr->probe_retrying = false;
		pwr->resume_wifi = false;
	}
	if (quiesce_attempted && READ_ONCE(pwr->wifi_on))
		r36_schedule_probe_work(pwr, true);
	return ret;
}

static int r36_wifi_set_mode(struct r36_wifi_power *pwr, enum r36_wifi_mode target)
{
	int ret;

	switch (target) {
	case R36_WIFI_DISABLED: {
		enum r36_wifi_mode prev_mode;
		enum r36_onboard_kind cached_kind;
		bool was_wifi_on, was_vbus_on, ever_disabled;
		bool cold_cycled = false;

		{
			guard(mutex)(&pwr->state_lock);
			prev_mode = pwr->mode;
			cached_kind = pwr->onboard;
			was_wifi_on = pwr->wifi_on;
			was_vbus_on = pwr->vbus_on;
			ever_disabled = pwr->ever_disabled;
			pwr->last_error = R36_ERR_NONE;
			pwr->probe_retrying = false;
			pwr->resume_wifi = false;
		}

		ret = r36_vbus_disable(pwr);
		if (ret)
			return ret;

		if (was_vbus_on && !was_wifi_on)
			r36_wait_for_host_drop();

		if (prev_mode == R36_WIFI_DISABLED && was_wifi_on) {
			/*
			 * If an onboard device is already enumerated, classify
			 * it if still unknown and keep LDO9 undisturbed. If
			 * this board was already proven Wi-Fi-less (no late
			 * hotplug), leave LDO9 untouched as well. Otherwise,
			 * power-cycle LDO9 so re-selecting Disabled recovers
			 * onboard Wi-Fi after a prior cable collision.
			 */
			struct usb_device *udev = r36_find_otg_child(true);

			if (udev) {
				if (cached_kind == R36_ONBOARD_UNKNOWN ||
				    cached_kind == R36_ONBOARD_NONE ||
				    READ_ONCE(pwr->hotplug_seen)) {
					u16 vid = 0, pid = 0;
					int vbus_state = r36_extcon_vbus_state(pwr);
					enum r36_onboard_kind kind =
						r36_classify_otg_child(pwr, udev, &vid, &pid);
					if (kind != R36_ONBOARD_UNKNOWN &&
					    r36_should_latch_onboard(kind, vbus_state)) {
						WRITE_ONCE(pwr->seen_onboard, true);
						r36_record_onboard(pwr, kind, vid, pid);
					}
				}
				usb_put_dev(udev);
				return 0;
			}
			if (cached_kind == R36_ONBOARD_NONE &&
			    !READ_ONCE(pwr->seen_onboard) &&
			    !READ_ONCE(pwr->hotplug_seen) &&
			    !r36_otg_child_present())
				return 0;

			ret = r36_wifi_regulator_disable(pwr);
			if (ret)
				return ret;
		}

		/*
		 * A soft-disconnected Realtek chip only leaves quiesced state
		 * after a power cycle; drop LDO9 first so enable enforces the
		 * minimum 300 ms discharge off-time.
		 */
		if (prev_mode == R36_WIFI_DEVICE && was_wifi_on) {
			ret = r36_wifi_regulator_disable(pwr);
			if (ret)
				return ret;
		}

		/*
		 * If the bootloader or PMIC left LDO9 physically enabled before
		 * our very first enable and nothing is enumerated on OTG yet,
		 * balance-enable and drop it so first boot gets a clean 300 ms
		 * discharge reset.
		 */
		if (!was_wifi_on && !ever_disabled &&
		    r36_otg_in_host_mode() && !r36_otg_child_present() &&
		    regulator_is_enabled(pwr->wifi) > 0) {
			dev_info(pwr->dev,
				 "vcc_wifi (LDO9) already enabled before first enable without OTG device; power-cycling\n");
			{
				guard(mutex)(&pwr->state_lock);
				ret = regulator_enable(pwr->wifi);
				if (ret)
					return ret;
				WRITE_ONCE(pwr->wifi_on, true);
				WRITE_ONCE(pwr->mode, R36_WIFI_DISABLED);
			}
			ret = r36_wifi_regulator_disable(pwr);
			if (ret)
				return ret;
			cold_cycled = true;
		}

		ret = r36_wifi_regulator_enable(pwr);
		if (ret)
			return ret;
		{
			guard(mutex)(&pwr->state_lock);
			WRITE_ONCE(pwr->mode, R36_WIFI_DISABLED);
		}

		/*
		 * Probe/classify the OTG bus (and perform one cold-boot LDO9
		 * power-cycle retry if needed) asynchronously so boot never
		 * stalls on Wi-Fi-less boards while V30 cold-boot Wi-Fi stays
		 * reliable.
		 */
		r36_schedule_probe_work(pwr, !was_wifi_on && !cold_cycled &&
					     cached_kind != R36_ONBOARD_NONE);
		return 0;
	}

	case R36_WIFI_HOST: {
		enum r36_wifi_mode prev_mode;

		{
			guard(mutex)(&pwr->state_lock);
			prev_mode = pwr->mode;
			pwr->last_error = R36_ERR_NONE;
			pwr->probe_retrying = false;
			pwr->resume_wifi = false;
		}
		if (prev_mode == R36_WIFI_DISABLED &&
		    r36_otg_child_present() &&
		    r36_extcon_vbus_state(pwr) == 0)
			WRITE_ONCE(pwr->seen_onboard, true);

		ret = r36_wifi_regulator_disable(pwr);
		if (ret)
			return ret;
		ret = r36_vbus_enable(pwr);
		if (ret)
			return ret;
		{
			guard(mutex)(&pwr->state_lock);
			WRITE_ONCE(pwr->mode, R36_WIFI_HOST);
		}
		return 0;
	}

	case R36_WIFI_DEVICE:
		return r36_wifi_quiesce(pwr);
	}
	return -EINVAL;
}

/* --- Sysfs interface --- */

static ssize_t mode_show(struct device *dev, struct device_attribute *attr, char *buf)
{
	struct r36_wifi_power *pwr = dev_get_drvdata(dev);

	guard(mutex)(&pwr->state_lock);
	return sysfs_emit(buf, "%s\n", r36_wifi_mode_name(pwr->mode));
}

static ssize_t mode_store(struct device *dev, struct device_attribute *attr,
			  const char *buf, size_t count)
{
	struct r36_wifi_power *pwr = dev_get_drvdata(dev);
	enum r36_wifi_mode target;
	int ret;

	if (sysfs_streq(buf, "disabled") || sysfs_streq(buf, "internal_wifi"))
		target = R36_WIFI_DISABLED;
	else if (sysfs_streq(buf, "host") || sysfs_streq(buf, "off"))
		target = R36_WIFI_HOST;
	else if (sysfs_streq(buf, "device") || sysfs_streq(buf, "external_device"))
		target = R36_WIFI_DEVICE;
	else
		return -EINVAL;

	guard(mutex)(&pwr->mode_lock);
	r36_cancel_probe_work(pwr);
	ret = r36_wifi_set_mode(pwr, target);
	return ret ? ret : (ssize_t)count;
}
static DEVICE_ATTR_RW(mode);

static ssize_t onboard_device_show(struct device *dev,
				   struct device_attribute *attr, char *buf)
{
	struct r36_wifi_power *pwr = dev_get_drvdata(dev);
	enum r36_onboard_kind kind;
	u16 vid, pid;

	{
		guard(mutex)(&pwr->state_lock);
		kind = pwr->onboard;
		vid = pwr->onboard_vid;
		pid = pwr->onboard_pid;
	}

	if (kind == R36_ONBOARD_NONE && READ_ONCE(pwr->hotplug_seen))
		kind = R36_ONBOARD_UNKNOWN;

	switch (kind) {
	case R36_ONBOARD_UNKNOWN:
		return sysfs_emit(buf, "unknown\n");
	case R36_ONBOARD_NONE:
		return sysfs_emit(buf, "none\n");
	case R36_ONBOARD_RTL_SOFTDISCON:
		return sysfs_emit(buf, "rtl8xxxu %04x:%04x\n", vid, pid);
	case R36_ONBOARD_HUB:
		return sysfs_emit(buf, "hub %04x:%04x\n", vid, pid);
	case R36_ONBOARD_UNSUPPORTED:
		return sysfs_emit(buf, "unsupported %04x:%04x\n", vid, pid);
	}
	return sysfs_emit(buf, "unknown\n");
}
static DEVICE_ATTR_RO(onboard_device);

static ssize_t last_error_show(struct device *dev,
			       struct device_attribute *attr, char *buf)
{
	struct r36_wifi_power *pwr = dev_get_drvdata(dev);

	guard(mutex)(&pwr->state_lock);
	return sysfs_emit(buf, "%s\n", r36_wifi_error_name(pwr->last_error));
}
static DEVICE_ATTR_RO(last_error);

static ssize_t persisted_absent_show(struct device *dev,
				     struct device_attribute *attr, char *buf)
{
	struct r36_wifi_power *pwr = dev_get_drvdata(dev);

	guard(mutex)(&pwr->state_lock);
	return sysfs_emit(buf, "%d\n", pwr->persisted_absent ? 1 : 0);
}

static ssize_t persisted_absent_store(struct device *dev,
				      struct device_attribute *attr,
				      const char *buf, size_t count)
{
	struct r36_wifi_power *pwr = dev_get_drvdata(dev);
	bool val;
	int ret = kstrtobool(buf, &val);

	if (ret)
		return ret;
	guard(mutex)(&pwr->state_lock);
	if (val && (READ_ONCE(pwr->seen_onboard) ||
		    (pwr->onboard != R36_ONBOARD_UNKNOWN &&
		     pwr->onboard != R36_ONBOARD_NONE))) {
		pwr->persisted_absent = false;
		return (ssize_t)count;
	}
	pwr->persisted_absent = val;
	return (ssize_t)count;
}
static DEVICE_ATTR_RW(persisted_absent);

static struct attribute *r36_wifi_attrs[] = {
	&dev_attr_mode.attr,
	&dev_attr_onboard_device.attr,
	&dev_attr_last_error.attr,
	&dev_attr_persisted_absent.attr,
	NULL,
};
ATTRIBUTE_GROUPS(r36_wifi);

/* --- Sleep PM & platform lifecycle --- */

static int r36_wifi_suspend(struct device *dev)
{
	struct r36_wifi_power *pwr = dev_get_drvdata(dev);
	enum r36_wifi_mode mode;
	enum r36_suspend_wifi_action action;
	bool wifi_on, probe_retrying;
	int ret;

	guard(mutex)(&pwr->mode_lock);
	r36_cancel_probe_work(pwr);

	{
		guard(mutex)(&pwr->state_lock);
		mode = pwr->mode;
		wifi_on = pwr->wifi_on;
		probe_retrying = pwr->probe_retrying;
		pwr->probe_retrying = false;
		pwr->resume_wifi = false;
	}

	/*
	 * In normal DISABLED mode, power down LDO9 before entering deep sleep
	 * so onboard Wi-Fi/BT draws 0 mA in standby (rk817_set_suspend_enable
	 * keeps LDO9_SLP_EN clear whenever the rail is disabled). If suspend
	 * cancelled probe_work mid-retry while LDO9 was already off for the
	 * 300 ms discharge delay, still mark resume_wifi so wake restores LDO9.
	 * In DEVICE mode with a soft-disconnected Realtek chip, leave LDO9 at
	 * 3.3 V so waking from sleep does not cold-boot the chip back onto D+/D-.
	 */
	action = r36_suspend_wifi_decide(mode, wifi_on, probe_retrying);
	switch (action) {
	case R36_SUSPEND_WIFI_DISABLE_AND_RESUME:
		ret = r36_wifi_regulator_disable(pwr);
		if (ret) {
			dev_warn(pwr->dev, "failed to disable LDO9 on suspend (%d)\n", ret);
			return ret;
		}
		fallthrough;
	case R36_SUSPEND_WIFI_RESUME_ONLY: {
		guard(mutex)(&pwr->state_lock);
		pwr->resume_wifi = true;
		break;
	}
	case R36_SUSPEND_WIFI_KEEP:
		break;
	}
	return 0;
}

static int r36_wifi_resume(struct device *dev)
{
	struct r36_wifi_power *pwr = dev_get_drvdata(dev);
	enum r36_onboard_kind cached_kind;
	bool should_resume;
	int ret;

	guard(mutex)(&pwr->mode_lock);
	{
		guard(mutex)(&pwr->state_lock);
		should_resume = pwr->resume_wifi && pwr->mode == R36_WIFI_DISABLED;
		cached_kind = pwr->onboard;
		pwr->probe_retrying = false;
		pwr->resume_wifi = false;
	}

	if (!should_resume)
		return 0;

	ret = r36_wifi_regulator_enable(pwr);
	if (ret) {
		dev_warn(pwr->dev, "failed to re-enable LDO9 on resume (%d)\n", ret);
		return ret;
	}

	r36_schedule_probe_work(pwr, cached_kind != R36_ONBOARD_NONE);
	return 0;
}

static DEFINE_SIMPLE_DEV_PM_OPS(r36_wifi_pm_ops, r36_wifi_suspend, r36_wifi_resume);

static void r36_wifi_unregister_notify(void *data)
{
	struct r36_wifi_power *pwr = data;

	usb_unregister_notify(&pwr->usb_nb);
}

static void r36_wifi_shutdown_rails(void *data)
{
	struct r36_wifi_power *pwr = data;

	guard(mutex)(&pwr->mode_lock);
	r36_cancel_probe_work(pwr);
	r36_vbus_disable(pwr);
	r36_wifi_regulator_disable(pwr);
	{
		guard(mutex)(&pwr->state_lock);
		WRITE_ONCE(pwr->mode, R36_WIFI_DISABLED);
		pwr->probe_retrying = false;
		pwr->resume_wifi = false;
	}
}

static int r36_wifi_probe(struct platform_device *pdev)
{
	struct device *dev = &pdev->dev;
	struct r36_wifi_power *pwr;
	int ldo9_enabled;
	int ret;

	pwr = devm_kzalloc(dev, sizeof(*pwr), GFP_KERNEL);
	if (!pwr)
		return -ENOMEM;
	pwr->dev = dev;
	pwr->wifi = devm_regulator_get(dev, "wifi");
	if (IS_ERR(pwr->wifi))
		return dev_err_probe(dev, PTR_ERR(pwr->wifi), "internal Wi-Fi supply\n");
	pwr->vbus = devm_regulator_get(dev, "vbus");
	if (IS_ERR(pwr->vbus))
		return dev_err_probe(dev, PTR_ERR(pwr->vbus), "external VBUS supply\n");
	if (of_property_present(dev->of_node, "extcon")) {
		pwr->edev = extcon_get_edev_by_phandle(dev, 0);
		if (IS_ERR(pwr->edev)) {
			if (PTR_ERR(pwr->edev) == -EPROBE_DEFER)
				return -EPROBE_DEFER;
			dev_warn(dev, "extcon unavailable (%ld), will fall back to PHY lookup\n",
				 PTR_ERR(pwr->edev));
			pwr->edev = NULL;
		}
	}

	ldo9_enabled = regulator_is_enabled(pwr->wifi);
	if (ldo9_enabled > 0)
		dev_info(dev, "vcc_wifi (LDO9) enabled at probe\n");

	mutex_init(&pwr->mode_lock);
	mutex_init(&pwr->state_lock);
	INIT_WORK(&pwr->probe_work, r36_wifi_probe_work);
	atomic_set(&pwr->probe_cancel, 0);
	/* Keep both rails off at probe until gizlet-usb-mode boot applies persisted mode. */
	pwr->mode = R36_WIFI_DISABLED;
	pwr->onboard = R36_ONBOARD_UNKNOWN;
	pwr->last_error = R36_ERR_NONE;
	platform_set_drvdata(pdev, pwr);

	pwr->usb_nb.notifier_call = r36_usb_notify;
	usb_register_notify(&pwr->usb_nb);
	ret = devm_add_action_or_reset(dev, r36_wifi_unregister_notify, pwr);
	if (ret)
		return ret;

	ret = devm_add_action_or_reset(dev, r36_wifi_shutdown_rails, pwr);
	if (ret)
		return ret;

	return 0;
}

static void r36_wifi_shutdown(struct platform_device *pdev)
{
	struct r36_wifi_power *pwr = platform_get_drvdata(pdev);

	if (pwr)
		r36_wifi_shutdown_rails(pwr);
}

static const struct of_device_id r36_wifi_ids[] = {
	{ .compatible = "gameconsole,r36s-v30-wifi-power" },
	{}
};

static struct platform_driver r36_wifi_driver = {
	.probe = r36_wifi_probe,
	.shutdown = r36_wifi_shutdown,
	.driver = {
		.name = "r36s-v30-wifi-power",
		.of_match_table = r36_wifi_ids,
		.dev_groups = r36_wifi_groups,
		.pm = pm_sleep_ptr(&r36_wifi_pm_ops),
	},
};
builtin_platform_driver(r36_wifi_driver);
