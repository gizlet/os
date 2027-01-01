// SPDX-License-Identifier: GPL-2.0-or-later
/*
 * Anbernic H700 (RG40XX H, RG40XX V, RG CubeXX) CH32V003 joystick RGB ring
 * serdev multicolor LED driver.
 *
 * Drives the companion CH32V003 microcontroller attached to Allwinner H700
 * UART5 (115200 8N1 raw) with power-enable GPIO (PI7) and exposes each
 * DT-declared ring as a standard Linux multicolor LED class device
 * (e.g. rgb:gamepad-right, rgb:gamepad-left, or rgb:gamepad).
 *
 * Protocol frames (wrapping 8-bit additive checksum in the last byte):
 * - Solid (51 B):     [0x01, brightness, (R, G, B) * 16, checksum]
 * - Breathing (51 B): [0x03, brightness, (R, G, B) * 16, checksum]
 * - Cycle (6 B):      [0x05, brightness, 0x01, 0x01, speed, checksum]
 * - Rainbow (6 B):    [0x06, brightness, 0x01, 0x01, speed, checksum]
 */

#include <linux/delay.h>
#include <linux/device.h>
#include <linux/err.h>
#include <linux/gpio/consumer.h>
#include <linux/jiffies.h>
#include <linux/kernel.h>
#include <linux/kstrtox.h>
#include <linux/led-class-multicolor.h>
#include <linux/leds.h>
#include <linux/minmax.h>
#include <linux/mod_devicetable.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/overflow.h>
#include <linux/pm.h>
#include <linux/property.h>
#include <linux/serdev.h>
#include <linux/slab.h>
#include <linux/spinlock.h>
#include <linux/string.h>
#include <linux/sysfs.h>
#include <linux/workqueue.h>

#define DRV_NAME			"leds-anbernic-h700"
#define ANBERNIC_RGB_BAUDRATE		115200
#define ANBERNIC_RGB_COALESCE_MS	2
#define ANBERNIC_RGB_POWER_UP_MS	100
#define ANBERNIC_RGB_COLD_RETRY_MS	25
#define ANBERNIC_RGB_TX_TIMEOUT_MS	200

/* GIZLET_ANBERNIC_RGB_LOGIC_BEGIN */
#define ANBERNIC_RGB_NUM_LEDS		16
#define ANBERNIC_RGB_MAX_ZONES		16
#define ANBERNIC_RGB_FRAME_LONG_LEN	51
#define ANBERNIC_RGB_FRAME_SHORT_LEN	6
#define ANBERNIC_RGB_DEFAULT_SPEED	64

#define ANBERNIC_RGB_CMD_SOLID		1
#define ANBERNIC_RGB_CMD_BREATHING	3
#define ANBERNIC_RGB_CMD_CYCLE		5
#define ANBERNIC_RGB_CMD_RAINBOW	6

enum anbernic_rgb_effect {
	ANBERNIC_RGB_EFFECT_SOLID = 0,
	ANBERNIC_RGB_EFFECT_BREATHING,
	ANBERNIC_RGB_EFFECT_CYCLE,
	ANBERNIC_RGB_EFFECT_RAINBOW,
};

struct anbernic_rgb_zone_state {
	u8 start;
	u8 count;
	u8 brightness;
	u8 r;
	u8 g;
	u8 b;
};

static u8 anbernic_rgb_checksum(const u8 *buf, size_t len)
{
	u8 sum = 0;
	size_t i;

	for (i = 0; i < len; i++)
		sum = (u8)(sum + buf[i]);
	return sum;
}

static bool anbernic_rgb_zone_range_valid(u32 start, u32 count, u16 *used_mask)
{
	u16 mask = 0;
	u32 i;

	if (count == 0 || start >= ANBERNIC_RGB_NUM_LEDS ||
	    count > ANBERNIC_RGB_NUM_LEDS - start)
		return false;

	for (i = start; i < start + count; i++)
		mask |= (u16)(1U << i);

	if (*used_mask & mask)
		return false;

	*used_mask |= mask;
	return true;
}

static u8 anbernic_rgb_scale_channel(u8 eff_val, u8 global_bri)
{
	unsigned int scaled;

	if (global_bri == 0)
		return 0;

	scaled = ((unsigned int)eff_val * 255U + ((unsigned int)global_bri / 2U)) /
		 (unsigned int)global_bri;
	return scaled > 255U ? 255U : (u8)scaled;
}

static void anbernic_rgb_build_off_frame(u8 out[ANBERNIC_RGB_FRAME_LONG_LEN])
{
	memset(out, 0, ANBERNIC_RGB_FRAME_LONG_LEN);
	out[0] = ANBERNIC_RGB_CMD_SOLID;
	out[1] = 0;
	out[ANBERNIC_RGB_FRAME_LONG_LEN - 1] =
		anbernic_rgb_checksum(out, ANBERNIC_RGB_FRAME_LONG_LEN - 1);
}

/*
 * Encodes the current multi-zone LED state and autonomous effect into a
 * CH32V003 UART frame. Returns 0 when all zones are dark (caller should send
 * an off frame and cut PI7 power), or the encoded frame length (6 or 51).
 */
static size_t anbernic_rgb_encode_frame(
	const struct anbernic_rgb_zone_state *zones,
	unsigned int num_zones,
	enum anbernic_rgb_effect effect,
	u8 speed,
	u8 out[ANBERNIC_RGB_FRAME_LONG_LEN])
{
	u8 global_bri = 0;
	unsigned int z;

	for (z = 0; z < num_zones; z++) {
		if (zones[z].brightness > global_bri)
			global_bri = zones[z].brightness;
	}

	if (global_bri == 0)
		return 0;

	if (effect == ANBERNIC_RGB_EFFECT_CYCLE ||
	    effect == ANBERNIC_RGB_EFFECT_RAINBOW) {
		out[0] = effect == ANBERNIC_RGB_EFFECT_CYCLE ?
			ANBERNIC_RGB_CMD_CYCLE : ANBERNIC_RGB_CMD_RAINBOW;
		out[1] = global_bri;
		out[2] = 1;
		out[3] = 1;
		out[4] = speed;
		out[5] = anbernic_rgb_checksum(out, 5);
		return ANBERNIC_RGB_FRAME_SHORT_LEN;
	}

	memset(out, 0, ANBERNIC_RGB_FRAME_LONG_LEN);
	out[0] = effect == ANBERNIC_RGB_EFFECT_BREATHING ?
		ANBERNIC_RGB_CMD_BREATHING : ANBERNIC_RGB_CMD_SOLID;
	out[1] = global_bri;

	for (z = 0; z < num_zones; z++) {
		u8 r, g, b;
		unsigned int i;

		if (zones[z].brightness == 0)
			continue;

		r = anbernic_rgb_scale_channel(zones[z].r, global_bri);
		g = anbernic_rgb_scale_channel(zones[z].g, global_bri);
		b = anbernic_rgb_scale_channel(zones[z].b, global_bri);

		for (i = zones[z].start;
		     i < (unsigned int)zones[z].start + zones[z].count &&
		     i < ANBERNIC_RGB_NUM_LEDS;
		     i++) {
			size_t off = 2 + (size_t)i * 3;

			out[off] = r;
			out[off + 1] = g;
			out[off + 2] = b;
		}
	}

	out[ANBERNIC_RGB_FRAME_LONG_LEN - 1] =
		anbernic_rgb_checksum(out, ANBERNIC_RGB_FRAME_LONG_LEN - 1);
	return ANBERNIC_RGB_FRAME_LONG_LEN;
}

static const char *anbernic_rgb_effect_name(enum anbernic_rgb_effect effect)
{
	switch (effect) {
	case ANBERNIC_RGB_EFFECT_BREATHING:
		return "breathing";
	case ANBERNIC_RGB_EFFECT_CYCLE:
		return "cycle";
	case ANBERNIC_RGB_EFFECT_RAINBOW:
		return "rainbow";
	case ANBERNIC_RGB_EFFECT_SOLID:
	default:
		return "solid";
	}
}

static bool anbernic_rgb_parse_effect(const char *s,
				      enum anbernic_rgb_effect *out)
{
	size_t len;

	if (!s)
		return false;

	len = strlen(s);
	while (len > 0 && (s[len - 1] == '\n' || s[len - 1] == '\r' ||
			   s[len - 1] == ' ' || s[len - 1] == '\t'))
		len--;

	if (len == 5 && memcmp(s, "solid", 5) == 0) {
		*out = ANBERNIC_RGB_EFFECT_SOLID;
		return true;
	}
	if (len == 9 && memcmp(s, "breathing", 9) == 0) {
		*out = ANBERNIC_RGB_EFFECT_BREATHING;
		return true;
	}
	if (len == 5 && memcmp(s, "cycle", 5) == 0) {
		*out = ANBERNIC_RGB_EFFECT_CYCLE;
		return true;
	}
	if (len == 7 && memcmp(s, "rainbow", 7) == 0) {
		*out = ANBERNIC_RGB_EFFECT_RAINBOW;
		return true;
	}
	return false;
}
/* GIZLET_ANBERNIC_RGB_LOGIC_END */

struct anbernic_rgb;

struct anbernic_rgb_zone {
	struct anbernic_rgb *priv;
	struct led_classdev_mc mc_cdev;
	struct mc_subled subleds[3];
	struct anbernic_rgb_zone_state state;
};

struct anbernic_rgb {
	struct serdev_device *serdev;
	struct gpio_desc *enable_gpiod;

	spinlock_t state_lock;
	enum anbernic_rgb_effect effect;
	u8 effect_speed;
	bool closing;

	struct mutex tx_lock;
	bool powered;
	struct delayed_work tx_work;

	unsigned int num_zones;
	struct anbernic_rgb_zone zones[];
};

static bool anbernic_rgb_snapshot(struct anbernic_rgb *priv,
				  struct anbernic_rgb_zone_state *zones_out,
				  enum anbernic_rgb_effect *effect_out,
				  u8 *speed_out)
{
	unsigned long flags;
	unsigned int i;
	bool closing;

	spin_lock_irqsave(&priv->state_lock, flags);
	for (i = 0; i < priv->num_zones; i++)
		zones_out[i] = priv->zones[i].state;
	*effect_out = priv->effect;
	*speed_out = priv->effect_speed;
	closing = priv->closing;
	spin_unlock_irqrestore(&priv->state_lock, flags);
	return closing;
}

static bool anbernic_rgb_any_lit(struct anbernic_rgb *priv)
{
	unsigned long flags;
	unsigned int i;
	bool lit = false;

	spin_lock_irqsave(&priv->state_lock, flags);
	for (i = 0; i < priv->num_zones; i++) {
		if (priv->zones[i].state.brightness > 0) {
			lit = true;
			break;
		}
	}
	spin_unlock_irqrestore(&priv->state_lock, flags);
	return lit;
}

static int anbernic_rgb_write_frame(struct anbernic_rgb *priv,
				    const u8 *frame, size_t len)
{
	ssize_t ret;

	ret = serdev_device_write(priv->serdev, frame, len,
				  msecs_to_jiffies(ANBERNIC_RGB_TX_TIMEOUT_MS));
	if (ret < 0)
		return (int)ret;
	if ((size_t)ret != len)
		return -EIO;

	serdev_device_wait_until_sent(priv->serdev,
				      msecs_to_jiffies(ANBERNIC_RGB_TX_TIMEOUT_MS));
	return 0;
}

static void anbernic_rgb_power_off_locked(struct anbernic_rgb *priv)
{
	u8 off_frame[ANBERNIC_RGB_FRAME_LONG_LEN];

	if (priv->powered) {
		anbernic_rgb_build_off_frame(off_frame);
		(void)anbernic_rgb_write_frame(priv, off_frame, sizeof(off_frame));
	}
	gpiod_set_value_cansleep(priv->enable_gpiod, 0);
	priv->powered = false;
}

static void anbernic_rgb_tx_work(struct work_struct *work)
{
	struct anbernic_rgb *priv =
		container_of(work, struct anbernic_rgb, tx_work.work);
	struct anbernic_rgb_zone_state snap[ANBERNIC_RGB_MAX_ZONES];
	u8 frame[ANBERNIC_RGB_FRAME_LONG_LEN];
	enum anbernic_rgb_effect effect;
	u8 speed;
	size_t len;
	int ret;

	mutex_lock(&priv->tx_lock);

	if (anbernic_rgb_snapshot(priv, snap, &effect, &speed)) {
		anbernic_rgb_power_off_locked(priv);
		mutex_unlock(&priv->tx_lock);
		return;
	}
	len = anbernic_rgb_encode_frame(snap, priv->num_zones, effect, speed, frame);
	if (len == 0) {
		anbernic_rgb_power_off_locked(priv);
		mutex_unlock(&priv->tx_lock);
		return;
	}

	if (!priv->powered) {
		gpiod_set_value_cansleep(priv->enable_gpiod, 1);
		priv->powered = true;
		msleep(ANBERNIC_RGB_POWER_UP_MS);

		/* Re-snapshot in case state changed or suspend began while booting. */
		if (anbernic_rgb_snapshot(priv, snap, &effect, &speed)) {
			anbernic_rgb_power_off_locked(priv);
			mutex_unlock(&priv->tx_lock);
			return;
		}
		len = anbernic_rgb_encode_frame(snap, priv->num_zones,
						effect, speed, frame);
		if (len == 0) {
			anbernic_rgb_power_off_locked(priv);
			mutex_unlock(&priv->tx_lock);
			return;
		}

		ret = anbernic_rgb_write_frame(priv, frame, len);
		if (ret)
			dev_warn_ratelimited(&priv->serdev->dev,
					     "cold-boot RGB frame write failed: %d\n",
					     ret);

		msleep(ANBERNIC_RGB_COLD_RETRY_MS);

		/* Re-send once on cold power-up using the latest state. */
		if (anbernic_rgb_snapshot(priv, snap, &effect, &speed)) {
			anbernic_rgb_power_off_locked(priv);
			mutex_unlock(&priv->tx_lock);
			return;
		}
		len = anbernic_rgb_encode_frame(snap, priv->num_zones,
						effect, speed, frame);
		if (len == 0) {
			anbernic_rgb_power_off_locked(priv);
			mutex_unlock(&priv->tx_lock);
			return;
		}
	}

	ret = anbernic_rgb_write_frame(priv, frame, len);
	if (ret)
		dev_warn_ratelimited(&priv->serdev->dev,
				     "RGB frame write failed: %d\n", ret);

	mutex_unlock(&priv->tx_lock);
}

static void anbernic_rgb_schedule_locked(struct anbernic_rgb *priv)
{
	if (!priv->closing)
		mod_delayed_work(system_wq, &priv->tx_work,
				 msecs_to_jiffies(ANBERNIC_RGB_COALESCE_MS));
}

static void anbernic_rgb_brightness_set(struct led_classdev *cdev,
					enum led_brightness brightness)
{
	struct led_classdev_mc *mc_cdev = lcdev_to_mccdev(cdev);
	struct anbernic_rgb_zone *zone =
		container_of(mc_cdev, struct anbernic_rgb_zone, mc_cdev);
	struct anbernic_rgb *priv = zone->priv;
	unsigned long flags;

	led_mc_calc_color_components(mc_cdev, brightness);

	spin_lock_irqsave(&priv->state_lock, flags);
	zone->state.brightness = min_t(unsigned int, brightness, 255);
	zone->state.r = min_t(unsigned int, mc_cdev->subled_info[0].brightness, 255);
	zone->state.g = min_t(unsigned int, mc_cdev->subled_info[1].brightness, 255);
	zone->state.b = min_t(unsigned int, mc_cdev->subled_info[2].brightness, 255);
	/* Any direct brightness write returns the MCU to direct solid control. */
	priv->effect = ANBERNIC_RGB_EFFECT_SOLID;
	anbernic_rgb_schedule_locked(priv);
	spin_unlock_irqrestore(&priv->state_lock, flags);
}

static ssize_t effect_show(struct device *dev, struct device_attribute *attr,
			   char *buf)
{
	struct anbernic_rgb *priv = dev_get_drvdata(dev);
	enum anbernic_rgb_effect effect;
	unsigned long flags;

	spin_lock_irqsave(&priv->state_lock, flags);
	effect = priv->effect;
	spin_unlock_irqrestore(&priv->state_lock, flags);

	return sysfs_emit(buf, "%s\n", anbernic_rgb_effect_name(effect));
}

static ssize_t effect_store(struct device *dev, struct device_attribute *attr,
			    const char *buf, size_t count)
{
	struct anbernic_rgb *priv = dev_get_drvdata(dev);
	enum anbernic_rgb_effect effect;
	unsigned long flags;

	if (!anbernic_rgb_parse_effect(buf, &effect))
		return -EINVAL;

	spin_lock_irqsave(&priv->state_lock, flags);
	priv->effect = effect;
	anbernic_rgb_schedule_locked(priv);
	spin_unlock_irqrestore(&priv->state_lock, flags);

	return count;
}
static DEVICE_ATTR_RW(effect);

static ssize_t effect_speed_show(struct device *dev,
				 struct device_attribute *attr, char *buf)
{
	struct anbernic_rgb *priv = dev_get_drvdata(dev);
	unsigned long flags;
	u8 speed;

	spin_lock_irqsave(&priv->state_lock, flags);
	speed = priv->effect_speed;
	spin_unlock_irqrestore(&priv->state_lock, flags);

	return sysfs_emit(buf, "%u\n", speed);
}

static ssize_t effect_speed_store(struct device *dev,
				  struct device_attribute *attr,
				  const char *buf, size_t count)
{
	struct anbernic_rgb *priv = dev_get_drvdata(dev);
	unsigned long flags;
	u8 speed;
	int ret;

	ret = kstrtou8(buf, 0, &speed);
	if (ret)
		return ret;

	spin_lock_irqsave(&priv->state_lock, flags);
	priv->effect_speed = speed;
	if (priv->effect == ANBERNIC_RGB_EFFECT_CYCLE ||
	    priv->effect == ANBERNIC_RGB_EFFECT_RAINBOW)
		anbernic_rgb_schedule_locked(priv);
	spin_unlock_irqrestore(&priv->state_lock, flags);

	return count;
}
static DEVICE_ATTR_RW(effect_speed);

static struct attribute *anbernic_rgb_attrs[] = {
	&dev_attr_effect.attr,
	&dev_attr_effect_speed.attr,
	NULL,
};
ATTRIBUTE_GROUPS(anbernic_rgb);

static void anbernic_rgb_quiesce(struct anbernic_rgb *priv)
{
	unsigned long flags;

	spin_lock_irqsave(&priv->state_lock, flags);
	priv->closing = true;
	spin_unlock_irqrestore(&priv->state_lock, flags);

	cancel_delayed_work_sync(&priv->tx_work);

	mutex_lock(&priv->tx_lock);
	anbernic_rgb_power_off_locked(priv);
	mutex_unlock(&priv->tx_lock);
}

static void anbernic_rgb_devm_quiesce(void *data)
{
	anbernic_rgb_quiesce(data);
}

static const struct serdev_device_ops anbernic_rgb_serdev_ops = {
	.write_wakeup = serdev_device_write_wakeup,
};

static int anbernic_rgb_probe(struct serdev_device *serdev)
{
	struct device *dev = &serdev->dev;
	struct fwnode_handle *child;
	struct anbernic_rgb *priv;
	unsigned int num_zones;
	u16 used_mask = 0;
	unsigned int idx = 0;
	int ret;

	num_zones = device_get_child_node_count(dev);
	if (num_zones == 0 || num_zones > ANBERNIC_RGB_MAX_ZONES)
		return dev_err_probe(dev, -EINVAL,
				     "expected 1..%u LED zones, got %u\n",
				     ANBERNIC_RGB_MAX_ZONES, num_zones);

	priv = devm_kzalloc(dev, struct_size(priv, zones, num_zones), GFP_KERNEL);
	if (!priv)
		return -ENOMEM;

	priv->serdev = serdev;
	priv->num_zones = num_zones;
	priv->effect = ANBERNIC_RGB_EFFECT_SOLID;
	priv->effect_speed = ANBERNIC_RGB_DEFAULT_SPEED;
	spin_lock_init(&priv->state_lock);
	mutex_init(&priv->tx_lock);
	INIT_DELAYED_WORK(&priv->tx_work, anbernic_rgb_tx_work);

	serdev_device_set_drvdata(serdev, priv);

	priv->enable_gpiod = devm_gpiod_get(dev, "enable", GPIOD_OUT_LOW);
	if (IS_ERR(priv->enable_gpiod))
		return dev_err_probe(dev, PTR_ERR(priv->enable_gpiod),
				     "failed to request enable-gpios\n");

	serdev_device_set_client_ops(serdev, &anbernic_rgb_serdev_ops);
	ret = devm_serdev_device_open(dev, serdev);
	if (ret)
		return dev_err_probe(dev, ret, "failed to open UART5 serdev\n");

	serdev_device_set_baudrate(serdev, ANBERNIC_RGB_BAUDRATE);
	serdev_device_set_flow_control(serdev, false);
	ret = serdev_device_set_parity(serdev, SERDEV_PARITY_NONE);
	if (ret)
		return dev_err_probe(dev, ret, "failed to configure 8N1 parity\n");

	/*
	 * Register quiesce BEFORE LED classdevs so devm LIFO teardown
	 * unregisters all LEDs first, then cancels tx_work and cuts PI7
	 * while UART5 serdev is still open.
	 */
	ret = devm_add_action_or_reset(dev, anbernic_rgb_devm_quiesce, priv);
	if (ret)
		return ret;

	device_for_each_child_node(dev, child) {
		struct anbernic_rgb_zone *zone = &priv->zones[idx];
		struct led_init_data init_data = {
			.fwnode = child,
		};
		u32 reg[2];

		ret = fwnode_property_read_u32_array(child, "reg", reg, 2);
		if (ret) {
			fwnode_handle_put(child);
			return dev_err_probe(dev, ret,
					     "LED child missing reg = <start count>\n");
		}
		if (!anbernic_rgb_zone_range_valid(reg[0], reg[1], &used_mask)) {
			fwnode_handle_put(child);
			return dev_err_probe(dev, -EINVAL,
					     "invalid or overlapping LED range <%u %u>\n",
					     reg[0], reg[1]);
		}

		zone->priv = priv;
		zone->state.start = (u8)reg[0];
		zone->state.count = (u8)reg[1];

		zone->subleds[0].color_index = LED_COLOR_ID_RED;
		zone->subleds[0].intensity = 255;
		zone->subleds[1].color_index = LED_COLOR_ID_GREEN;
		zone->subleds[1].intensity = 255;
		zone->subleds[2].color_index = LED_COLOR_ID_BLUE;
		zone->subleds[2].intensity = 255;

		zone->mc_cdev.num_colors = 3;
		zone->mc_cdev.subled_info = zone->subleds;
		zone->mc_cdev.led_cdev.max_brightness = 255;
		zone->mc_cdev.led_cdev.brightness = 0;
		zone->mc_cdev.led_cdev.brightness_set = anbernic_rgb_brightness_set;

		ret = devm_led_classdev_multicolor_register_ext(
			dev, &zone->mc_cdev, &init_data);
		if (ret) {
			fwnode_handle_put(child);
			return dev_err_probe(dev, ret,
					     "failed to register multicolor LED zone %u\n",
					     idx);
		}
		idx++;
	}

	return 0;
}

static void anbernic_rgb_shutdown(struct device *dev)
{
	struct anbernic_rgb *priv = dev_get_drvdata(dev);

	if (priv)
		anbernic_rgb_quiesce(priv);
}

static int anbernic_rgb_suspend(struct device *dev)
{
	struct anbernic_rgb *priv = dev_get_drvdata(dev);

	anbernic_rgb_quiesce(priv);
	return 0;
}

static int anbernic_rgb_resume(struct device *dev)
{
	struct anbernic_rgb *priv = dev_get_drvdata(dev);
	unsigned long flags;
	bool lit;

	spin_lock_irqsave(&priv->state_lock, flags);
	priv->closing = false;
	spin_unlock_irqrestore(&priv->state_lock, flags);

	lit = anbernic_rgb_any_lit(priv);
	if (lit) {
		spin_lock_irqsave(&priv->state_lock, flags);
		anbernic_rgb_schedule_locked(priv);
		spin_unlock_irqrestore(&priv->state_lock, flags);
	}
	return 0;
}

static DEFINE_SIMPLE_DEV_PM_OPS(anbernic_rgb_pm_ops,
				anbernic_rgb_suspend, anbernic_rgb_resume);

static const struct of_device_id anbernic_rgb_of_match[] = {
	{ .compatible = "anbernic,h700-rgb-leds" },
	{ /* sentinel */ }
};
MODULE_DEVICE_TABLE(of, anbernic_rgb_of_match);

static struct serdev_device_driver anbernic_rgb_driver = {
	.probe = anbernic_rgb_probe,
	.driver = {
		.name = DRV_NAME,
		.of_match_table = anbernic_rgb_of_match,
		.pm = pm_sleep_ptr(&anbernic_rgb_pm_ops),
		.dev_groups = anbernic_rgb_groups,
		.shutdown = anbernic_rgb_shutdown,
	},
};
module_serdev_device_driver(anbernic_rgb_driver);

MODULE_AUTHOR("Gizlet OS <os@gizlet.io>");
MODULE_DESCRIPTION("Anbernic H700 CH32V003 joystick RGB serdev multicolor LED driver");
MODULE_LICENSE("GPL");
