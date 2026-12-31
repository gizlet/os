/* LADSPA v1.1 stereo speaker HPF and lookahead true-peak limiter plugin for
 * PipeWire's libpipewire-module-filter-chain.
 *
 * Ports (ports 0..4 keep the v1 ABI verbatim; port 5 appends hpf_hz):
 *   0: gain_db (control input, -12.0..+12.0 dB, default 0.0 dB)
 *   1: in_l    (audio input)
 *   2: in_r    (audio input)
 *   3: out_l   (audio output)
 *   4: out_r   (audio output)
 *   5: hpf_hz  (control input, 0.0..400.0 Hz, default 0.0 Hz bypass)
 *
 * Self-contained LADSPA v1.1 ABI declarations avoid any external -dev header
 * dependency in the hermetic Bazel build VM.
 */
#include <stddef.h>
#include <stdlib.h>

#include "gizlet_boost_dsp.h"
#include "ladspa_abi.h"

enum {
    PORT_GAIN_DB = 0,
    PORT_IN_L = 1,
    PORT_IN_R = 2,
    PORT_OUT_L = 3,
    PORT_OUT_R = 4,
    PORT_HPF_HZ = 5,
    PORT_COUNT = 6,
};

typedef struct gizlet_boost_ladspa {
    unsigned int sample_rate;
    const LADSPA_Data *gain_db;
    const LADSPA_Data *hpf_hz;
    const LADSPA_Data *in_l;
    const LADSPA_Data *in_r;
    LADSPA_Data *out_l;
    LADSPA_Data *out_r;
    gizlet_boost_state_t dsp;
} gizlet_boost_ladspa_t;

static LADSPA_Handle gizlet_boost_instantiate(
    const LADSPA_Descriptor *descriptor,
    unsigned long sample_rate
) {
    (void)descriptor;
    gizlet_boost_ladspa_t *inst = calloc(1, sizeof(*inst));
    if (!inst) return NULL;
    inst->sample_rate = sample_rate > 0 ? (unsigned int)sample_rate : GIZLET_BOOST_DEFAULT_RATE;
    gizlet_boost_state_reset(&inst->dsp);
    return inst;
}

static void gizlet_boost_connect_port(
    LADSPA_Handle instance,
    unsigned long port,
    LADSPA_Data *data_location
) {
    gizlet_boost_ladspa_t *inst = (gizlet_boost_ladspa_t *)instance;
    if (!inst) return;
    switch (port) {
        case PORT_GAIN_DB: inst->gain_db = data_location; break;
        case PORT_IN_L:    inst->in_l = data_location;    break;
        case PORT_IN_R:    inst->in_r = data_location;    break;
        case PORT_OUT_L:   inst->out_l = data_location;   break;
        case PORT_OUT_R:   inst->out_r = data_location;   break;
        case PORT_HPF_HZ:  inst->hpf_hz = data_location;  break;
        default: break;
    }
}

static void gizlet_boost_activate(LADSPA_Handle instance) {
    gizlet_boost_ladspa_t *inst = (gizlet_boost_ladspa_t *)instance;
    if (!inst) return;
    gizlet_boost_state_reset(&inst->dsp);
}

static void gizlet_boost_run(LADSPA_Handle instance, unsigned long sample_count) {
    gizlet_boost_ladspa_t *inst = (gizlet_boost_ladspa_t *)instance;
    if (!inst || !inst->in_l || !inst->in_r || !inst->out_l || !inst->out_r) return;
    float gain_db = inst->gain_db ? *inst->gain_db : 0.0f;
    float hpf_hz = inst->hpf_hz ? *inst->hpf_hz : 0.0f;
    gizlet_boost_process_f32_stereo_hpf(
        &inst->dsp,
        inst->out_l,
        inst->out_r,
        inst->in_l,
        inst->in_r,
        (size_t)sample_count,
        gain_db,
        hpf_hz,
        inst->sample_rate);
}

static void gizlet_boost_cleanup(LADSPA_Handle instance) {
    free(instance);
}

static const LADSPA_PortDescriptor PORT_DESCRIPTORS[PORT_COUNT] = {
    LADSPA_PORT_INPUT | LADSPA_PORT_CONTROL,
    LADSPA_PORT_INPUT | LADSPA_PORT_AUDIO,
    LADSPA_PORT_INPUT | LADSPA_PORT_AUDIO,
    LADSPA_PORT_OUTPUT | LADSPA_PORT_AUDIO,
    LADSPA_PORT_OUTPUT | LADSPA_PORT_AUDIO,
    LADSPA_PORT_INPUT | LADSPA_PORT_CONTROL,
};

static const char *const PORT_NAMES[PORT_COUNT] = {
    "gain_db",
    "in_l",
    "in_r",
    "out_l",
    "out_r",
    "hpf_hz",
};

static const LADSPA_PortRangeHint PORT_RANGE_HINTS[PORT_COUNT] = {
    {
        LADSPA_HINT_BOUNDED_BELOW | LADSPA_HINT_BOUNDED_ABOVE | LADSPA_HINT_DEFAULT_0,
        GIZLET_BOOST_MIN_DB,
        GIZLET_BOOST_MAX_DB,
    },
    {0, 0.0f, 0.0f},
    {0, 0.0f, 0.0f},
    {0, 0.0f, 0.0f},
    {0, 0.0f, 0.0f},
    {
        LADSPA_HINT_BOUNDED_BELOW | LADSPA_HINT_BOUNDED_ABOVE | LADSPA_HINT_DEFAULT_0,
        0.0f,
        GIZLET_BOOST_HPF_MAX_HZ,
    },
};

static const LADSPA_Descriptor GIZLET_BOOST_DESCRIPTOR = {
    .UniqueID = 0x475A4254UL,
    .Label = "gizlet_boost",
    .Properties = LADSPA_PROPERTY_HARD_RT_CAPABLE,
    .Name = "Gizlet Speaker Boost Limiter",
    .Maker = "Gizlet OS",
    .Copyright = "MIT",
    .PortCount = PORT_COUNT,
    .PortDescriptors = PORT_DESCRIPTORS,
    .PortNames = PORT_NAMES,
    .PortRangeHints = PORT_RANGE_HINTS,
    .ImplementationData = NULL,
    .instantiate = gizlet_boost_instantiate,
    .connect_port = gizlet_boost_connect_port,
    .activate = gizlet_boost_activate,
    .run = gizlet_boost_run,
    .run_adding = NULL,
    .set_run_adding_gain = NULL,
    .deactivate = NULL,
    .cleanup = gizlet_boost_cleanup,
};

#if defined(__GNUC__) || defined(__clang__)
__attribute__((visibility("default")))
#endif
const LADSPA_Descriptor *ladspa_descriptor(unsigned long index) {
    return index == 0 ? &GIZLET_BOOST_DESCRIPTOR : NULL;
}
