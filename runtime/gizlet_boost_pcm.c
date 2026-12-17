/* ALSA external PCM plugin (`type gizlet_boost`) applying calibrated software
 * speaker boost with feedforward peak limiting and soft-knee transient safety.
 *
 * Exposes a standard ALSA mixer user control (`Gizlet Boost Playback Volume`,
 * 0..100 steps covering -12.0..+8.0 dB in 0.2 dB increments, initialized at
 * step 60 = 0.0 dB bit-exact pass-through).
 */
#define _POSIX_C_SOURCE 200809L

#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <alsa/asoundlib.h>
#include <alsa/pcm_external.h>
#include <alsa/pcm_extplug.h>
#include <alsa/sound/tlv.h>

#include "gizlet_boost_dsp.h"

#define GIZLET_BOOST_DEFAULT_CTL "Gizlet Boost Playback Volume"
#define GIZLET_BOOST_MAX_CH 16

typedef struct gizlet_boost_pcm {
    snd_pcm_extplug_t ext;
    snd_ctl_t *ctl;
    snd_ctl_elem_value_t *elem;
    long gain_step;
    gizlet_boost_state_t dsp;
} gizlet_boost_pcm_t;

static long read_control_step(gizlet_boost_pcm_t *boost) {
    if (!boost->ctl || !boost->elem) return boost->gain_step;
    if (snd_ctl_elem_read(boost->ctl, boost->elem) == 0) {
        boost->gain_step = gizlet_boost_clamp_step(
            snd_ctl_elem_value_get_integer(boost->elem, 0));
    }
    return boost->gain_step;
}

static int ensure_boost_control(
    gizlet_boost_pcm_t *boost,
    int card,
    const char *ctl_name
) {
    char hw_name[32];
    snprintf(hw_name, sizeof(hw_name), "hw:%d", card);

    int err = snd_ctl_open(&boost->ctl, hw_name, 0);
    if (err < 0) return err;

    snd_ctl_elem_id_t *id = NULL;
    snd_ctl_elem_info_t *info = NULL;
    err = snd_ctl_elem_id_malloc(&id);
    if (err < 0) goto out;
    err = snd_ctl_elem_info_malloc(&info);
    if (err < 0) goto out;
    err = snd_ctl_elem_value_malloc(&boost->elem);
    if (err < 0) goto out;

    snd_ctl_elem_id_clear(id);
    snd_ctl_elem_id_set_interface(id, SND_CTL_ELEM_IFACE_MIXER);
    snd_ctl_elem_id_set_name(id, ctl_name);

    snd_ctl_elem_info_clear(info);
    snd_ctl_elem_info_set_id(info, id);
    err = snd_ctl_elem_info(boost->ctl, info);
    if (err < 0) {
        snd_ctl_elem_info_clear(info);
        snd_ctl_elem_info_set_id(info, id);
        snd_ctl_elem_info_set_read_write(info, 1, 1);
        snd_ctl_elem_info_set_tlv_read_write(info, 1, 1);
        err = snd_ctl_add_integer_elem_set(
            boost->ctl,
            info,
            1,
            1,
            GIZLET_BOOST_MIN_STEP,
            GIZLET_BOOST_MAX_STEP,
            0);
        if (err == -EEXIST || err == -EBUSY) {
            snd_ctl_elem_info_clear(info);
            snd_ctl_elem_info_set_id(info, id);
            err = snd_ctl_elem_info(boost->ctl, info);
            if (err < 0) goto out;
        } else if (err < 0) {
            goto out;
        } else {
            unsigned int tlv[4] = {
                SND_CTL_TLVT_DB_SCALE,
                2u * (unsigned int)sizeof(unsigned int),
                (unsigned int)GIZLET_BOOST_MIN_DB_CENTI,
                (unsigned int)GIZLET_BOOST_STEP_DB_CENTI,
            };
            snd_ctl_elem_info_get_id(info, id);
            err = snd_ctl_elem_tlv_write(boost->ctl, id, tlv);
            if (err < 0) goto out;
            snd_ctl_elem_value_clear(boost->elem);
            snd_ctl_elem_value_set_id(boost->elem, id);
            snd_ctl_elem_value_set_integer(boost->elem, 0, GIZLET_BOOST_ZERO_STEP);
            err = snd_ctl_elem_write(boost->ctl, boost->elem);
            if (err < 0) goto out;
        }
    }

    snd_ctl_elem_info_get_id(info, id);
    snd_ctl_elem_value_clear(boost->elem);
    snd_ctl_elem_value_set_id(boost->elem, id);
    boost->gain_step = GIZLET_BOOST_ZERO_STEP;
    read_control_step(boost);
    err = 0;

out:
    if (info) snd_ctl_elem_info_free(info);
    if (id) snd_ctl_elem_id_free(id);
    return err;
}

static int gizlet_boost_init(snd_pcm_extplug_t *ext) {
    gizlet_boost_pcm_t *boost = (gizlet_boost_pcm_t *)ext->private_data;
    gizlet_boost_state_reset(&boost->dsp);
    read_control_step(boost);
    return 0;
}

static snd_pcm_sframes_t gizlet_boost_transfer(
    snd_pcm_extplug_t *ext,
    const snd_pcm_channel_area_t *dst_areas,
    snd_pcm_uframes_t dst_offset,
    const snd_pcm_channel_area_t *src_areas,
    snd_pcm_uframes_t src_offset,
    snd_pcm_uframes_t size
) {
    gizlet_boost_pcm_t *boost = (gizlet_boost_pcm_t *)ext->private_data;
    long step = read_control_step(boost);
    unsigned int channels = ext->channels;

    if (step == GIZLET_BOOST_ZERO_STEP || channels == 0 || channels > GIZLET_BOOST_MAX_CH) {
        gizlet_boost_state_reset(&boost->dsp);
        (void)snd_pcm_areas_copy(
            dst_areas, dst_offset, src_areas, src_offset, channels, size, ext->format);
        return (snd_pcm_sframes_t)size;
    }

    uint8_t *dst_ptrs[GIZLET_BOOST_MAX_CH];
    size_t dst_steps[GIZLET_BOOST_MAX_CH];
    const uint8_t *src_ptrs[GIZLET_BOOST_MAX_CH];
    size_t src_steps[GIZLET_BOOST_MAX_CH];

    for (unsigned int c = 0; c < channels; c++) {
        size_t d_step = dst_areas[c].step / 8u;
        size_t s_step = src_areas[c].step / 8u;
        dst_ptrs[c] = (uint8_t *)dst_areas[c].addr +
            (dst_areas[c].first / 8u) + (size_t)dst_offset * d_step;
        dst_steps[c] = d_step;
        src_ptrs[c] = (const uint8_t *)src_areas[c].addr +
            (src_areas[c].first / 8u) + (size_t)src_offset * s_step;
        src_steps[c] = s_step;
    }

    gizlet_boost_process_strided(
        &boost->dsp,
        dst_ptrs,
        dst_steps,
        src_ptrs,
        src_steps,
        (size_t)size,
        (size_t)channels,
        step,
        ext->rate);

    return (snd_pcm_sframes_t)size;
}

static int gizlet_boost_close(snd_pcm_extplug_t *ext) {
    gizlet_boost_pcm_t *boost = (gizlet_boost_pcm_t *)ext->private_data;
    if (boost->elem) snd_ctl_elem_value_free(boost->elem);
    if (boost->ctl) snd_ctl_close(boost->ctl);
    free(boost);
    return 0;
}

static const snd_pcm_extplug_callback_t gizlet_boost_callback = {
    .init = gizlet_boost_init,
    .transfer = gizlet_boost_transfer,
    .close = gizlet_boost_close,
};

static int parse_card_config(snd_config_t *n, int *card_out) {
    long card_idx = -1;
    if (snd_config_get_integer(n, &card_idx) == 0) {
        if (card_idx < 0 || card_idx > 255) return -EINVAL;
        *card_out = (int)card_idx;
        return 0;
    }
    const char *card_str = NULL;
    int err = snd_config_get_string(n, &card_str);
    if (err < 0) return err;
    int idx = snd_card_get_index(card_str);
    if (idx < 0) return idx;
    *card_out = idx;
    return 0;
}

SND_PCM_PLUGIN_DEFINE_FUNC(gizlet_boost) {
    if (stream != SND_PCM_STREAM_PLAYBACK) return -EINVAL;

    snd_config_t *sconf = NULL;
    int card = 0;
    const char *ctl_name = GIZLET_BOOST_DEFAULT_CTL;

    snd_config_iterator_t i, next;
    snd_config_for_each(i, next, conf) {
        snd_config_t *n = snd_config_iterator_entry(i);
        const char *id = NULL;
        if (snd_config_get_id(n, &id) < 0 || !id) continue;
        if (strcmp(id, "comment") == 0 || strcmp(id, "type") == 0 || strcmp(id, "hint") == 0) {
            continue;
        }
        if (strcmp(id, "slave") == 0) {
            sconf = n;
            continue;
        }
        if (strcmp(id, "card") == 0) {
            int err = parse_card_config(n, &card);
            if (err < 0) {
                SNDERR("gizlet_boost: invalid card config");
                return err;
            }
            continue;
        }
        if (strcmp(id, "control") == 0) {
            int err = snd_config_get_string(n, &ctl_name);
            if (err < 0 || !ctl_name || !ctl_name[0]) {
                SNDERR("gizlet_boost: invalid control config");
                return err < 0 ? err : -EINVAL;
            }
            continue;
        }
        SNDERR("gizlet_boost: unknown field %s", id);
        return -EINVAL;
    }

    if (!sconf) {
        SNDERR("gizlet_boost: missing slave configuration");
        return -EINVAL;
    }

    gizlet_boost_pcm_t *boost = calloc(1, sizeof(*boost));
    if (!boost) return -ENOMEM;

    int err = ensure_boost_control(boost, card, ctl_name);
    if (err < 0) {
        if (boost->elem) snd_ctl_elem_value_free(boost->elem);
        if (boost->ctl) snd_ctl_close(boost->ctl);
        free(boost);
        return err;
    }

    boost->ext.version = SND_PCM_EXTPLUG_VERSION;
    boost->ext.name = "Gizlet Boost Limiter Plugin";
    boost->ext.callback = &gizlet_boost_callback;
    boost->ext.private_data = boost;

    err = snd_pcm_extplug_create(&boost->ext, name, root, sconf, stream, mode);
    if (err < 0) {
        if (boost->elem) snd_ctl_elem_value_free(boost->elem);
        if (boost->ctl) snd_ctl_close(boost->ctl);
        free(boost);
        return err;
    }

    static const unsigned int formats[] = {SND_PCM_FORMAT_S16_LE};
    err = snd_pcm_extplug_set_param_list(
        &boost->ext, SND_PCM_EXTPLUG_HW_FORMAT, 1, formats);
    if (err >= 0) {
        err = snd_pcm_extplug_set_slave_param_list(
            &boost->ext, SND_PCM_EXTPLUG_HW_FORMAT, 1, formats);
    }
    if (err < 0) {
        snd_pcm_extplug_delete(&boost->ext);
        return err;
    }

    *pcmp = boost->ext.pcm;
    return 0;
}

SND_PCM_PLUGIN_SYMBOL(gizlet_boost);
