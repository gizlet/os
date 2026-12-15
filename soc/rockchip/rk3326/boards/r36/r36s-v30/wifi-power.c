#include <linux/delay.h>
#include <linux/device.h>
#include <linux/errno.h>
#include <linux/ktime.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/of.h>
#include <linux/platform_device.h>
#include <linux/regulator/consumer.h>
#include <linux/slab.h>
#include <linux/string.h>
#include <linux/sysfs.h>
#include <linux/usb.h>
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
	R36_WIFI_OFF = 0,
	R36_WIFI_INTERNAL_WIFI,
	R36_WIFI_EXTERNAL_DEVICE,
};

struct r36_wifi_power {
	struct device *dev;
	struct regulator *wifi;
	struct mutex lock;
	enum r36_wifi_mode mode;
	bool enabled;
	bool ever_disabled;
	bool seen_rtl8188eu;
	ktime_t enabled_at;
	ktime_t disabled_at;
};

struct r36_usb_find {
	struct usb_device *udev;
	bool any_state;
	bool take_ref;
	bool found;
};

static const char *r36_wifi_mode_name(enum r36_wifi_mode mode)
{
	switch (mode) {
	case R36_WIFI_OFF:
		return "off";
	case R36_WIFI_INTERNAL_WIFI:
		return "internal_wifi";
	case R36_WIFI_EXTERNAL_DEVICE:
		return "external_device";
	}
	return "unknown";
}

static int r36_wifi_regulator_enable(struct r36_wifi_power *pwr)
{
	int ret;

	if (pwr->enabled)
		return 0;

	if (pwr->ever_disabled) {
		s64 elapsed = ktime_ms_delta(ktime_get_boottime(), pwr->disabled_at);

		if (elapsed >= 0 && elapsed < R36_WIFI_POWER_CYCLE_MS)
			msleep(R36_WIFI_POWER_CYCLE_MS - elapsed);
	}

	ret = regulator_enable(pwr->wifi);
	if (!ret) {
		pwr->enabled = true;
		pwr->enabled_at = ktime_get_boottime();
	}
	return ret;
}

static int r36_wifi_regulator_disable(struct r36_wifi_power *pwr)
{
	int ret;

	if (!pwr->enabled)
		return 0;

	ret = regulator_disable(pwr->wifi);
	if (!ret) {
		pwr->enabled = false;
		pwr->ever_disabled = true;
		pwr->disabled_at = ktime_get_boottime();
	}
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

static int r36_match_rtl8188eu(struct usb_device *udev, void *data)
{
	struct r36_usb_find *find = data;

	/* Only match a direct child of a root hub (the onboard OTG bus). */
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

	usb_for_each_dev(&find, r36_match_rtl8188eu);
	return find.udev;
}

static bool r36_rtl8188eu_present(void)
{
	struct r36_usb_find find = {
		.any_state = true,
		.take_ref = false,
	};

	usb_for_each_dev(&find, r36_match_rtl8188eu);
	return find.found;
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
	bool was_enabled = pwr->enabled;
	struct usb_device *udev = NULL;
	ktime_t deadline;
	int ret, attempt;

	if (pwr->mode == R36_WIFI_EXTERNAL_DEVICE)
		return 0;

	/*
	 * Onboard RTL8188EU sits on usb20_otg, so it can only enumerate and
	 * receive the soft-disconnect control transfer while the OTG controller
	 * is in host mode. Refuse instead of timing out and falsely caching
	 * external_device with LDO9 off (which would leave D+/D- clamped).
	 */
	if (!r36_otg_in_host_mode()) {
		dev_warn(pwr->dev,
			 "cannot quiesce onboard RTL8188EU while OTG controller is not in host mode\n");
		return -EAGAIN;
	}

	ret = r36_wifi_regulator_enable(pwr);
	if (ret)
		return ret;

	/*
	 * Wait for the onboard RTL8188EU to enumerate when LDO9 was just turned
	 * on (or briefly if already on, e.g. right after resume). Boards
	 * sharing r36s-v30.dtb without onboard Wi-Fi (such as original Panel 0
	 * ST7703 R36S) will not enumerate 0bda:0179: drop LDO9 back off and
	 * still enter external_device mode cleanly.
	 */
	deadline = ktime_add_ms(pwr->enabled_at, R36_WIFI_ENUM_TIMEOUT_MS);
	if (was_enabled) {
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

		if (r36_rtl8188eu_present())
			pwr->seen_rtl8188eu = true;

		if (!still_host) {
			ret = -EAGAIN;
			goto err_restore;
		}
		if (pwr->seen_rtl8188eu) {
			dev_warn(pwr->dev,
				 "timed out waiting for onboard RTL8188EU to reach configured state\n");
			ret = -ETIMEDOUT;
			goto err_restore;
		}
		ret = r36_wifi_regulator_disable(pwr);
		if (ret) {
			pwr->mode = R36_WIFI_INTERNAL_WIFI;
			return ret;
		}
		pwr->mode = R36_WIFI_EXTERNAL_DEVICE;
		return 0;
	}

	pwr->seen_rtl8188eu = true;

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
	pwr->mode = R36_WIFI_EXTERNAL_DEVICE;
	dev_info(pwr->dev, "quiesced onboard RTL8188EU for USB device mode\n");
	return 0;

err_restore:
	if (!was_enabled && r36_wifi_regulator_disable(pwr) == 0)
		pwr->mode = R36_WIFI_OFF;
	else
		pwr->mode = pwr->enabled ? R36_WIFI_INTERNAL_WIFI : R36_WIFI_OFF;
	return ret;
}

static int r36_wifi_set_mode(struct r36_wifi_power *pwr, enum r36_wifi_mode target)
{
	int ret;

	switch (target) {
	case R36_WIFI_OFF:
		if (pwr->mode == R36_WIFI_INTERNAL_WIFI && r36_rtl8188eu_present())
			pwr->seen_rtl8188eu = true;
		ret = r36_wifi_regulator_disable(pwr);
		if (ret)
			return ret;
		pwr->mode = R36_WIFI_OFF;
		return 0;

	case R36_WIFI_INTERNAL_WIFI:
		if (pwr->mode == R36_WIFI_INTERNAL_WIFI && pwr->enabled)
			return 0;
		/*
		 * A quiesced RTL8188EU only leaves soft-disconnect after a
		 * power cycle; drop LDO9 first so r36_wifi_regulator_enable()
		 * enforces the minimum off-time before powering it back on.
		 */
		if (pwr->mode == R36_WIFI_EXTERNAL_DEVICE && pwr->enabled) {
			ret = r36_wifi_regulator_disable(pwr);
			if (ret)
				return ret;
			pwr->mode = R36_WIFI_OFF;
		}
		ret = r36_wifi_regulator_enable(pwr);
		if (ret)
			return ret;
		pwr->mode = R36_WIFI_INTERNAL_WIFI;
		return 0;

	case R36_WIFI_EXTERNAL_DEVICE:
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

	if (sysfs_streq(buf, "off"))
		target = R36_WIFI_OFF;
	else if (sysfs_streq(buf, "internal_wifi"))
		target = R36_WIFI_INTERNAL_WIFI;
	else if (sysfs_streq(buf, "external_device"))
		target = R36_WIFI_EXTERNAL_DEVICE;
	else
		return -EINVAL;

	guard(mutex)(&pwr->lock);
	ret = r36_wifi_set_mode(pwr, target);
	return ret ? ret : (ssize_t)count;
}
static DEVICE_ATTR_RW(mode);

static ssize_t internal_wifi_show(struct device *dev, struct device_attribute *attr,
				  char *buf)
{
	struct r36_wifi_power *pwr = dev_get_drvdata(dev);

	guard(mutex)(&pwr->lock);
	return sysfs_emit(buf, "%d\n", pwr->mode == R36_WIFI_INTERNAL_WIFI ? 1 : 0);
}

static ssize_t internal_wifi_store(struct device *dev, struct device_attribute *attr,
				   const char *buf, size_t count)
{
	struct r36_wifi_power *pwr = dev_get_drvdata(dev);
	bool on;
	int ret = kstrtobool(buf, &on);

	if (ret)
		return ret;
	guard(mutex)(&pwr->lock);
	/* Prevent iwd drop-ins from cutting LDO9 or re-enabling Wi-Fi during USB device mode. */
	if (pwr->mode == R36_WIFI_EXTERNAL_DEVICE)
		return -EBUSY;
	ret = r36_wifi_set_mode(pwr, on ? R36_WIFI_INTERNAL_WIFI : R36_WIFI_OFF);
	return ret ? ret : (ssize_t)count;
}
static DEVICE_ATTR_RW(internal_wifi);

static void r36_wifi_disconnect(void *data)
{
	struct r36_wifi_power *pwr = data;

	guard(mutex)(&pwr->lock);
	r36_wifi_set_mode(pwr, R36_WIFI_OFF);
}

static int r36_wifi_probe(struct platform_device *pdev)
{
	struct device *dev = &pdev->dev;
	struct r36_wifi_power *pwr;
	int ret;

	pwr = devm_kzalloc(dev, sizeof(*pwr), GFP_KERNEL);
	if (!pwr)
		return -ENOMEM;
	pwr->dev = dev;
	pwr->wifi = devm_regulator_get(dev, "wifi");
	if (IS_ERR(pwr->wifi))
		return dev_err_probe(dev, PTR_ERR(pwr->wifi), "internal Wi-Fi supply\n");
	mutex_init(&pwr->lock);
	pwr->mode = R36_WIFI_OFF;
	platform_set_drvdata(pdev, pwr);
	ret = devm_add_action_or_reset(dev, r36_wifi_disconnect, pwr);
	if (ret)
		return ret;
	ret = device_create_file(dev, &dev_attr_internal_wifi);
	if (ret)
		return ret;
	ret = device_create_file(dev, &dev_attr_mode);
	if (ret) {
		device_remove_file(dev, &dev_attr_internal_wifi);
		return ret;
	}
	return 0;
}

static void r36_wifi_remove(struct platform_device *pdev)
{
	device_remove_file(&pdev->dev, &dev_attr_mode);
	device_remove_file(&pdev->dev, &dev_attr_internal_wifi);
}

static const struct of_device_id r36_wifi_ids[] = {
	{ .compatible = "gameconsole,r36s-v30-wifi-power" },
	{}
};

static struct platform_driver r36_wifi_driver = {
	.probe = r36_wifi_probe,
	.remove = r36_wifi_remove,
	.driver = {
		.name = "r36s-v30-wifi-power",
		.of_match_table = r36_wifi_ids,
	},
};
builtin_platform_driver(r36_wifi_driver);
