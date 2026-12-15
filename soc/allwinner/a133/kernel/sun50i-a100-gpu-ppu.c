// SPDX-License-Identifier: GPL-2.0-only
/*
 * Allwinner A100 / A133 (sun50i-a100) GPU Power Policy Unit (PPU) driver.
 *
 * The A100/A133 GPU power domain block at 0x07001000 powers on the PowerVR
 * GE8300 top and shader-core power switches in a staggered sequence, unisolates
 * the domain, and handles dynamic shader-core (Dust) power-gating handshake
 * interrupts requested by the Rogue firmware.
 */

#include <linux/bitops.h>
#include <linux/clk.h>
#include <linux/delay.h>
#include <linux/interrupt.h>
#include <linux/io.h>
#include <linux/module.h>
#include <linux/of.h>
#include <linux/platform_device.h>
#include <linux/pm_domain.h>
#include <linux/reset.h>
#include <linux/spinlock.h>

#define PPU_RSTN_REG		0x00
#define PPU_CLK_GATE_REG	0x04
#define PPU_PWROFF_GATE_REG	0x08
#define PPU_GATE_TOP		BIT(0)
#define PPU_GATE_CORE		BIT(1)
#define PPU_PSW_ON_REG		0x0c
#define PPU_PSW_OFF_REG		0x10
#define PPU_STATE_REG		0x20
#define PPU_STATE_MASK		0x3
#define PPU_STATE_ON		0
#define PPU_STATE_CORE_OFF	1
#define PPU_STATE_OFF		2
#define PPU_CTRL_REG		0x24
#define PPU_CTRL_IRQ_EN		BIT(0)
#define PPU_CTRL_ACK		BIT(4)
#define PPU_STATUS_REG		0x28
#define PPU_STATUS_IRQ_PEND	BIT(0)
#define PPU_STATUS_REQ_SHIFT	16
#define PPU_STATUS_REQ_MASK	0x7
#define PPU_REQ_CORE_OFF	2
#define PPU_REQ_CORE_ON		4
#define PPU_ACTIVE_CTRL_REG	0x2c

#define PPU_PSW_TOP_MASK	0x000000ffU
#define PPU_PSW_CORE_MASK	0x00ff0000U

struct sun50i_a100_gpu_ppu {
	struct generic_pm_domain	genpd;
	void __iomem			*base;
	spinlock_t			lock;
};

#define to_a100_gpu_ppu(_genpd) \
	container_of(_genpd, struct sun50i_a100_gpu_ppu, genpd)

static void sun50i_a100_gpu_core_psw_on(struct sun50i_a100_gpu_ppu *ppu)
{
	static const struct {
		u32 bit;
		unsigned int delay_us;
	} seq[] = {
		{ BIT(23), 10 },
		{ BIT(18), 10 },
		{ BIT(16), 5 },
		{ BIT(19), 5 },
		{ BIT(20), 5 },
		{ BIT(21), 5 },
		{ BIT(22), 5 },
		{ BIT(17), 5 },
	};
	unsigned int i;

	for (i = 0; i < ARRAY_SIZE(seq); i++) {
		writel(seq[i].bit, ppu->base + PPU_PSW_ON_REG);
		udelay(seq[i].delay_us);
	}
}

static irqreturn_t sun50i_a100_gpu_ppu_irq(int irq, void *dev_id)
{
	struct sun50i_a100_gpu_ppu *ppu = dev_id;
	unsigned long flags;
	u32 status, req, val;

	status = readl(ppu->base + PPU_STATUS_REG);
	if (!(status & PPU_STATUS_IRQ_PEND))
		return IRQ_HANDLED;

	spin_lock_irqsave(&ppu->lock, flags);

	req = (status >> PPU_STATUS_REQ_SHIFT) & PPU_STATUS_REQ_MASK;
	if (req == PPU_REQ_CORE_OFF) {
		val = readl(ppu->base + PPU_PWROFF_GATE_REG);
		writel(val | PPU_GATE_CORE, ppu->base + PPU_PWROFF_GATE_REG);
		writel(PPU_PSW_CORE_MASK, ppu->base + PPU_PSW_OFF_REG);
		writel(PPU_STATE_CORE_OFF, ppu->base + PPU_STATE_REG);
	} else if (req == PPU_REQ_CORE_ON) {
		sun50i_a100_gpu_core_psw_on(ppu);
		val = readl(ppu->base + PPU_PWROFF_GATE_REG);
		writel(val & ~PPU_GATE_CORE, ppu->base + PPU_PWROFF_GATE_REG);
		writel(PPU_STATE_ON, ppu->base + PPU_STATE_REG);
	}

	writel(PPU_STATUS_IRQ_PEND, ppu->base + PPU_STATUS_REG);
	val = readl(ppu->base + PPU_CTRL_REG);
	writel(val | PPU_CTRL_ACK, ppu->base + PPU_CTRL_REG);

	spin_unlock_irqrestore(&ppu->lock, flags);

	return IRQ_HANDLED;
}

static int sun50i_a100_gpu_ppu_power_on(struct generic_pm_domain *genpd)
{
	struct sun50i_a100_gpu_ppu *ppu = to_a100_gpu_ppu(genpd);
	unsigned long flags;
	unsigned int i;
	u32 state, val;

	spin_lock_irqsave(&ppu->lock, flags);

	state = readl(ppu->base + PPU_STATE_REG) & PPU_STATE_MASK;
	if (state == PPU_STATE_ON) {
		spin_unlock_irqrestore(&ppu->lock, flags);
		return 0;
	}

	if (state == PPU_STATE_OFF) {
		for (i = 0; i < 8; i++) {
			writel(BIT(i), ppu->base + PPU_PSW_ON_REG);
			udelay(1);
		}

		writel(1, ppu->base + PPU_CLK_GATE_REG);
		udelay(1);

		val = readl(ppu->base + PPU_PWROFF_GATE_REG);
		writel(val & ~PPU_GATE_TOP, ppu->base + PPU_PWROFF_GATE_REG);
	}

	sun50i_a100_gpu_core_psw_on(ppu);

	val = readl(ppu->base + PPU_PWROFF_GATE_REG);
	writel(val & ~PPU_GATE_CORE, ppu->base + PPU_PWROFF_GATE_REG);
	udelay(1);

	writel(1, ppu->base + PPU_RSTN_REG);
	udelay(10);

	writel(PPU_STATE_ON, ppu->base + PPU_STATE_REG);
	writel(PPU_STATUS_IRQ_PEND, ppu->base + PPU_STATUS_REG);
	writel(1, ppu->base + PPU_ACTIVE_CTRL_REG);

	spin_unlock_irqrestore(&ppu->lock, flags);

	return 0;
}

static int sun50i_a100_gpu_ppu_power_off(struct generic_pm_domain *genpd)
{
	struct sun50i_a100_gpu_ppu *ppu = to_a100_gpu_ppu(genpd);
	unsigned long flags;
	u32 state, val;

	spin_lock_irqsave(&ppu->lock, flags);

	state = readl(ppu->base + PPU_STATE_REG) & PPU_STATE_MASK;
	if (state == PPU_STATE_OFF) {
		spin_unlock_irqrestore(&ppu->lock, flags);
		return 0;
	}

	val = readl(ppu->base + PPU_PWROFF_GATE_REG);
	val |= PPU_GATE_CORE;
	writel(val, ppu->base + PPU_PWROFF_GATE_REG);
	val |= PPU_GATE_TOP;
	writel(val, ppu->base + PPU_PWROFF_GATE_REG);

	writel(0, ppu->base + PPU_CLK_GATE_REG);
	udelay(2);

	writel(0, ppu->base + PPU_RSTN_REG);

	writel(PPU_PSW_CORE_MASK, ppu->base + PPU_PSW_OFF_REG);
	writel(PPU_PSW_TOP_MASK, ppu->base + PPU_PSW_OFF_REG);

	writel(PPU_STATE_OFF, ppu->base + PPU_STATE_REG);
	writel(PPU_STATUS_IRQ_PEND, ppu->base + PPU_STATUS_REG);
	writel(0, ppu->base + PPU_ACTIVE_CTRL_REG);

	spin_unlock_irqrestore(&ppu->lock, flags);

	return 0;
}

static int sun50i_a100_gpu_ppu_probe(struct platform_device *pdev)
{
	struct device *dev = &pdev->dev;
	struct sun50i_a100_gpu_ppu *ppu;
	struct reset_control *rst;
	struct clk *clk;
	u32 state;
	int irq, ret;

	ppu = devm_kzalloc(dev, sizeof(*ppu), GFP_KERNEL);
	if (!ppu)
		return -ENOMEM;

	spin_lock_init(&ppu->lock);

	ppu->base = devm_platform_ioremap_resource(pdev, 0);
	if (IS_ERR(ppu->base))
		return PTR_ERR(ppu->base);

	clk = devm_clk_get_enabled(dev, NULL);
	if (IS_ERR(clk))
		return dev_err_probe(dev, PTR_ERR(clk), "failed to get PPU clock\n");

	rst = devm_reset_control_get_exclusive(dev, NULL);
	if (IS_ERR(rst))
		return dev_err_probe(dev, PTR_ERR(rst), "failed to get PPU reset\n");

	ret = reset_control_deassert(rst);
	if (ret)
		return dev_err_probe(dev, ret, "failed to deassert PPU reset\n");

	irq = platform_get_irq_optional(pdev, 0);
	if (irq > 0) {
		ret = devm_request_irq(dev, irq, sun50i_a100_gpu_ppu_irq, 0,
				       "sun50i-a100-gpu-ppu", ppu);
		if (ret)
			return dev_err_probe(dev, ret, "failed to request PPU IRQ\n");
		writel(PPU_CTRL_IRQ_EN, ppu->base + PPU_CTRL_REG);
	} else if (irq < 0 && irq != -ENXIO) {
		return irq;
	}

	writel(1, ppu->base + PPU_ACTIVE_CTRL_REG);

	state = readl(ppu->base + PPU_STATE_REG) & PPU_STATE_MASK;
	ppu->genpd.name = "GPU";
	ppu->genpd.power_on = sun50i_a100_gpu_ppu_power_on;
	ppu->genpd.power_off = sun50i_a100_gpu_ppu_power_off;

	ret = pm_genpd_init(&ppu->genpd, NULL, state != PPU_STATE_ON);
	if (ret)
		return dev_err_probe(dev, ret, "failed to init GPU power domain\n");

	ret = of_genpd_add_provider_simple(dev->of_node, &ppu->genpd);
	if (ret) {
		pm_genpd_remove(&ppu->genpd);
		return dev_err_probe(dev, ret, "failed to register GPU PD provider\n");
	}

	dev_info(dev, "A100 GPU PPU registered (initial state=%u)\n", state);

	return 0;
}

static const struct of_device_id sun50i_a100_gpu_ppu_of_match[] = {
	{ .compatible = "allwinner,sun50i-a100-gpu-ppu" },
	{ }
};
MODULE_DEVICE_TABLE(of, sun50i_a100_gpu_ppu_of_match);

static struct platform_driver sun50i_a100_gpu_ppu_driver = {
	.probe	= sun50i_a100_gpu_ppu_probe,
	.driver	= {
		.name			= "sun50i-a100-gpu-ppu",
		.of_match_table		= sun50i_a100_gpu_ppu_of_match,
		.suppress_bind_attrs	= true,
	},
};
builtin_platform_driver(sun50i_a100_gpu_ppu_driver);
