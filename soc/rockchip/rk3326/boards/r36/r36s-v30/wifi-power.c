#include <drm/bridge/dw_mipi_dsi.h>
#include <linux/delay.h>
#include <linux/device.h>
#include <linux/errno.h>
#include <linux/ktime.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/notifier.h>
#include <linux/of.h>
#include <linux/platform_device.h>
#include <linux/regulator/consumer.h>
#include <linux/slab.h>
#include <linux/string.h>
#include <linux/sysfs.h>
#include <linux/usb.h>
#include <linux/usb/ch11.h>
#include <linux/usb/role.h>

#define RTL8188EU_VID			0x0bda
#define RTL8188EU_PID			0x0179
#define RTL8188EU_REQ_SET_REGS		0x05
#define RTL8188EU_REG_SYS_FUNC		0x0002
/*
 * Clear SYS_FUNC_USBD (0x04) and SYS_FUNC_USBA (0x10) while keeping BBRSTB and
 * BB_GLB_RSTN (0x03) set and leaving 0x0003 (HWPDN/MREGEN) untouched. The
 * onboard RTL8188EU immediately releases D+/D- to Hi-Z while LDO9 stays at
 * 3.3 V so its internal ESD clamp diodes remain reverse-biased and do not pull
 * the shared usb20_otg D+ pull-up down in USB Device mode.
 */
#define RTL8188EU_SYS_FUNC_QUIESCE	0x03

#define R36_WIFI_POWER_CYCLE_MS		300
#define R36_WIFI_ENUM_TIMEOUT_MS	2500
#define R36_WIFI_RECHECK_TIMEOUT_MS	500
#define R36_WIFI_DISCONNECT_TIMEOUT_MS	1000
#define R36_WIFI_POLL_STEP_MS		50
#define R36_WIFI_CTRL_TIMEOUT_MS	1000

enum r36_wifi_mode {
	R36_WIFI_DISABLED = 0,
	R36_WIFI_HOST,
	R36_WIFI_DEVICE,
};

struct r36_wifi_power {
	struct device *dev;
	struct regulator *wifi;
	struct regulator *vbus;
	struct notifier_block usb_nb;
	struct mutex lock;
	enum r36_wifi_mode mode;
	bool wifi_on;
	bool vbus_on;
	bool ever_disabled;
	bool seen_rtl8188eu;
	ktime_t enabled_at;
	ktime_t disabled_at;
};

struct r36_usb_find {
	struct usb_device *udev;
	bool any_state;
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

static bool r36_is_panel0_st7703(void)
{
	const char *profile = gizlet_r36s_panel_profile_name();

	return profile && !strcmp(profile, "st7703");
}

static int r36_wifi_regulator_enable(struct r36_wifi_power *pwr)
{
	int ret;

	if (pwr->wifi_on)
		return 0;

	if (pwr->ever_disabled) {
		s64 elapsed = ktime_ms_delta(ktime_get_boottime(), pwr->disabled_at);

		if (elapsed >= 0 && elapsed < R36_WIFI_POWER_CYCLE_MS)
			msleep(R36_WIFI_POWER_CYCLE_MS - elapsed);
	}

	ret = regulator_enable(pwr->wifi);
	if (!ret) {
		pwr->wifi_on = true;
		pwr->enabled_at = ktime_get_boottime();
	}
	return ret;
}

static int r36_wifi_regulator_disable(struct r36_wifi_power *pwr)
{
	int ret;

	if (!pwr->wifi_on)
		return 0;

	ret = regulator_disable(pwr->wifi);
	if (!ret) {
		pwr->wifi_on = false;
		pwr->ever_disabled = true;
		pwr->disabled_at = ktime_get_boottime();
	}
	return ret;
}

static int r36_vbus_enable(struct r36_wifi_power *pwr)
{
	int ret;

	if (pwr->vbus_on)
		return 0;

	ret = regulator_enable(pwr->vbus);
	if (!ret)
		pwr->vbus_on = true;
	return ret;
}

static int r36_vbus_disable(struct r36_wifi_power *pwr)
{
	int ret;

	if (!pwr->vbus_on)
		return 0;

	ret = regulator_disable(pwr->vbus);
	if (!ret)
		pwr->vbus_on = false;
	return ret;
}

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

	/* Only match a direct child of the OTG root hub (onboard RTL8188EU). */
	if (!udev->parent || udev->parent->parent)
		return 0;
	if (le16_to_cpu(udev->descriptor.idVendor) != RTL8188EU_VID ||
	    le16_to_cpu(udev->descriptor.idProduct) != RTL8188EU_PID)
		return 0;
	if (!find->any_state && udev->state != USB_STATE_CONFIGURED)
		return 0;

	if (find->take_ref)
		find->udev = usb_get_dev(udev);
	find->found = true;
	return 1;
}

static struct usb_device *r36_find_rtl8188eu(void)
{
	struct r36_usb_find find = {
		.any_state = false,
		.take_ref = true,
	};

	usb_for_each_dev(&find, r36_match_usb_dev);
	return find.udev;
}

static bool r36_rtl8188eu_present(void)
{
	struct r36_usb_find find = {
		.any_state = true,
		.take_ref = false,
	};

	usb_for_each_dev(&find, r36_match_usb_dev);
	return find.found;
}

/*
 * Check whether the OTG root hub Port 1 shows neither a connected device nor a
 * pending connection change. Returns false conservatively if the root hub is
 * unavailable or status cannot be read.
 */
static bool r36_otg_port1_idle(struct r36_wifi_power *pwr)
{
	struct r36_usb_find find = {
		.root_hub = true,
		.take_ref = true,
	};
	struct usb_port_status *ps;
	u16 status, change;
	int ret;

	usb_for_each_dev(&find, r36_match_usb_dev);
	if (!find.udev)
		return false;

	ps = kmalloc(sizeof(*ps), GFP_KERNEL);
	if (!ps) {
		usb_put_dev(find.udev);
		return false;
	}

	usb_lock_device(find.udev);
	ret = usb_control_msg(find.udev, usb_rcvctrlpipe(find.udev, 0),
			      USB_REQ_GET_STATUS, USB_DIR_IN | USB_RT_PORT,
			      0, 1, ps, sizeof(*ps), R36_WIFI_CTRL_TIMEOUT_MS);
	usb_unlock_device(find.udev);
	usb_put_dev(find.udev);

	if (ret != sizeof(*ps)) {
		dev_warn(pwr->dev, "failed to read OTG root hub port 1 status (%d)\n", ret);
		kfree(ps);
		return false;
	}

	status = le16_to_cpu(ps->wPortStatus);
	change = le16_to_cpu(ps->wPortChange);
	kfree(ps);

	return !(status & USB_PORT_STAT_CONNECTION) &&
	       !(change & USB_PORT_STAT_C_CONNECTION);
}

static int r36_usb_notify(struct notifier_block *nb, unsigned long action, void *data)
{
	struct r36_wifi_power *pwr = container_of(nb, struct r36_wifi_power, usb_nb);
	struct usb_device *udev = data;

	if (action == USB_DEVICE_ADD && udev && udev->parent && !udev->parent->parent &&
	    r36_is_otg_bus(udev->bus) &&
	    le16_to_cpu(udev->descriptor.idVendor) == RTL8188EU_VID &&
	    le16_to_cpu(udev->descriptor.idProduct) == RTL8188EU_PID)
		WRITE_ONCE(pwr->seen_rtl8188eu, true);

	return NOTIFY_OK;
}

static int r36_send_quiesce(struct r36_wifi_power *pwr, struct usb_device *udev)
{
	u8 *val;
	int ret;

	val = kmalloc(1, GFP_KERNEL);
	if (!val)
		return -ENOMEM;
	*val = RTL8188EU_SYS_FUNC_QUIESCE;

	usb_lock_device(udev);
	if (udev->state == USB_STATE_NOTATTACHED) {
		usb_unlock_device(udev);
		kfree(val);
		return 0;
	}
	ret = usb_control_msg(udev, usb_sndctrlpipe(udev, 0),
			      RTL8188EU_REQ_SET_REGS,
			      USB_DIR_OUT | USB_TYPE_VENDOR | USB_RECIP_DEVICE,
			      RTL8188EU_REG_SYS_FUNC, 0, val, 1,
			      R36_WIFI_CTRL_TIMEOUT_MS);
	usb_unlock_device(udev);
	kfree(val);

	/*
	 * Clearing SYS_FUNC_USBD|SYS_FUNC_USBA drops RTL8188EU's D+ pull-up
	 * immediately, so the status stage commonly fails with a disconnect or
	 * bus error. Actual disconnect is verified afterwards by polling the
	 * USB bus.
	 */
	if (ret < 0 && ret != -ECONNRESET && ret != -EPROTO &&
	    ret != -ESHUTDOWN && ret != -ENOENT && ret != -EPIPE &&
	    ret != -ENODEV && ret != -EILSEQ && ret != -ETIMEDOUT)
		dev_warn(pwr->dev, "RTL8188EU quiesce transfer returned %d\n", ret);

	return 0;
}

static int r36_wifi_quiesce(struct r36_wifi_power *pwr)
{
	bool was_wifi_on = pwr->wifi_on;
	struct usb_device *udev = NULL;
	ktime_t deadline;
	int ret, attempt;

	/* Always cut external 5 V VBUS before quiescing for device mode. */
	ret = r36_vbus_disable(pwr);
	if (ret)
		return ret;

	if (pwr->mode == R36_WIFI_DEVICE)
		return 0;

	/*
	 * Onboard RTL8188EU sits on usb20_otg, so it can only enumerate and
	 * receive the soft-disconnect control transfer while the OTG controller
	 * is in host mode.
	 */
	if (!r36_otg_in_host_mode()) {
		dev_warn(pwr->dev,
			 "cannot quiesce onboard RTL8188EU while OTG controller is not in host mode\n");
		return -EAGAIN;
	}

	ret = r36_wifi_regulator_enable(pwr);
	if (ret)
		return ret;

	deadline = ktime_add_ms(pwr->enabled_at, R36_WIFI_ENUM_TIMEOUT_MS);
	if (was_wifi_on) {
		ktime_t min_deadline = ktime_add_ms(ktime_get_boottime(),
						    R36_WIFI_RECHECK_TIMEOUT_MS);

		if (ktime_after(min_deadline, deadline))
			deadline = min_deadline;
	}

	for (;;) {
		udev = r36_find_rtl8188eu();
		if (udev)
			break;
		if (!ktime_before(ktime_get_boottime(), deadline))
			break;
		msleep(R36_WIFI_POLL_STEP_MS);
	}

	if (!udev) {
		bool still_host = r36_otg_in_host_mode();
		bool port_idle;

		if (r36_rtl8188eu_present())
			WRITE_ONCE(pwr->seen_rtl8188eu, true);

		if (!still_host) {
			ret = -EAGAIN;
			goto err_restore;
		}

		port_idle = r36_otg_port1_idle(pwr);

		/*
		 * Only an original Panel 0 ST7703 R36S sharing r36s-v30.dtb has
		 * no onboard RTL8188EU. Require all three conditions before
		 * accepting absence of 0bda:0179; otherwise a cable attached to
		 * OTG likely collided with enumeration (error -71) and cutting
		 * LDO9 would let its ESD clamps hold D+/D- low.
		 */
		if (!READ_ONCE(pwr->seen_rtl8188eu) && port_idle && r36_is_panel0_st7703()) {
			ret = r36_wifi_regulator_disable(pwr);
			if (ret) {
				pwr->mode = R36_WIFI_DISABLED;
				return ret;
			}
			pwr->mode = R36_WIFI_DEVICE;
			dev_info(pwr->dev,
				 "Panel 0 ST7703 without onboard RTL8188EU: entered USB device mode\n");
			return 0;
		}

		dev_warn(pwr->dev,
			 "refusing USB device mode: onboard RTL8188EU did not reach configured state (seen=%d port1_idle=%d panel0=%d); unplug OTG cable and retry\n",
			 READ_ONCE(pwr->seen_rtl8188eu), port_idle, r36_is_panel0_st7703());
		ret = port_idle ? -ETIMEDOUT : -EBUSY;
		goto err_restore;
	}

	WRITE_ONCE(pwr->seen_rtl8188eu, true);

	for (attempt = 0; attempt < 2; attempt++) {
		ktime_t disc_deadline;

		if (attempt > 0) {
			udev = r36_find_rtl8188eu();
			if (!udev) {
				disc_deadline = ktime_add_ms(ktime_get_boottime(),
							     R36_WIFI_DISCONNECT_TIMEOUT_MS);
				while (r36_rtl8188eu_present() &&
				       ktime_before(ktime_get_boottime(), disc_deadline))
					msleep(R36_WIFI_POLL_STEP_MS);
				break;
			}
		}

		ret = r36_send_quiesce(pwr, udev);
		usb_put_dev(udev);
		udev = NULL;
		if (ret)
			goto err_restore;

		disc_deadline = ktime_add_ms(ktime_get_boottime(),
					     R36_WIFI_DISCONNECT_TIMEOUT_MS);
		while (r36_rtl8188eu_present() &&
		       ktime_before(ktime_get_boottime(), disc_deadline))
			msleep(R36_WIFI_POLL_STEP_MS);

		if (!r36_rtl8188eu_present())
			break;
	}

	if (r36_rtl8188eu_present()) {
		dev_warn(pwr->dev, "onboard RTL8188EU did not disconnect after soft-disconnect\n");
		ret = -EIO;
		goto err_restore;
	}

	msleep(R36_WIFI_POLL_STEP_MS);
	pwr->mode = R36_WIFI_DEVICE;
	dev_info(pwr->dev, "quiesced onboard RTL8188EU for USB device mode\n");
	return 0;

err_restore:
	/* Keep external 5 V VBUS off and keep LDO9 powered (safe disabled state). */
	pwr->mode = R36_WIFI_DISABLED;
	return ret;
}

static bool r36_wait_for_rtl8188eu(struct r36_wifi_power *pwr)
{
	ktime_t deadline = ktime_add_ms(pwr->enabled_at, R36_WIFI_ENUM_TIMEOUT_MS);

	for (;;) {
		struct usb_device *udev = r36_find_rtl8188eu();

		if (udev) {
			WRITE_ONCE(pwr->seen_rtl8188eu, true);
			usb_put_dev(udev);
			return true;
		}
		if (!r36_otg_in_host_mode())
			return false;
		if (!ktime_before(ktime_get_boottime(), deadline))
			break;
		msleep(R36_WIFI_POLL_STEP_MS);
	}

	if (r36_rtl8188eu_present()) {
		WRITE_ONCE(pwr->seen_rtl8188eu, true);
		return true;
	}
	return false;
}

static int r36_wifi_wait_and_retry(struct r36_wifi_power *pwr, bool allow_retry)
{
	int ret;

	if (r36_wait_for_rtl8188eu(pwr))
		return 0;
	if (!allow_retry) {
		if (r36_otg_in_host_mode())
			dev_warn(pwr->dev,
				 "onboard RTL8188EU still absent after initial LDO9 power-cycle\n");
		return 0;
	}
	if (!r36_otg_in_host_mode())
		return 0;

	dev_warn(pwr->dev,
		 "onboard RTL8188EU did not enumerate after enabling LDO9; power-cycling once to retry\n");
	ret = r36_wifi_regulator_disable(pwr);
	if (ret) {
		dev_warn(pwr->dev, "failed to disable LDO9 for retry (%d)\n", ret);
		return 0;
	}
	ret = r36_wifi_regulator_enable(pwr);
	if (ret) {
		dev_warn(pwr->dev, "failed to re-enable LDO9 after retry (%d)\n", ret);
		return ret;
	}
	if (r36_wait_for_rtl8188eu(pwr))
		dev_info(pwr->dev,
			 "onboard RTL8188EU enumerated after LDO9 power-cycle retry\n");
	else if (r36_otg_in_host_mode())
		dev_warn(pwr->dev,
			 "onboard RTL8188EU still absent after LDO9 power-cycle retry\n");
	return 0;
}

static int r36_wifi_set_mode(struct r36_wifi_power *pwr, enum r36_wifi_mode target)
{
	int ret;

	switch (target) {
	case R36_WIFI_DISABLED: {
		bool was_wifi_on = pwr->wifi_on;
		enum r36_wifi_mode prev_mode = pwr->mode;
		bool check_enum = READ_ONCE(pwr->seen_rtl8188eu) ||
				  !r36_is_panel0_st7703();
		bool cold_cycled = false;

		ret = r36_vbus_disable(pwr);
		if (ret)
			return ret;
		if (prev_mode == R36_WIFI_DISABLED && was_wifi_on) {
			/*
			 * If a previous transition happened while a computer
			 * cable was still attached, RTL8188EU may have failed
			 * enumeration (-71) and left root-hub Port 1 disabled.
			 * Power-cycle LDO9 when re-entering disabled without
			 * RTL8188EU present so unplugging + re-selecting recovers
			 * Wi-Fi cleanly without a reboot.
			 */
			if (r36_rtl8188eu_present() ||
			    (!READ_ONCE(pwr->seen_rtl8188eu) && r36_is_panel0_st7703()))
				return 0;
			ret = r36_wifi_regulator_disable(pwr);
			if (ret)
				return ret;
		}
		/*
		 * A quiesced RTL8188EU only leaves soft-disconnect after a
		 * power cycle; drop LDO9 first so r36_wifi_regulator_enable()
		 * enforces the minimum 300 ms off-time before powering it back on.
		 */
		if (prev_mode == R36_WIFI_DEVICE && was_wifi_on) {
			ret = r36_wifi_regulator_disable(pwr);
			if (ret)
				return ret;
		}
		/*
		 * If the bootloader or PMIC left LDO9 physically enabled before
		 * our very first enable and RTL8188EU is not already enumerated,
		 * balance-enable and drop it so the first boot gets a full
		 * 300 ms discharge reset.
		 */
		if (!was_wifi_on && !pwr->ever_disabled && check_enum &&
		    r36_otg_in_host_mode() && !r36_rtl8188eu_present() &&
		    regulator_is_enabled(pwr->wifi) > 0) {
			dev_info(pwr->dev,
				 "vcc_wifi (LDO9) already enabled before first enable without RTL8188EU; power-cycling\n");
			ret = regulator_enable(pwr->wifi);
			if (ret)
				return ret;
			pwr->wifi_on = true;
			pwr->mode = R36_WIFI_DISABLED;
			ret = r36_wifi_regulator_disable(pwr);
			if (ret)
				return ret;
			cold_cycled = true;
		}
		ret = r36_wifi_regulator_enable(pwr);
		if (ret)
			return ret;
		pwr->mode = R36_WIFI_DISABLED;
		/*
		 * On initial enable (or after host mode), verify the onboard
		 * RTL8188EU enumerates on usb20_otg; if it does not (e.g.
		 * cold-boot rail residual or transient -71 collision), perform
		 * one clean 300 ms LDO9 power-cycle retry. Panel 0 ST7703
		 * boards without onboard Wi-Fi skip the wait entirely.
		 */
		if (!was_wifi_on && check_enum && r36_otg_in_host_mode()) {
			ret = r36_wifi_wait_and_retry(pwr, !cold_cycled);
			if (ret)
				return ret;
		}
		return 0;
	}

	case R36_WIFI_HOST:
		if (pwr->mode == R36_WIFI_DISABLED && r36_rtl8188eu_present())
			WRITE_ONCE(pwr->seen_rtl8188eu, true);
		ret = r36_wifi_regulator_disable(pwr);
		if (ret)
			return ret;
		ret = r36_vbus_enable(pwr);
		if (ret)
			return ret;
		pwr->mode = R36_WIFI_HOST;
		return 0;

	case R36_WIFI_DEVICE:
		return r36_wifi_quiesce(pwr);
	}
	return -EINVAL;
}

static ssize_t mode_show(struct device *dev, struct device_attribute *attr, char *buf)
{
	struct r36_wifi_power *pwr = dev_get_drvdata(dev);

	guard(mutex)(&pwr->lock);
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

	guard(mutex)(&pwr->lock);
	ret = r36_wifi_set_mode(pwr, target);
	return ret ? ret : (ssize_t)count;
}
static DEVICE_ATTR_RW(mode);

static void r36_wifi_unregister_notify(void *data)
{
	struct r36_wifi_power *pwr = data;

	usb_unregister_notify(&pwr->usb_nb);
}

static void r36_wifi_shutdown_rails(void *data)
{
	struct r36_wifi_power *pwr = data;

	guard(mutex)(&pwr->lock);
	r36_vbus_disable(pwr);
	r36_wifi_regulator_disable(pwr);
	pwr->mode = R36_WIFI_DISABLED;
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
	ldo9_enabled = regulator_is_enabled(pwr->wifi);
	if (ldo9_enabled > 0)
		dev_info(dev, "vcc_wifi (LDO9) enabled at probe\n");
	mutex_init(&pwr->lock);
	/* Keep both rails off at probe until gizlet-usb-mode boot applies persisted mode. */
	pwr->mode = R36_WIFI_DISABLED;
	platform_set_drvdata(pdev, pwr);

	pwr->usb_nb.notifier_call = r36_usb_notify;
	usb_register_notify(&pwr->usb_nb);
	ret = devm_add_action_or_reset(dev, r36_wifi_unregister_notify, pwr);
	if (ret)
		return ret;
	if (r36_rtl8188eu_present())
		WRITE_ONCE(pwr->seen_rtl8188eu, true);

	ret = devm_add_action_or_reset(dev, r36_wifi_shutdown_rails, pwr);
	if (ret)
		return ret;
	return device_create_file(dev, &dev_attr_mode);
}

static void r36_wifi_remove(struct platform_device *pdev)
{
	device_remove_file(&pdev->dev, &dev_attr_mode);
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
	.remove = r36_wifi_remove,
	.shutdown = r36_wifi_shutdown,
	.driver = {
		.name = "r36s-v30-wifi-power",
		.of_match_table = r36_wifi_ids,
	},
};
builtin_platform_driver(r36_wifi_driver);
