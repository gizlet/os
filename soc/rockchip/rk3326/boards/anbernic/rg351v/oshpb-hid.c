// SPDX-License-Identifier: GPL-2.0-only
/*
 * Built-in USB HID gamepad driver for the Anbernic RG351V's internal
 * OpenSimHardware OSH PB Controller (1209:3100).
 *
 * The RG351V connects its front buttons, D-pad, and single left analog stick
 * through an internal USB hub presenting VID:PID 1209:3100. Linux's generic
 * hid-input driver maps that descriptor to legacy BTN_TRIGGER..BTN_BASE6 codes
 * with inverted axes, which Gizlet's evdev consumer and standard gamepads do
 * not recognize. This board-scoped driver registers only when booting an
 * "anbernic,rg351v" device tree and translates Report ID 1 into standard Linux
 * gamepad codes (BTN_EAST/SOUTH/NORTH/WEST, BTN_TL/TR/TL2/TR2, BTN_SELECT,
 * BTN_START, BTN_MODE for the front F key, BTN_THUMBL, BTN_DPAD_*, ABS_X/Y)
 * plus optional PWM rumble via the board's "anbernic,rg351v-oshpb-joypad" node.
 */

#include <linux/bitops.h>
#include <linux/hid.h>
#include <linux/input.h>
#include <linux/kernel.h>
#include <linux/module.h>
#include <linux/of.h>
#include <linux/pwm.h>
#include <linux/slab.h>
#include <linux/workqueue.h>

#define USB_VENDOR_ID_OSHPB	0x1209
#define USB_DEVICE_ID_OSHPB	0x3100

#define OSHPB_REPORT_ID		0x01
#define OSHPB_REPORT_SIZE	25

#define OSHPB_AXIS_CENTER	2048
#define OSHPB_AXIS_RANGE	1536
#define OSHPB_AXIS_DEADZONE	64
#define OSHPB_AXIS_FUZZ		16
#define OSHPB_AXIS_FLAT		32

struct oshpb_button_map {
	u8 bit;
	u16 code;
};

static const struct oshpb_button_map rg351v_buttons[] = {
	{  0, BTN_EAST },	/* A */
	{  1, BTN_SOUTH },	/* B */
	{  2, BTN_NORTH },	/* X */
	{  3, BTN_WEST },	/* Y */
	{  4, BTN_TL },		/* L1 */
	{  5, BTN_TR },		/* R1 */
	{  6, BTN_START },	/* START */
	{  7, BTN_SELECT },	/* SELECT */
	{  8, BTN_THUMBL },	/* L3 */
	{  9, BTN_MODE },	/* F (system menu) */
	{ 10, BTN_TL2 },	/* L2 */
	{ 11, BTN_TR2 },	/* R2 */
};

struct rg351v_oshpb {
	struct hid_device *hdev;
	struct input_dev *input;
	struct pwm_device *pwm;
	struct work_struct rumble_work;
	u16 rumble_level;
};

static void oshpb_pwm_apply(struct pwm_device *pwm, u16 level)
{
	struct pwm_state state;

	pwm_get_state(pwm, &state);
	if (level) {
		pwm_set_relative_duty_cycle(&state, level, 0xffff);
		state.enabled = true;
	} else {
		state.duty_cycle = 0;
		state.enabled = false;
	}
	pwm_apply_might_sleep(pwm, &state);
}

static void oshpb_rumble_work(struct work_struct *work)
{
	struct rg351v_oshpb *oshpb = container_of(work, struct rg351v_oshpb, rumble_work);

	if (oshpb->pwm)
		oshpb_pwm_apply(oshpb->pwm, READ_ONCE(oshpb->rumble_level));
}

static int oshpb_rumble_play(struct input_dev *dev, void *data,
			     struct ff_effect *effect)
{
	struct rg351v_oshpb *oshpb = data;
	u16 level;

	if (effect->type != FF_RUMBLE)
		return 0;

	level = effect->u.rumble.strong_magnitude ?: effect->u.rumble.weak_magnitude;
	WRITE_ONCE(oshpb->rumble_level, level);
	schedule_work(&oshpb->rumble_work);
	return 0;
}

static int oshpb_open(struct input_dev *dev)
{
	struct rg351v_oshpb *oshpb = input_get_drvdata(dev);

	return hid_hw_open(oshpb->hdev);
}

static void oshpb_close(struct input_dev *dev)
{
	struct rg351v_oshpb *oshpb = input_get_drvdata(dev);

	hid_hw_close(oshpb->hdev);
}

static int oshpb_scale_axis(u16 raw)
{
	int val = -((int)raw - OSHPB_AXIS_CENTER);

	if (abs(val) < OSHPB_AXIS_DEADZONE)
		return 0;

	return clamp(val, -OSHPB_AXIS_RANGE, OSHPB_AXIS_RANGE);
}

/*
 * Report ID 1 (25 bytes):
 *   Byte      0: Report ID (0x01)
 *   Bytes   1-8: 64-bit button bitfield (RG351V uses bits 0..11)
 *   Bytes  9-10: Left stick Y (16-bit LE, 0..4095)
 *   Bytes 11-18: Unused axes / sliders
 *   Bytes 19-20: Left stick X (16-bit LE, 0..4095)
 *   Byte     21: Hat switch (0..7 clockwise from up, 8 = neutral)
 */
static int oshpb_raw_event(struct hid_device *hdev, struct hid_report *report,
			   u8 *data, int size)
{
	struct rg351v_oshpb *oshpb = hid_get_drvdata(hdev);
	struct input_dev *input;
	u16 btns, raw_x, raw_y;
	u8 hat;
	size_t i;

	if (!oshpb)
		return 0;
	input = oshpb->input;
	if (!input || size < OSHPB_REPORT_SIZE || data[0] != OSHPB_REPORT_ID)
		return 0;

	raw_x = (u16)data[19] | ((u16)data[20] << 8);
	raw_y = (u16)data[9]  | ((u16)data[10] << 8);
	input_report_abs(input, ABS_X, oshpb_scale_axis(raw_x));
	input_report_abs(input, ABS_Y, oshpb_scale_axis(raw_y));

	hat = data[21];
	input_report_key(input, BTN_DPAD_UP,    hat == 0 || hat == 1 || hat == 7);
	input_report_key(input, BTN_DPAD_RIGHT, hat == 1 || hat == 2 || hat == 3);
	input_report_key(input, BTN_DPAD_DOWN,  hat == 3 || hat == 4 || hat == 5);
	input_report_key(input, BTN_DPAD_LEFT,  hat == 5 || hat == 6 || hat == 7);

	btns = (u16)data[1] | ((u16)data[2] << 8);
	for (i = 0; i < ARRAY_SIZE(rg351v_buttons); i++) {
		input_report_key(input, rg351v_buttons[i].code,
				 !!(btns & BIT(rg351v_buttons[i].bit)));
	}

	input_sync(input);
	return 0;
}

static int oshpb_setup_pwm(struct hid_device *hdev, struct rg351v_oshpb *oshpb)
{
	struct device_node *np;
	struct pwm_device *pwm;
	struct pwm_state state;
	int err;

	np = of_find_compatible_node(NULL, NULL, "anbernic,rg351v-oshpb-joypad");
	if (!np)
		return 0;

	pwm = devm_fwnode_pwm_get(&hdev->dev, of_fwnode_handle(np), "enable");
	of_node_put(np);
	if (IS_ERR(pwm)) {
		err = PTR_ERR(pwm);
		if (err == -EPROBE_DEFER)
			return err;
		hid_info(hdev, "PWM rumble unavailable (%d), continuing without rumble\n", err);
		return 0;
	}

	pwm_init_state(pwm, &state);
	state.duty_cycle = 0;
	state.enabled = false;
	err = pwm_apply_might_sleep(pwm, &state);
	if (err) {
		hid_warn(hdev, "failed to initialize PWM rumble (%d), disabling rumble\n", err);
		return 0;
	}

	oshpb->pwm = pwm;
	return 0;
}

static int oshpb_probe(struct hid_device *hdev, const struct hid_device_id *id)
{
	struct rg351v_oshpb *oshpb;
	struct input_dev *input;
	size_t i;
	int err;

	oshpb = devm_kzalloc(&hdev->dev, sizeof(*oshpb), GFP_KERNEL);
	if (!oshpb)
		return -ENOMEM;

	oshpb->hdev = hdev;
	INIT_WORK(&oshpb->rumble_work, oshpb_rumble_work);
	hid_set_drvdata(hdev, oshpb);

	err = oshpb_setup_pwm(hdev, oshpb);
	if (err)
		return err;

	err = hid_parse(hdev);
	if (err) {
		hid_err(hdev, "HID parse failed: %d\n", err);
		goto err_pwm;
	}

	err = hid_hw_start(hdev, HID_CONNECT_DEFAULT & ~HID_CONNECT_HIDINPUT);
	if (err) {
		hid_err(hdev, "HID hw start failed: %d\n", err);
		goto err_pwm;
	}

	input = input_allocate_device();
	if (!input) {
		err = -ENOMEM;
		goto err_stop;
	}

	input->name = "Anbernic RG351V Gamepad";
	input->phys = hdev->phys;
	input->id.bustype = hdev->bus;
	input->id.vendor = hdev->vendor;
	input->id.product = hdev->product;
	input->id.version = hdev->version;
	input->dev.parent = &hdev->dev;
	input->open = oshpb_open;
	input->close = oshpb_close;
	input_set_drvdata(input, oshpb);

	input_set_abs_params(input, ABS_X, -OSHPB_AXIS_RANGE, OSHPB_AXIS_RANGE,
			     OSHPB_AXIS_FUZZ, OSHPB_AXIS_FLAT);
	input_set_abs_params(input, ABS_Y, -OSHPB_AXIS_RANGE, OSHPB_AXIS_RANGE,
			     OSHPB_AXIS_FUZZ, OSHPB_AXIS_FLAT);

	input_set_capability(input, EV_KEY, BTN_DPAD_UP);
	input_set_capability(input, EV_KEY, BTN_DPAD_DOWN);
	input_set_capability(input, EV_KEY, BTN_DPAD_LEFT);
	input_set_capability(input, EV_KEY, BTN_DPAD_RIGHT);
	for (i = 0; i < ARRAY_SIZE(rg351v_buttons); i++)
		input_set_capability(input, EV_KEY, rg351v_buttons[i].code);

	if (oshpb->pwm) {
		input_set_capability(input, EV_FF, FF_RUMBLE);
		err = input_ff_create_memless(input, oshpb, oshpb_rumble_play);
		if (err) {
			hid_warn(hdev, "failed to create rumble FF (%d), continuing without rumble\n", err);
			oshpb->pwm = NULL;
		}
	}

	oshpb->input = input;
	err = input_register_device(input);
	if (err) {
		oshpb->input = NULL;
		input_free_device(input);
		goto err_stop;
	}

	return 0;

err_stop:
	hid_hw_stop(hdev);
err_pwm:
	if (oshpb->pwm)
		oshpb_pwm_apply(oshpb->pwm, 0);
	return err;
}

static void oshpb_remove(struct hid_device *hdev)
{
	struct rg351v_oshpb *oshpb = hid_get_drvdata(hdev);

	if (oshpb->input) {
		input_unregister_device(oshpb->input);
		oshpb->input = NULL;
	}
	cancel_work_sync(&oshpb->rumble_work);
	if (oshpb->pwm) {
		oshpb_pwm_apply(oshpb->pwm, 0);
		oshpb->pwm = NULL;
	}
	hid_hw_stop(hdev);
}

static const struct hid_device_id rg351v_oshpb_ids[] = {
	{ HID_USB_DEVICE(USB_VENDOR_ID_OSHPB, USB_DEVICE_ID_OSHPB) },
	{ }
};
MODULE_DEVICE_TABLE(hid, rg351v_oshpb_ids);

static struct hid_driver rg351v_oshpb_driver = {
	.name = "rg351v-oshpb",
	.id_table = rg351v_oshpb_ids,
	.probe = oshpb_probe,
	.remove = oshpb_remove,
	.raw_event = oshpb_raw_event,
};

static bool rg351v_oshpb_registered;

static int __init rg351v_oshpb_init(void)
{
	int err;

	if (!of_machine_is_compatible("anbernic,rg351v"))
		return 0;

	err = hid_register_driver(&rg351v_oshpb_driver);
	if (!err)
		rg351v_oshpb_registered = true;
	return err;
}

static void __exit rg351v_oshpb_exit(void)
{
	if (rg351v_oshpb_registered)
		hid_unregister_driver(&rg351v_oshpb_driver);
}

module_init(rg351v_oshpb_init);
module_exit(rg351v_oshpb_exit);

MODULE_DESCRIPTION("Anbernic RG351V internal OSH PB USB HID gamepad driver");
MODULE_LICENSE("GPL");
