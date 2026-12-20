// Headless Runtime 1 probe for `gizlet diag video`. Enumerate once, then run
// each requested decoder in a separate process so a driver failure is local.
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

// The build VM has the Runtime's shared libraries but no GStreamer or SDL
// headers. Use the public GStreamer 1.x, GLib and SDL2 ABIs with opaque handles.
extern int SDL_GetNumVideoDrivers(void);
extern const char *SDL_GetVideoDriver(int index);
extern void gst_init(int *argc, char ***argv);
extern void *gst_element_factory_list_get_elements(uint64_t type, unsigned minrank);
extern int gst_element_factory_can_sink_any_caps(void *factory, const void *caps);
extern const char *gst_plugin_feature_get_plugin_name(void *feature);
extern void gst_plugin_feature_list_free(void *list);
extern void *g_list_nth_data(void *list, unsigned index);
extern void g_free(void *ptr);
extern void g_error_free(void *error);
extern char *gst_object_get_name(void *object);
extern void gst_object_unref(void *object);
extern void *gst_caps_from_string(const char *caps);
extern void gst_caps_unref(void *caps);
extern void *gst_parse_launch(const char *description, void **error);
extern void *gst_bin_get_by_name(void *bin, const char *name);
extern int gst_element_set_state(void *element, int state);
extern void g_object_set(void *object, const char *key, ...);
extern void *gst_app_sink_try_pull_sample(void *sink, uint64_t timeout_ns);
extern void *gst_sample_get_buffer(void *sample);
extern void *gst_sample_get_caps(void *sample);
extern void gst_sample_unref(void *sample);
extern size_t gst_buffer_get_size(void *buffer);
extern unsigned gst_buffer_get_flags(void *buffer);
extern int gst_structure_has_name(const void *s, const char *name);
extern void *gst_caps_get_structure(const void *caps, unsigned index);
extern int gst_structure_get_int(const void *s, const char *field, int *value);
extern const char *gst_structure_get_string(const void *s, const char *field);

// Use an explicit factory and require a raw output buffer with the expected
// dimensions. A registered factory or successful transition to PLAYING alone
// says nothing about whether the VPU can decode this bitstream.
static int decode(const char *name, const char *sample_path) {
    enum { STATE_NULL = 1, STATE_PLAYING = 4 };
    char description[512];
    int n = snprintf(description, sizeof(description),
        "filesrc name=src ! h264parse ! %s ! appsink name=sink sync=false", name);
    if (n < 0 || (size_t)n >= sizeof(description)) return 1;
    void *error = NULL;
    void *pipeline = gst_parse_launch(description, &error);
    if (error) {
        g_error_free(error);
        if (pipeline) gst_object_unref(pipeline);
        return 1;
    }
    if (!pipeline) return 1;
    void *src = gst_bin_get_by_name(pipeline, "src");
    void *sink = gst_bin_get_by_name(pipeline, "sink");
    int status = 1;
    if (!src || !sink) goto done;
    g_object_set(src, "location", sample_path, NULL);
    if (!gst_element_set_state(pipeline, STATE_PLAYING)) goto done;
    void *sample = gst_app_sink_try_pull_sample(sink, UINT64_C(3000000000));
    if (!sample) goto done;
    void *buffer = gst_sample_get_buffer(sample);
    void *caps = gst_sample_get_caps(sample);
    void *s = caps ? gst_caps_get_structure(caps, 0) : NULL;
    const char *format = s ? gst_structure_get_string(s, "format") : NULL;
    // GstVideoDecoder may deliver frames flagged as corrupt or gaps.
    enum { BUFFER_CORRUPTED = 1 << 8, BUFFER_GAP = 1 << 11 };
    int width, height;
    if (buffer && gst_buffer_get_size(buffer) && !(gst_buffer_get_flags(buffer) & (BUFFER_CORRUPTED | BUFFER_GAP)) &&
        format && gst_structure_has_name(s, "video/x-raw") &&
        gst_structure_get_int(s, "width", &width) && width == 1920 &&
        gst_structure_get_int(s, "height", &height) && height == 1080) {
        printf("frame %s\n", format);
        status = 0;
    }
    gst_sample_unref(sample);
done:
    gst_element_set_state(pipeline, STATE_NULL);
    if (src) gst_object_unref(src);
    if (sink) gst_object_unref(sink);
    gst_object_unref(pipeline);
    return status;
}

int main(int argc, char **argv) {
    if (argc != 1 && argc != 3) return 2;
    if (argc == 1) {
        for (int i = 0; i < SDL_GetNumVideoDrivers(); i++) {
            const char *driver = SDL_GetVideoDriver(i);
            if (driver) printf("sdl %s\n", driver);
        }
    }
    gst_init(NULL, NULL);
    const uint64_t video_decoders = UINT64_C(1) | (UINT64_C(1) << 49); // DECODER | MEDIA_VIDEO
    void *list = gst_element_factory_list_get_elements(video_decoders, 0);
    void *h264 = gst_caps_from_string("video/x-h264");
    int result = argc == 1 ? 0 : 2;
    for (unsigned i = 0; ; i++) {
        void *factory = g_list_nth_data(list, i);
        if (!factory) break;
        const char *plugin = gst_plugin_feature_get_plugin_name(factory);
        if (!plugin) continue;
        int hw = !strcmp(plugin, "v4l2codecs");
        char *name = gst_object_get_name(factory);
        if (!name) continue;
        int accepts = h264 && gst_element_factory_can_sink_any_caps(factory, h264);
        // Only pass factory names from the shipped plugins to gst_parse_launch.
        int candidate = accepts && (hw || !strcmp(name, "avdec_h264") || !strcmp(name, "openh264dec"));
        if (argc == 1) {
            if (hw) printf("hwdec %s\n", name);
            if (candidate) printf("h264 %s\n", name);
        } else if (candidate && !strcmp(name, argv[1])) {
            result = decode(name, argv[2]);
            g_free(name);
            break;
        }
        g_free(name);
    }
    if (h264) gst_caps_unref(h264);
    gst_plugin_feature_list_free(list);
    return result;
}
