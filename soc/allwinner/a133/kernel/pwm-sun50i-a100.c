// SPDX-License-Identifier: GPL-2.0-only
/*
 * Allwinner A100 / A133 16-channel PWM controller driver.
 *
 * Register layout (verified against A133P / TG4040 firmware):
 *   0x20 + pair * 4 : PCCR  - pair clock source [8:7] and divider M [3:0]
 *   0x40            : PCGR  - channel clock gate [15:0], bypass [31:16]
 *   0x60 + pair * 4 : PDZCR - pair dead-zone control
 *   0x80            : PER   - channel PWM enable [15:0]
 *   0x100 + ch * 32 : PCR   - prescaler K-1 [7:0], active state [8],
 *                             mode [9], pulse start [10], period ready [11]
 *   0x104 + ch * 32 : PPR   - entire cycles - 1 [31:16], active cycles [15:0]
 */

#include <linux/bitfield.h>
#include <linux/clk.h>
#include <linux/io.h>
#include <linux/iopoll.h>
#include <linux/math64.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/of.h>
#include <linux/platform_device.h>
#include <linux/pwm.h>
#include <linux/reset.h>

#define SUN50I_A100_PWM_NPWM			16

#define SUN50I_A100_PWM_PCCR(pair)		(0x20 + ((pair) * 0x4))
#define SUN50I_A100_PWM_PCCR_SRC_MASK		GENMASK(8, 7)
#define SUN50I_A100_PWM_PCCR_DIV_M_MASK		GENMASK(3, 0)
#define SUN50I_A100_PWM_PCCR_DIV_M_MAX		8

#define SUN50I_A100_PWM_PCGR			0x40
#define SUN50I_A100_PWM_PCGR_GATE(ch)		BIT(ch)
#define SUN50I_A100_PWM_PCGR_BYPASS(ch)		BIT((ch) + 16)

#define SUN50I_A100_PWM_PDZCR(pair)		(0x60 + ((pair) * 0x4))
#define SUN50I_A100_PWM_PDZCR_EN		BIT(0)

#define SUN50I_A100_PWM_PER			0x80
#define SUN50I_A100_PWM_PER_EN(ch)		BIT(ch)

#define SUN50I_A100_PWM_PCR(ch)			(0x100 + ((ch) * 0x20))
#define SUN50I_A100_PWM_PCR_PRESCAL_K_MASK	GENMASK(7, 0)
#define SUN50I_A100_PWM_PCR_ACTIVE_STATE	BIT(8)
#define SUN50I_A100_PWM_PCR_MODE		BIT(9)
#define SUN50I_A100_PWM_PCR_PERIOD_READY	BIT(11)

#define SUN50I_A100_PWM_PPR(ch)			(0x104 + ((ch) * 0x20))
#define SUN50I_A100_PWM_PPR_ENTIRE_MASK		GENMASK(31, 16)
#define SUN50I_A100_PWM_PPR_ACTIVE_MASK		GENMASK(15, 0)

#define SUN50I_A100_PWM_MAX_CYCLES		65535U

struct sun50i_a100_pwm {
	void __iomem *base;
	struct clk *mod_clk;
	struct mutex lock;
};

static inline struct sun50i_a100_pwm *to_a100_pwm(struct pwm_chip *chip)
{
	return pwmchip_get_drvdata(chip);
}

static int sun50i_a100_pwm_get_state(struct pwm_chip *chip,
				     struct pwm_device *pwm,
				     struct pwm_state *state)
{
	struct sun50i_a100_pwm *a100 = to_a100_pwm(chip);
	unsigned int ch = pwm->hwpwm;
	unsigned int pair = ch >> 1;
	unsigned long mod_rate;
	u32 pccr, pcgr, per, pcr, ppr;
	u64 div_m, prescal_k, entire, active, div_total;

	mod_rate = clk_get_rate(a100->mod_clk);
	if (!mod_rate)
		return -EINVAL;

	mutex_lock(&a100->lock);
	pccr = readl(a100->base + SUN50I_A100_PWM_PCCR(pair));
	pcgr = readl(a100->base + SUN50I_A100_PWM_PCGR);
	per = readl(a100->base + SUN50I_A100_PWM_PER);
	pcr = readl(a100->base + SUN50I_A100_PWM_PCR(ch));
	ppr = readl(a100->base + SUN50I_A100_PWM_PPR(ch));
	mutex_unlock(&a100->lock);

	state->enabled = !!(per & SUN50I_A100_PWM_PER_EN(ch)) &&
			 !!(pcgr & SUN50I_A100_PWM_PCGR_GATE(ch));
	state->polarity = (pcr & SUN50I_A100_PWM_PCR_ACTIVE_STATE) ?
			  PWM_POLARITY_NORMAL : PWM_POLARITY_INVERSED;

	div_m = min_t(u32, FIELD_GET(SUN50I_A100_PWM_PCCR_DIV_M_MASK, pccr),
		      SUN50I_A100_PWM_PCCR_DIV_M_MAX);
	prescal_k = FIELD_GET(SUN50I_A100_PWM_PCR_PRESCAL_K_MASK, pcr) + 1;
	entire = FIELD_GET(SUN50I_A100_PWM_PPR_ENTIRE_MASK, ppr) + 1;
	active = FIELD_GET(SUN50I_A100_PWM_PPR_ACTIVE_MASK, ppr);

	div_total = (1ULL << div_m) * prescal_k;
	state->period = mul_u64_u64_div_u64(entire * div_total,
					    NSEC_PER_SEC, mod_rate);
	state->duty_cycle = mul_u64_u64_div_u64(min(active, entire) * div_total,
						NSEC_PER_SEC, mod_rate);

	return 0;
}

static int sun50i_a100_pwm_apply(struct pwm_chip *chip,
				 struct pwm_device *pwm,
				 const struct pwm_state *state)
{
	struct sun50i_a100_pwm *a100 = to_a100_pwm(chip);
	unsigned int ch = pwm->hwpwm;
	unsigned int pair = ch >> 1;
	unsigned long mod_rate;
	u64 period_cycles, duty_cycles, div_total, entire, active;
	u32 div_m = 0, prescal_k = 0;
	u32 val, pcr;

	mutex_lock(&a100->lock);

	if (!state->enabled) {
		val = readl(a100->base + SUN50I_A100_PWM_PER);
		val &= ~SUN50I_A100_PWM_PER_EN(ch);
		writel(val, a100->base + SUN50I_A100_PWM_PER);

		val = readl(a100->base + SUN50I_A100_PWM_PCGR);
		val &= ~(SUN50I_A100_PWM_PCGR_GATE(ch) |
			 SUN50I_A100_PWM_PCGR_BYPASS(ch));
		writel(val, a100->base + SUN50I_A100_PWM_PCGR);

		mutex_unlock(&a100->lock);
		return 0;
	}

	mod_rate = clk_get_rate(a100->mod_clk);
	if (!mod_rate) {
		mutex_unlock(&a100->lock);
		return -EINVAL;
	}

	period_cycles = mul_u64_u64_div_u64(mod_rate, state->period, NSEC_PER_SEC);
	if (period_cycles < 1)
		period_cycles = 1;

	/*
	 * Choose the smallest pair divider M (power of two, 1..256) and
	 * per-channel prescaler K (1..256) that fit entire_cycles in 16 bits.
	 * Keeping div_m = 0 for typical backlight frequencies (>= 1.5 kHz)
	 * avoids disturbing the sibling channel in the same pair.
	 */
	while (div_m < SUN50I_A100_PWM_PCCR_DIV_M_MAX &&
	       div64_u64(period_cycles, (1ULL << div_m) * 256ULL) >
	       SUN50I_A100_PWM_MAX_CYCLES)
		div_m++;

	div_total = 1ULL << div_m;
	entire = div64_u64(period_cycles, div_total);
	if (entire > SUN50I_A100_PWM_MAX_CYCLES) {
		u64 k = DIV_ROUND_UP_ULL(entire, SUN50I_A100_PWM_MAX_CYCLES);

		if (k > 256)
			k = 256;
		prescal_k = k - 1;
		div_total *= k;
		entire = div64_u64(period_cycles, div_total);
	}
	if (entire < 1)
		entire = 1;
	if (entire > SUN50I_A100_PWM_MAX_CYCLES)
		entire = SUN50I_A100_PWM_MAX_CYCLES;

	duty_cycles = mul_u64_u64_div_u64(mod_rate, state->duty_cycle, NSEC_PER_SEC);
	active = div64_u64(duty_cycles, div_total);
	if (active > entire)
		active = entire;

	/* Clear dead-zone control on this pair. */
	val = readl(a100->base + SUN50I_A100_PWM_PDZCR(pair));
	val &= ~SUN50I_A100_PWM_PDZCR_EN;
	writel(val, a100->base + SUN50I_A100_PWM_PDZCR(pair));

	/* Select 24 MHz HOSC (src = 0) and divider M for this pair. */
	val = FIELD_PREP(SUN50I_A100_PWM_PCCR_DIV_M_MASK, div_m);
	writel(val, a100->base + SUN50I_A100_PWM_PCCR(pair));

	/* Enable channel clock gate and disable bypass before updating PCR/PPR. */
	val = readl(a100->base + SUN50I_A100_PWM_PCGR);
	val |= SUN50I_A100_PWM_PCGR_GATE(ch);
	val &= ~SUN50I_A100_PWM_PCGR_BYPASS(ch);
	writel(val, a100->base + SUN50I_A100_PWM_PCGR);

	readl_poll_timeout(a100->base + SUN50I_A100_PWM_PCR(ch), val,
			   !(val & SUN50I_A100_PWM_PCR_PERIOD_READY),
			   10, 50000);

	pcr = FIELD_PREP(SUN50I_A100_PWM_PCR_PRESCAL_K_MASK, prescal_k);
	if (state->polarity == PWM_POLARITY_NORMAL)
		pcr |= SUN50I_A100_PWM_PCR_ACTIVE_STATE;
	writel(pcr, a100->base + SUN50I_A100_PWM_PCR(ch));

	val = FIELD_PREP(SUN50I_A100_PWM_PPR_ENTIRE_MASK, entire - 1) |
	      FIELD_PREP(SUN50I_A100_PWM_PPR_ACTIVE_MASK, active);
	writel(val, a100->base + SUN50I_A100_PWM_PPR(ch));

	val = readl(a100->base + SUN50I_A100_PWM_PER);
	val |= SUN50I_A100_PWM_PER_EN(ch);
	writel(val, a100->base + SUN50I_A100_PWM_PER);

	mutex_unlock(&a100->lock);
	return 0;
}

static const struct pwm_ops sun50i_a100_pwm_ops = {
	.apply = sun50i_a100_pwm_apply,
	.get_state = sun50i_a100_pwm_get_state,
};

static int sun50i_a100_pwm_probe(struct platform_device *pdev)
{
	struct device *dev = &pdev->dev;
	struct pwm_chip *chip;
	struct sun50i_a100_pwm *a100;
	struct clk *bus_clk;
	struct reset_control *rst;

	chip = devm_pwmchip_alloc(dev, SUN50I_A100_PWM_NPWM, sizeof(*a100));
	if (IS_ERR(chip))
		return PTR_ERR(chip);

	a100 = to_a100_pwm(chip);
	mutex_init(&a100->lock);

	a100->base = devm_platform_ioremap_resource(pdev, 0);
	if (IS_ERR(a100->base))
		return PTR_ERR(a100->base);

	bus_clk = devm_clk_get_enabled(dev, "bus");
	if (IS_ERR(bus_clk))
		return dev_err_probe(dev, PTR_ERR(bus_clk),
				     "failed to get bus clock\n");

	a100->mod_clk = devm_clk_get_enabled(dev, "mod");
	if (IS_ERR(a100->mod_clk))
		return dev_err_probe(dev, PTR_ERR(a100->mod_clk),
				     "failed to get mod clock\n");

	rst = devm_reset_control_get_shared_deasserted(dev, NULL);
	if (IS_ERR(rst))
		return dev_err_probe(dev, PTR_ERR(rst),
				     "failed to deassert reset\n");

	chip->ops = &sun50i_a100_pwm_ops;

	return devm_pwmchip_add(dev, chip);
}

static const struct of_device_id sun50i_a100_pwm_dt_ids[] = {
	{ .compatible = "allwinner,sun50i-a100-pwm" },
	{ }
};
MODULE_DEVICE_TABLE(of, sun50i_a100_pwm_dt_ids);

static struct platform_driver sun50i_a100_pwm_driver = {
	.driver = {
		.name = "sun50i-a100-pwm",
		.of_match_table = sun50i_a100_pwm_dt_ids,
	},
	.probe = sun50i_a100_pwm_probe,
};
module_platform_driver(sun50i_a100_pwm_driver);

MODULE_DESCRIPTION("Allwinner A100/A133 16-channel PWM driver");
MODULE_LICENSE("GPL");
