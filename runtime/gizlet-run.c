/* gizlet-run PROGRAM [ARGUMENTS]: runs PROGRAM against this Gizlet runtime.
 *
 * The runtime's own glibc loader starts the program with the runtime's
 * libraries, so it does not depend on the read-only base's glibc. EGL, GLES and
 * GBM come from the runtime's Mesa: the GPU's driver where the kernel offers
 * one (Panfrost on the R36S), llvmpipe on the CPU otherwise.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <limits.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static bool is_dir(const char *path) {
    struct stat st;
    return stat(path, &st) == 0 && S_ISDIR(st.st_mode);
}

static bool is_writable_dir(const char *path) {
    return is_dir(path) && access(path, W_OK) == 0;
}

static bool valid_id_char(unsigned char c) {
    return (c >= 'A' && c <= 'Z') || (c >= 'a' && c <= 'z') ||
           (c >= '0' && c <= '9') || c == '.' || c == '_' || c == '-';
}

static bool valid_runtime_id(const char *s, bool forbid_leading_dot) {
    if (!s || !s[0]) return false;
    if (forbid_leading_dot && s[0] == '.') return false;
    for (const unsigned char *p = (const unsigned char *)s; *p; p++) {
        if (!valid_id_char(*p)) return false;
    }
    return true;
}

static void mkdir_p(const char *path) {
    char buf[PATH_MAX];
    size_t len = strlen(path);
    if (len == 0 || len >= sizeof(buf)) return;
    memcpy(buf, path, len + 1);
    for (char *p = buf + 1; *p; p++) {
        if (*p == '/') {
            *p = '\0';
            (void)mkdir(buf, 0755);
            *p = '/';
        }
    }
    (void)mkdir(buf, 0755);
}

static void set_joined(const char *var, const char *a, const char *b) {
    char buf[PATH_MAX * 2 + 64];
    int n = snprintf(buf, sizeof(buf), "%s%s", a, b);
    if (n >= 0 && (size_t)n < sizeof(buf)) {
        setenv(var, buf, 1);
    }
}

static bool resolve_runtime_dir(const char *argv0, char out[PATH_MAX]) {
    char exe[PATH_MAX];
    if (!realpath("/proc/self/exe", exe)) {
        if (!argv0 || !realpath(argv0, exe)) return false;
    }
    /* Strip "/<prog>" then "/bin" to get the runtime root directory. */
    char *slash = strrchr(exe, '/');
    if (!slash) return false;
    *slash = '\0';
    slash = strrchr(exe, '/');
    if (!slash) return false;
    if (slash == exe) {
        out[0] = '/';
        out[1] = '\0';
    } else {
        *slash = '\0';
        if (strlen(exe) >= PATH_MAX) return false;
        strcpy(out, exe);
    }
    return true;
}

static const char *basename_of(const char *path) {
    const char *slash = strrchr(path, '/');
    return slash ? slash + 1 : path;
}

static void compute_runtime_id(const char *runtime, char out[256]) {
    static const char *const id_files[] = {"runtime-id", "release-tag"};
    for (size_t i = 0; i < sizeof(id_files) / sizeof(id_files[0]); i++) {
        char id_path[PATH_MAX + 32];
        int n = snprintf(id_path, sizeof(id_path), "%s/%s", runtime, id_files[i]);
        if (n > 0 && (size_t)n < sizeof(id_path)) {
            FILE *f = fopen(id_path, "r");
            if (f) {
                char line[256];
                if (fgets(line, sizeof(line), f)) {
                    size_t len = strlen(line);
                    bool complete = len < sizeof(line) - 1 || line[len - 1] == '\n';
                    while (len > 0 && (line[len - 1] == '\n' || line[len - 1] == '\r')) {
                        line[--len] = '\0';
                    }
                    if (complete && valid_runtime_id(line, true)) {
                        fclose(f);
                        strcpy(out, line);
                        return;
                    }
                }
                fclose(f);
            }
        }
    }

    char copy[PATH_MAX];
    snprintf(copy, sizeof(copy), "%s", runtime);
    const char *id = basename_of(copy);
    if (strcmp(id, "root") == 0) {
        char *slash = strrchr(copy, '/');
        if (slash && slash > copy) {
            *slash = '\0';
            id = basename_of(copy);
        }
    }
    while (*id == '.') id++;
    if (valid_runtime_id(id, false) && strlen(id) < 256) {
        strcpy(out, id);
    } else {
        strcpy(out, "default");
    }
}

int main(int argc, char **argv) {
    char runtime[PATH_MAX];
    if (!resolve_runtime_dir(argc > 0 ? argv[0] : NULL, runtime)) {
        fputs("gizlet-run: cannot resolve runtime directory\n", stderr);
        return 1;
    }

    char path[PATH_MAX * 3 + 512];
    snprintf(path, sizeof(path), "%s/share/fonts", runtime);
    if (is_dir(path)) {
        setenv("GIZLET_FONT_DIR", path, 1);
    } else {
        unsetenv("GIZLET_FONT_DIR");
    }

    set_joined("__EGL_VENDOR_LIBRARY_DIRS", runtime, "/share/glvnd/egl_vendor.d");
    set_joined("LIBGL_DRIVERS_PATH", runtime, "/lib/dri");
    set_joined("GBM_BACKENDS_PATH", runtime, "/lib/gbm");
    snprintf(path, sizeof(path), "%s/share/drirc.d", runtime);
    if (is_dir(path)) setenv("DRIRC_CONFIGDIR", path, 1);

    const char *vk = getenv("VK_DRIVER_FILES");
    if (!vk || !vk[0]) {
        int n = snprintf(
            path, sizeof(path),
            "%s/share/vulkan/icd.d/panfrost_icd.json:%s/share/vulkan/icd.d/powervr_mesa_icd.json:%s/share/vulkan/icd.d/lvp_icd.json",
            runtime, runtime, runtime);
        if (n > 0 && (size_t)n < sizeof(path)) {
            setenv("VK_DRIVER_FILES", path, 1);
        }
    }

    const char *pvr = getenv("PVR_I_WANT_A_BROKEN_VULKAN_DRIVER");
    if ((!pvr || !pvr[0]) && is_dir("/sys/module/powervr")) {
        setenv("PVR_I_WANT_A_BROKEN_VULKAN_DRIVER", "1", 1);
    }

    snprintf(path, sizeof(path), "%s/lib/ossl-modules", runtime);
    if (is_dir(path)) {
        setenv("OPENSSL_MODULES", path, 1);
    }

    snprintf(path, sizeof(path), "%s/lib/locale", runtime);
    if (is_dir(path)) {
        setenv("LOCPATH", path, 1);
        const char *lang = getenv("LANG");
        if (!lang || !lang[0]) {
            setenv("LANG", "C.UTF-8", 1);
        }
    }

    set_joined("ALSA_CONFIG_DIR", runtime, "/share/alsa");
    set_joined("ALSA_CONFIG_PATH", runtime, "/share/alsa/alsa.conf");
    set_joined("SPA_PLUGIN_DIR", runtime, "/lib/spa-0.2");
    set_joined("PIPEWIRE_MODULE_DIR", runtime, "/lib/pipewire-0.3");
    set_joined("PIPEWIRE_CONFIG_DIR", runtime, "/share/pipewire");
    const char *pw_runtime = getenv("PIPEWIRE_RUNTIME_DIR");
    if (!pw_runtime || !pw_runtime[0]) {
        setenv("PIPEWIRE_RUNTIME_DIR", "/run/pipewire", 1);
    }

    char cache_home[PATH_MAX];
    const char *xdg = getenv("XDG_CACHE_HOME");
    if (!xdg || !xdg[0]) {
        if (is_writable_dir("/data/device/cache") || is_writable_dir("/data/device")) {
            snprintf(cache_home, sizeof(cache_home), "/data/device/cache");
        } else if (is_writable_dir("/data/cache") || is_writable_dir("/data")) {
            snprintf(cache_home, sizeof(cache_home), "/data/cache");
        } else {
            const char *tmpdir = getenv("TMPDIR");
            if (!tmpdir || !tmpdir[0]) tmpdir = "/tmp";
            int n = snprintf(cache_home, sizeof(cache_home), "%s/gizlet-cache", tmpdir);
            if (n < 0 || (size_t)n >= sizeof(cache_home)) {
                snprintf(cache_home, sizeof(cache_home), "/tmp/gizlet-cache");
            }
        }
        setenv("XDG_CACHE_HOME", cache_home, 1);
    } else {
        int n = snprintf(cache_home, sizeof(cache_home), "%s", xdg);
        if (n < 0 || (size_t)n >= sizeof(cache_home)) {
            snprintf(cache_home, sizeof(cache_home), "/tmp/gizlet-cache");
        }
    }

    char mesa_dir[PATH_MAX + 32];
    const char *mesa_env = getenv("MESA_SHADER_CACHE_DIR");
    if (!mesa_env || !mesa_env[0]) {
        snprintf(mesa_dir, sizeof(mesa_dir), "%s/mesa", cache_home);
        setenv("MESA_SHADER_CACHE_DIR", mesa_dir, 1);
    } else {
        int n = snprintf(mesa_dir, sizeof(mesa_dir), "%s", mesa_env);
        if (n < 0 || (size_t)n >= sizeof(mesa_dir)) {
            mesa_dir[0] = '\0';
        }
    }

    char runtime_id[256];
    compute_runtime_id(runtime, runtime_id);

    char gst_dir[PATH_MAX + 32];
    snprintf(gst_dir, sizeof(gst_dir), "%s/gstreamer-1.0", cache_home);
    int rn = snprintf(path, sizeof(path), "%s/registry-%s.bin", gst_dir, runtime_id);
    if (rn > 0 && (size_t)rn < sizeof(path)) {
        setenv("GST_REGISTRY_1_0", path, 1);
    }

    if (mesa_dir[0] && !is_dir(mesa_dir)) mkdir_p(mesa_dir);
    if (!is_dir(gst_dir)) mkdir_p(gst_dir);

    set_joined("GST_PLUGIN_SYSTEM_PATH_1_0", runtime, "/lib/gstreamer-1.0");
    setenv("GST_REGISTRY_FORK", "no", 1);
    set_joined("GIO_MODULE_DIR", runtime, "/lib/gio/modules");

    if (argc < 2) {
        fputs("usage: gizlet-run PROGRAM [ARGUMENTS]\n", stderr);
        return 2;
    }

    char loader[PATH_MAX + 64];
    char libdir[PATH_MAX + 32];
    int ln = snprintf(loader, sizeof(loader), "%s/lib/ld-linux-aarch64.so.1", runtime);
    int dn = snprintf(libdir, sizeof(libdir), "%s/lib", runtime);
    if (ln <= 0 || (size_t)ln >= sizeof(loader) || dn <= 0 || (size_t)dn >= sizeof(libdir)) {
        fputs("gizlet-run: runtime path too long\n", stderr);
        return 1;
    }

    char *libpath_alloc = NULL;
    char *libpath = libdir;
    const char *caller_ld = getenv("LD_LIBRARY_PATH");
    if (caller_ld && caller_ld[0]) {
        size_t need = (size_t)dn + 1 + strlen(caller_ld) + 1;
        libpath_alloc = malloc(need);
        if (!libpath_alloc) {
            fputs("gizlet-run: out of memory\n", stderr);
            return 1;
        }
        snprintf(libpath_alloc, need, "%s:%s", libdir, caller_ld);
        libpath = libpath_alloc;
    }

    char **exec_argv = calloc((size_t)argc + 3, sizeof(char *));
    if (!exec_argv) {
        fputs("gizlet-run: out of memory\n", stderr);
        free(libpath_alloc);
        return 1;
    }
    exec_argv[0] = loader;
    exec_argv[1] = "--library-path";
    exec_argv[2] = libpath;
    for (int i = 1; i < argc; i++) {
        exec_argv[i + 2] = argv[i];
    }
    exec_argv[argc + 2] = NULL;

    execv(loader, exec_argv);
    fprintf(stderr, "gizlet-run: exec %s: %s\n", loader, strerror(errno));
    free(exec_argv);
    free(libpath_alloc);
    return 127;
}
