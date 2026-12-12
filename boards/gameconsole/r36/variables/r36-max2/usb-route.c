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
	R36_USB_INTERNAL_WIFI = 0,
	R36_USB_EXTERNAL_HOST,
	R36_USB_EXTERNAL_DEVICE,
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
	case R36_USB_INTERNAL_WIFI:
		return "internal_wifi";
	case R36_USB_EXTERNAL_HOST:
		return "external_host";
	case R36_USB_EXTERNAL_DEVICE:
		return "external_device";
	}
	return "unknown";
}

static int r36_set_mode(struct r36_usb_route *route, enum r36_usb_mode target)
{
	bool want_select = target != R36_USB_INTERNAL_WIFI;
	bool want_vbus = target == R36_USB_EXTERNAL_HOST;
	bool prev_select = route->mode != R36_USB_INTERNAL_WIFI;
	int ret;

	if (route->mode == target && route->vbus_on == want_vbus)
		return 0;

	/* Always cut external 5V VBUS before changing the mux or entering device mode. */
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

	if (sysfs_streq(buf, "internal_wifi"))
		target = R36_USB_INTERNAL_WIFI;
	else if (sysfs_streq(buf, "external_host"))
		target = R36_USB_EXTERNAL_HOST;
	else if (sysfs_streq(buf, "external_device"))
		target = R36_USB_EXTERNAL_DEVICE;
	else
		return -EINVAL;

	guard(mutex)(&route->lock);
	ret = r36_set_mode(route, target);
	return ret ? ret : (ssize_t)count;
}
static DEVICE_ATTR_RW(mode);

static ssize_t internal_wifi_show(struct device *dev, struct device_attribute *attr, char *buf)
{
	struct r36_usb_route *route = dev_get_drvdata(dev);

	guard(mutex)(&route->lock);
	return sysfs_emit(buf, "%d\n", route->mode == R36_USB_INTERNAL_WIFI ? 1 : 0);
}

static ssize_t internal_wifi_store(struct device *dev, struct device_attribute *attr,
				   const char *buf, size_t count)
{
	struct r36_usb_route *route = dev_get_drvdata(dev);
	bool wifi;
	int ret = kstrtobool(buf, &wifi);

	if (ret)
		return ret;
	guard(mutex)(&route->lock);
	/* Prevent iwd drop-ins from taking the bus or re-enabling VBUS during USB device mode. */
	if (route->mode == R36_USB_EXTERNAL_DEVICE)
		return -EBUSY;
	ret = r36_set_mode(route, wifi ? R36_USB_INTERNAL_WIFI : R36_USB_EXTERNAL_HOST);
	return ret ? ret : (ssize_t)count;
}
static DEVICE_ATTR_RW(internal_wifi);

static void r36_disconnect(void *data)
{
	struct r36_usb_route *route = data;

	guard(mutex)(&route->lock);
	r36_set_mode(route, R36_USB_INTERNAL_WIFI);
}

static int r36_route_probe(struct platform_device *pdev)
{
	struct device *dev = &pdev->dev;
	struct r36_usb_route *route;
	int ret;

	route = devm_kzalloc(dev, sizeof(*route), GFP_KERNEL);
	if (!route)
		return -ENOMEM;
	route->select = devm_gpiod_get(dev, "select", GPIOD_OUT_LOW);
	if (IS_ERR(route->select))
		return dev_err_probe(dev, PTR_ERR(route->select), "USB select\n");
	route->vbus = devm_regulator_get(dev, "vbus");
	if (IS_ERR(route->vbus))
		return dev_err_probe(dev, PTR_ERR(route->vbus), "external VBUS\n");
	mutex_init(&route->lock);
	route->mode = R36_USB_INTERNAL_WIFI;
	platform_set_drvdata(pdev, route);
	/* Keep external VBUS off at probe until gizlet-usb-boot-guard verifies no host cable is attached. */
	ret = r36_set_mode(route, R36_USB_EXTERNAL_DEVICE);
	if (ret)
		return ret;
	ret = devm_add_action_or_reset(dev, r36_disconnect, route);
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

static void r36_route_remove(struct platform_device *pdev)
{
	device_remove_file(&pdev->dev, &dev_attr_mode);
	device_remove_file(&pdev->dev, &dev_attr_internal_wifi);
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
