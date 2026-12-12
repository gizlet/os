#include <linux/device.h>
#include <linux/gpio/consumer.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/of.h>
#include <linux/platform_device.h>
#include <linux/regulator/consumer.h>

struct r36_usb_route {
	struct gpio_desc *select;
	struct regulator *vbus;
	struct mutex lock;
	bool external;
};

static int r36_select(struct r36_usb_route *route, bool external)
{
	int ret;

	if (route->external == external)
		return 0;
	if (external) {
		gpiod_set_value_cansleep(route->select, 1);
		ret = regulator_enable(route->vbus);
		if (ret) {
			gpiod_set_value_cansleep(route->select, 0);
			return ret;
		}
	} else {
		ret = regulator_disable(route->vbus);
		if (ret)
			return ret;
		gpiod_set_value_cansleep(route->select, 0);
	}
	route->external = external;
	return 0;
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
	ret = r36_select(route, !wifi);
	return ret ? ret : (ssize_t)count;
}
static DEVICE_ATTR_WO(internal_wifi);

static void r36_disconnect(void *data)
{
	struct r36_usb_route *route = data;

	r36_select(route, false);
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
	platform_set_drvdata(pdev, route);
	ret = r36_select(route, true);
	if (ret)
		return ret;
	ret = devm_add_action_or_reset(dev, r36_disconnect, route);
	if (ret)
		return ret;
	return device_create_file(dev, &dev_attr_internal_wifi);
}

static void r36_route_remove(struct platform_device *pdev)
{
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
