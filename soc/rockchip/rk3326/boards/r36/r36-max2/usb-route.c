#include <linux/device.h>
#include <linux/errno.h>
#include <linux/gpio/consumer.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/of.h>
#include <linux/platform_device.h>
#include <linux/regulator/consumer.h>
#include <linux/string.h>
#include <linux/sysfs.h>

enum r36_usb_mode {
	R36_USB_DISABLED = 0,
	R36_USB_HOST,
	R36_USB_DEVICE,
};

struct r36_usb_route {
	struct gpio_desc *select;
	struct regulator *vbus;
	struct mutex lock;
	enum r36_usb_mode mode;
	bool vbus_on;
};

static const char *r36_mode_name(enum r36_usb_mode mode)
{
	switch (mode) {
	case R36_USB_DISABLED:
		return "disabled";
	case R36_USB_HOST:
		return "host";
	case R36_USB_DEVICE:
		return "device";
	}
	return "unknown";
}

static int r36_set_mode(struct r36_usb_route *route, enum r36_usb_mode target)
{
	bool want_select = target != R36_USB_DISABLED;
	bool want_vbus = target == R36_USB_HOST;
	bool prev_select = route->mode != R36_USB_DISABLED;
	int ret;

	if (route->mode == target && route->vbus_on == want_vbus)
		return 0;

	/* Always cut external 5 V VBUS before changing the mux or leaving host mode. */
	if (route->vbus_on && !want_vbus) {
		ret = regulator_disable(route->vbus);
		if (ret)
			return ret;
		route->vbus_on = false;
	}

	gpiod_set_value_cansleep(route->select, want_select ? 1 : 0);

	if (!route->vbus_on && want_vbus) {
		ret = regulator_enable(route->vbus);
		if (ret) {
			gpiod_set_value_cansleep(route->select, prev_select ? 1 : 0);
			return ret;
		}
		route->vbus_on = true;
	}

	route->mode = target;
	return 0;
}

static ssize_t mode_show(struct device *dev, struct device_attribute *attr, char *buf)
{
	struct r36_usb_route *route = dev_get_drvdata(dev);

	guard(mutex)(&route->lock);
	return sysfs_emit(buf, "%s\n", r36_mode_name(route->mode));
}

static ssize_t mode_store(struct device *dev, struct device_attribute *attr,
			  const char *buf, size_t count)
{
	struct r36_usb_route *route = dev_get_drvdata(dev);
	enum r36_usb_mode target;
	int ret;

	if (sysfs_streq(buf, "disabled") || sysfs_streq(buf, "internal_wifi"))
		target = R36_USB_DISABLED;
	else if (sysfs_streq(buf, "host") || sysfs_streq(buf, "external_host"))
		target = R36_USB_HOST;
	else if (sysfs_streq(buf, "device") || sysfs_streq(buf, "external_device"))
		target = R36_USB_DEVICE;
	else
		return -EINVAL;

	guard(mutex)(&route->lock);
	ret = r36_set_mode(route, target);
	return ret ? ret : (ssize_t)count;
}
static DEVICE_ATTR_RW(mode);

static void r36_disconnect(void *data)
{
	struct r36_usb_route *route = data;

	guard(mutex)(&route->lock);
	r36_set_mode(route, R36_USB_DEVICE);
}

static int r36_route_probe(struct platform_device *pdev)
{
	struct device *dev = &pdev->dev;
	struct r36_usb_route *route;
	int ret;

	route = devm_kzalloc(dev, sizeof(*route), GFP_KERNEL);
	if (!route)
		return -ENOMEM;
	/* Keep external VBUS off and mux routed to external (HIGH) until gizlet-usb-mode boot runs. */
	route->select = devm_gpiod_get(dev, "select", GPIOD_OUT_HIGH);
	if (IS_ERR(route->select))
		return dev_err_probe(dev, PTR_ERR(route->select), "USB select\n");
	route->vbus = devm_regulator_get(dev, "vbus");
	if (IS_ERR(route->vbus))
		return dev_err_probe(dev, PTR_ERR(route->vbus), "external VBUS\n");
	mutex_init(&route->lock);
	route->mode = R36_USB_DEVICE;
	platform_set_drvdata(pdev, route);
	ret = devm_add_action_or_reset(dev, r36_disconnect, route);
	if (ret)
		return ret;
	return device_create_file(dev, &dev_attr_mode);
}

static void r36_route_remove(struct platform_device *pdev)
{
	device_remove_file(&pdev->dev, &dev_attr_mode);
}

static const struct of_device_id r36_route_ids[] = {
	{ .compatible = "gameconsole,r36max2-usb-route" },
	{}
};

static struct platform_driver r36_route_driver = {
	.probe = r36_route_probe,
	.remove = r36_route_remove,
	.driver = {
		.name = "r36max2-usb-route",
		.of_match_table = r36_route_ids,
	},
};
builtin_platform_driver(r36_route_driver);
