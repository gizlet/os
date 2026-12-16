// SPDX-License-Identifier: GPL-2.0-or-later
/*
 * TRIMUI Brick Pro (TG4040) unified GPIO + I2C Hall-effect joypad driver.
 *
 * Combines the board's 20 active-low GPIO buttons with its dual I2C3
 * Hall-effect analog stick controllers (left @ 0x29, right @ 0x28, 4-byte
 * big-endian 12-bit X/Y read from register 0xb0) into a single standard
 * evdev gamepad device so userspace input stacks (gizlet-device-input,
 * SDL2, raylib) see buttons and analog axes on one controller.
 */

#include <linux/device.h>
#include <linux/gpio/consumer.h>
#include <linux/i2c.h>
#include <linux/input.h>
#include <linux/kernel.h>
#include <linux/math64.h>
#include <linux/minmax.h>
#include <linux/module.h>
#include <linux/of.h>
#include <linux/platform_device.h>
#include <linux/property.h>
#include <linux/slab.h>

#define DRV_NAME			"trimui-i2c-joypad"

#define TRIMUI_DEFAULT_POLL_MS		16
#define TRIMUI_DEFAULT_STICK_REG	0xb0
#define TRIMUI_DEFAULT_ABS_MIN		1450
#define TRIMUI_DEFAULT_ABS_MAX		2750
#define TRIMUI_DEFAULT_ABS_CENTER	2048
#define TRIMUI_DEFAULT_DEADZONE_PCT	10

#define TRIMUI_ADC_MAX			4095
#define TRIMUI_AXIS_RANGE		32760
#define TRIMUI_AXIS_FUZZ		128

struct trimui_button {
	struct gpio_desc *gpiod;
	u32 code;
};

struct trimui_joypad {
	struct device *dev;
	struct input_dev *input;
	struct i2c_client *left_stick;
	struct i2c_client *right_stick;
	u8 stick_reg;
	int abs_min;
	int abs_max;
	int abs_center;
	s64 deadzone_sq;
	unsigned int num_buttons;
	struct trimui_button buttons[];
};

static void trimui_joypad_put_i2c_client(void *data)
{
	struct i2c_client *client = data;

	put_device(&client->dev);
}

static int trimui_joypad_get_stick(struct device *dev, const char *prop,
				   struct i2c_client **out)
{
	struct device_node *np;
	struct i2c_client *client;
	int ret;

	np = of_parse_phandle(dev->of_node, prop, 0);
	if (!np) {
		*out = NULL;
		return 0;
	}

	client = of_find_i2c_device_by_node(np);
	of_node_put(np);
	if (!client)
		return -EPROBE_DEFER;

	ret = devm_add_action_or_reset(dev, trimui_joypad_put_i2c_client, client);
	if (ret)
		return ret;

	*out = client;
	return 0;
}

static int trimui_joypad_scale_axis(const struct trimui_joypad *jp, int raw)
{
	s64 scaled;
	int span;

	raw = clamp(raw, 0, TRIMUI_ADC_MAX);
	if (raw > jp->abs_center) {
		span = jp->abs_max - jp->abs_center;
		if (span <= 0)
			return 0;
		scaled = (s64)(raw - jp->abs_center) * TRIMUI_AXIS_RANGE;
		return clamp((int)div_s64(scaled, span), 0, TRIMUI_AXIS_RANGE);
	}
	if (raw < jp->abs_center) {
		span = jp->abs_center - jp->abs_min;
		if (span <= 0)
			return 0;
		scaled = (s64)(raw - jp->abs_center) * TRIMUI_AXIS_RANGE;
		return clamp((int)div_s64(scaled, span), -TRIMUI_AXIS_RANGE, 0);
	}
	return 0;
}

static void trimui_joypad_poll_stick(struct trimui_joypad *jp,
				     struct i2c_client *client,
				     unsigned int abs_x, unsigned int abs_y)
{
	u8 reg = jp->stick_reg;
	u8 buf[4];
	struct i2c_msg msgs[2] = {
		{
			.addr = client->addr,
			.flags = 0,
			.len = 1,
			.buf = &reg,
		},
		{
			.addr = client->addr,
			.flags = I2C_M_RD,
			.len = sizeof(buf),
			.buf = buf,
		},
	};
	int ret, raw_x, raw_y, x, y;
	s64 mag_sq;

	ret = i2c_transfer(client->adapter, msgs, ARRAY_SIZE(msgs));
	if (ret != ARRAY_SIZE(msgs))
		return;

	raw_x = ((int)buf[0] << 8) | buf[1];
	raw_y = ((int)buf[2] << 8) | buf[3];

	x = trimui_joypad_scale_axis(jp, raw_x);
	y = trimui_joypad_scale_axis(jp, raw_y);

	mag_sq = (s64)x * x + (s64)y * y;
	if (mag_sq < jp->deadzone_sq) {
		x = 0;
		y = 0;
	}

	/* Brick Pro Hall sticks report inverted polarity relative to evdev. */
	input_report_abs(jp->input, abs_x, -x);
	input_report_abs(jp->input, abs_y, -y);
}

static void trimui_joypad_poll(struct input_dev *input)
{
	struct trimui_joypad *jp = input_get_drvdata(input);
	unsigned int i;

	for (i = 0; i < jp->num_buttons; i++) {
		int state = gpiod_get_value_cansleep(jp->buttons[i].gpiod);

		if (state >= 0)
			input_report_key(input, jp->buttons[i].code, state);
	}

	if (jp->left_stick)
		trimui_joypad_poll_stick(jp, jp->left_stick, ABS_X, ABS_Y);
	if (jp->right_stick)
		trimui_joypad_poll_stick(jp, jp->right_stick, ABS_RX, ABS_RY);

	input_sync(input);
}

static int trimui_joypad_probe(struct platform_device *pdev)
{
	struct device *dev = &pdev->dev;
	struct trimui_joypad *jp;
	struct input_dev *input;
	struct fwnode_handle *child;
	const char *label = "TRIMUI Brick Pro Gamepad";
	u32 poll_interval = TRIMUI_DEFAULT_POLL_MS;
	u32 stick_reg = TRIMUI_DEFAULT_STICK_REG;
	u32 abs_min = TRIMUI_DEFAULT_ABS_MIN;
	u32 abs_max = TRIMUI_DEFAULT_ABS_MAX;
	u32 abs_center = TRIMUI_DEFAULT_ABS_CENTER;
	u32 deadzone_pct = TRIMUI_DEFAULT_DEADZONE_PCT;
	unsigned int count, idx = 0;
	s64 dz;
	int ret;

	count = device_get_child_node_count(dev);
	jp = devm_kzalloc(dev, struct_size(jp, buttons, count), GFP_KERNEL);
	if (!jp)
		return -ENOMEM;

	jp->dev = dev;
	jp->num_buttons = count;

	ret = trimui_joypad_get_stick(dev, "trimui,left-stick", &jp->left_stick);
	if (ret)
		return dev_err_probe(dev, ret, "failed to acquire left stick\n");

	ret = trimui_joypad_get_stick(dev, "trimui,right-stick", &jp->right_stick);
	if (ret)
		return dev_err_probe(dev, ret, "failed to acquire right stick\n");

	device_property_read_string(dev, "label", &label);
	device_property_read_u32(dev, "poll-interval", &poll_interval);
	device_property_read_u32(dev, "trimui,stick-reg", &stick_reg);
	device_property_read_u32(dev, "trimui,abs-min", &abs_min);
	device_property_read_u32(dev, "trimui,abs-max", &abs_max);
	device_property_read_u32(dev, "trimui,abs-center", &abs_center);
	device_property_read_u32(dev, "trimui,deadzone-percent", &deadzone_pct);

	jp->stick_reg = stick_reg & 0xff;
	jp->abs_min = abs_min;
	jp->abs_max = abs_max;
	jp->abs_center = abs_center;
	dz = (s64)TRIMUI_AXIS_RANGE * min(deadzone_pct, 50U) / 100;
	jp->deadzone_sq = dz * dz;

	input = devm_input_allocate_device(dev);
	if (!input)
		return -ENOMEM;

	jp->input = input;
	input_set_drvdata(input, jp);

	input->name = label;
	input->phys = DRV_NAME "/input0";
	input->id.bustype = BUS_HOST;
	input->id.vendor = 0x0001;
	input->id.product = 0x4040;
	input->id.version = 0x0100;

	device_for_each_child_node(dev, child) {
		const char *btn_label = NULL;
		struct trimui_button *btn = &jp->buttons[idx];

		ret = fwnode_property_read_u32(child, "linux,code", &btn->code);
		if (ret) {
			fwnode_handle_put(child);
			return dev_err_probe(dev, ret, "button missing linux,code\n");
		}
		fwnode_property_read_string(child, "label", &btn_label);
		btn->gpiod = devm_fwnode_gpiod_get(dev, child, NULL, GPIOD_IN,
						   btn_label ?: DRV_NAME);
		if (IS_ERR(btn->gpiod)) {
			ret = PTR_ERR(btn->gpiod);
			fwnode_handle_put(child);
			return dev_err_probe(dev, ret, "failed to get button gpio\n");
		}
		input_set_capability(input, EV_KEY, btn->code);
		idx++;
	}

	if (jp->left_stick) {
		input_set_abs_params(input, ABS_X, -TRIMUI_AXIS_RANGE,
				     TRIMUI_AXIS_RANGE, TRIMUI_AXIS_FUZZ, 0);
		input_set_abs_params(input, ABS_Y, -TRIMUI_AXIS_RANGE,
				     TRIMUI_AXIS_RANGE, TRIMUI_AXIS_FUZZ, 0);
	}
	if (jp->right_stick) {
		input_set_abs_params(input, ABS_RX, -TRIMUI_AXIS_RANGE,
				     TRIMUI_AXIS_RANGE, TRIMUI_AXIS_FUZZ, 0);
		input_set_abs_params(input, ABS_RY, -TRIMUI_AXIS_RANGE,
				     TRIMUI_AXIS_RANGE, TRIMUI_AXIS_FUZZ, 0);
	}

	ret = input_setup_polling(input, trimui_joypad_poll);
	if (ret)
		return dev_err_probe(dev, ret, "failed to set up polling\n");

	input_set_poll_interval(input, poll_interval);
	input_set_min_poll_interval(input, 8);
	input_set_max_poll_interval(input, 100);

	ret = input_register_device(input);
	if (ret)
		return dev_err_probe(dev, ret, "failed to register input device\n");

	return 0;
}

static const struct of_device_id trimui_joypad_of_match[] = {
	{ .compatible = "trimui,brick-pro-joypad" },
	{ }
};
MODULE_DEVICE_TABLE(of, trimui_joypad_of_match);

static struct platform_driver trimui_joypad_driver = {
	.driver = {
		.name = DRV_NAME,
		.of_match_table = trimui_joypad_of_match,
	},
	.probe = trimui_joypad_probe,
};
module_platform_driver(trimui_joypad_driver);

MODULE_DESCRIPTION("TRIMUI Brick Pro GPIO + I2C Hall-effect joypad driver");
MODULE_LICENSE("GPL");
