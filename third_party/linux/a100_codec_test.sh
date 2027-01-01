#!/bin/sh
set -eu

codec_patch=$1
clk_patch=$2

# 1. Verify A100/A133 audio clocks propagate rate changes to pll-audio.
dac_flag=$(awk '
/audio_codec_dac_clk/ { in_blk = 1 }
in_blk && /^\+[[:space:]]*CLK_SET_RATE_PARENT\);/ { print "ok"; exit }
in_blk && /audio_codec_adc_clk/ { exit }
' "$clk_patch")
if [ "$dac_flag" != "ok" ]; then
    echo "FAIL: audio_codec_dac_clk missing CLK_SET_RATE_PARENT in $clk_patch" >&2
    exit 1
fi

adc_flag=$(awk '
/audio_codec_adc_clk/ { in_blk = 1 }
in_blk && /^\+[[:space:]]*CLK_SET_RATE_PARENT\);/ { print "ok"; exit }
in_blk && /audio_codec_4x_clk/ { exit }
' "$clk_patch")
if [ "$adc_flag" != "ok" ]; then
    echo "FAIL: audio_codec_adc_clk missing CLK_SET_RATE_PARENT in $clk_patch" >&2
    exit 1
fi

# 2. Verify sun50iw10 register accuracy (no CPLDO_VOLTAGE clobber, no fake LINEOUTR).
if grep -Eq '^\+.*(LINEOUTR_EN|LINEOUTR_DIFF|OPDRV_CUR)' "$codec_patch"; then
    echo "FAIL: forbidden non-existent A100 codec bitfield found in $codec_patch" >&2
    exit 1
fi
grep -q '^\+#define SUN50I_A100_JACKDETEN' "$codec_patch"
grep -q '^\+#define SUN50I_A100_HMIC_CTRL_REG' "$codec_patch"
grep -q '^\+#define SUN50I_A100_HMIC_STS_REG' "$codec_patch"
grep -q '^\+#define SUN50I_A100_HP_DRVEN' "$codec_patch"
grep -q '^\+#define SUN50I_A100_HP_INPUT_EN' "$codec_patch"
grep -q '^\+#define SUN50I_A100_HP_OUTPUT_EN' "$codec_patch"

# 3. Verify HMIC jack detection, clk_module hold across pmdown_time, PA anti-pop, PM & shutdown.
grep -q '^\+.*sun50i_a100_codec_jack_irq' "$codec_patch"
grep -q '^\+.*snd_soc_card_jack_new_pins(card, "Headphone Jack"' "$codec_patch"
grep -q '^\+.*{ \.pin = "Speaker", \.mask = SND_JACK_HEADPHONE, \.invert = 1 }' "$codec_patch"
grep -q '^\+.*clk_prepare_enable(scodec->clk_module)' "$codec_patch"
grep -q '^\+.*clk_disable_unprepare(scodec->clk_module)' "$codec_patch"
grep -q '^\+.*\.pm = pm_sleep_ptr(&snd_soc_pm_ops)' "$codec_patch"
grep -q '^\+.*\.shutdown = sun4i_codec_platform_shutdown' "$codec_patch"
grep -q '^\+.*snd_soc_poweroff(&pdev->dev)' "$codec_patch"

# Verify sun4i_codec_spk_event waits before raising gpio_pa and drops gpio_pa before waiting.
awk '
in_fn && /^@@ / { exit }
/static int sun4i_codec_spk_event\(/ { in_fn = 1 }
in_fn && /^\+[[:space:]]*msleep\(100\);/ { saw_pre_delay = 1 }
in_fn && /^\+[[:space:]]*gpiod_set_value_cansleep\(scodec->gpio_pa, 1\);/ {
    if (!saw_pre_delay) exit 2
    saw_pa_on = 1
}
in_fn && /^\+[[:space:]]*gpiod_set_value_cansleep\(scodec->gpio_pa, 0\);/ { saw_pa_off = 1 }
in_fn && /^\+[[:space:]]*msleep\(20\);/ {
    if (!saw_pa_off) exit 3
    saw_post_off_delay = 1
}
in_fn && /^ }$/ { exit }
END {
    if (!(saw_pre_delay && saw_pa_on && saw_pa_off && saw_post_off_delay)) exit 4
}
' "$codec_patch"

echo "a100_codec_test: all cases passed"
