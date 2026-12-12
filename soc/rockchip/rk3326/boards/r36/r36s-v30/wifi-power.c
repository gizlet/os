#include <linux/device.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/of.h>
#include <linux/platform_device.h>
#include <linux/regulator/consumer.h>

struct r36_wifi_power {
	struct regulator *wifi;
	struct mutex lock;
	bool enabled;
};

static int r36_wifi_set(struct r36_wifi_power *pwr, bool on)
{
	int ret;

	if (pwr->enabled == on)
		return 0;
	ret = on ? regulator_enable(pwr->wifi) : regulator_disable(pwr->wifi);
	if (!ret)
		pwr->enabled = on;
	return ret;
}

static ssize_t internal_wifi_show(struct device *dev, struct device_attribute *attr,
				  char *buf)
{
	struct r36_wifi_power *pwr = dev_get_drvdata(dev);

	guard(mutex)(&pwr->lock);
	return sysfs_emit(buf, "%d\n", pwr->enabled ? 1 : 0);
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
	ret = r36_wifi_set(pwr, on);
	return ret ? ret : (ssize_t)count;
}
static DEVICE_ATTR_RW(internal_wifi);

static void r36_wifi_disconnect(void *data)
{
	struct r36_wifi_power *pwr = data;

	guard(mutex)(&pwr->lock);
	r36_wifi_set(pwr, false);
}

static int r36_wifi_probe(struct platform_device *pdev)
{
	struct device *dev = &pdev->dev;
	struct r36_wifi_power *pwr;
	int ret;

	pwr = devm_kzalloc(dev, sizeof(*pwr), GFP_KERNEL);
	if (!pwr)
		return -ENOMEM;
	pwr->wifi = devm_regulator_get(dev, "wifi");
	if (IS_ERR(pwr->wifi))
		return dev_err_probe(dev, PTR_ERR(pwr->wifi), "internal Wi-Fi supply\n");
	mutex_init(&pwr->lock);
	platform_set_drvdata(pdev, pwr);
	ret = devm_add_action_or_reset(dev, r36_wifi_disconnect, pwr);
	if (ret)
		return ret;
	return device_create_file(dev, &dev_attr_internal_wifi);
}

static void r36_wifi_remove(struct platform_device *pdev)
{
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
