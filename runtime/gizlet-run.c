/* gizlet-run PROGRAM [ARGUMENTS]: runs PROGRAM against this Gizlet runtime.
 *
 * The runtime's own glibc loader starts the program with the runtime's
 * libraries, so it does not depend on the read-only base's glibc. EGL, GLES and
 * GBM come from the runtime's Mesa: the GPU's driver where the kernel offers
 * one (Panfrost on the R36S), llvmpipe on the CPU otherwise.
 */
#define _GNU_SOURCE
#include <ctype.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <sys/stat.h>
#include <unistd.h>

static bool is_dir(const char *path) {
    struct stat st;
    return stat(path, &st) == 0 && S_ISDIR(st.st_mode);
}

static bool is_file(const char *path) {
    struct stat st;
    return stat(path, &st) == 0 && S_ISREG(st.st_mode);
}

static bool is_writable_dir(const char *path) {
    return is_dir(path) && access(path, W_OK) == 0;
}

static bool is_char_dev(const char *path) {
    struct stat st;
    return stat(path, &st) == 0 && S_ISCHR(st.st_mode);
}

static bool uevent_has_driver(const char *path, const char *driver) {
    FILE *f = fopen(path, "r");
    if (!f) return false;
    char prefix[64];
    int pn = snprintf(prefix, sizeof(prefix), "DRIVER=%s", driver);
    if (pn <= 0 || (size_t)pn >= sizeof(prefix)) {
        fclose(f);
        return false;
    }
    char line[256];
    bool found = false;
    while (fgets(line, sizeof(line), f)) {
        char *p = line;
        size_t len = strlen(p);
        while (len > 0 && (p[len - 1] == '\n' || p[len - 1] == '\r')) {
            p[--len] = '\0';
        }
        if (strcmp(p, prefix) == 0) {
            found = true;
            break;
        }
    }
    fclose(f);
    return found;
}

static bool find_drm_render_node(const char *driver, char out[64]) {
    for (int i = 128; i <= 191; i++) {
        char uevent[96];
        char dev[64];
        snprintf(uevent, sizeof(uevent), "/sys/class/drm/renderD%d/device/uevent", i);
        snprintf(dev, sizeof(dev), "/dev/dri/renderD%d", i);
        if (uevent_has_driver(uevent, driver) && is_char_dev(dev)) {
            if (out) {
                strcpy(out, dev);
            }
            return true;
        }
    }
    return false;
}

static void find_panfrost_render_node(char out[64]) {
    if (!find_drm_render_node("panfrost", out)) {
        strcpy(out, "/dev/dri/renderD128");
    }
}

static bool has_g31_driver_bundle(const char *runtime) {
    static const char *const required[] = {
        "/drivers/g31/lib/libg31_core.so.1",
        "/drivers/g31/lib/libEGL_g31.so.0",
        "/drivers/g31/lib/libgbm.so.1",
        "/drivers/g31/share/glvnd/egl_vendor.d/50_g31.json",
        "/drivers/g31/share/vulkan/icd.d/g31_icd.json",
    };
    char buf[PATH_MAX + 96];
    for (size_t i = 0; i < sizeof(required) / sizeof(required[0]); i++) {
        int n = snprintf(buf, sizeof(buf), "%s%s", runtime, required[i]);
        if (n <= 0 || (size_t)n >= sizeof(buf) || !is_file(buf)) {
            return false;
        }
    }
    return true;
}

static bool is_mali_g31_hardware(void) {
    int fd = open("/proc/device-tree/compatible", O_RDONLY);
    if (fd < 0) return false;
    char buf[4096];
    ssize_t n = read(fd, buf, sizeof(buf) - 1);
    close(fd);
    if (n <= 0) return false;
    buf[n] = '\0';
    for (ssize_t i = 0; i < n; ) {
        const char *entry = buf + i;
        size_t len = strlen(entry);
        if (strcmp(entry, "rockchip,rk3326") == 0 ||
            strcmp(entry, "rockchip,px30") == 0 ||
            strcmp(entry, "allwinner,sun50i-h700") == 0 ||
            strcmp(entry, "allwinner,sun50i-h616") == 0) {
            return true;
        }
        i += (ssize_t)len + 1;
    }
    return false;
}

static char *trim_ascii(char *s) {
    while (*s && (*s == ' ' || *s == '\t' || *s == '\r' || *s == '\n')) s++;
    size_t len = strlen(s);
    while (len > 0 && (s[len - 1] == ' ' || s[len - 1] == '\t' ||
                       s[len - 1] == '\r' || s[len - 1] == '\n')) {
        s[--len] = '\0';
    }
    return s;
}

/* Parses device/settings/gpu-driver.ini matching launcher/src/gpu_driver.rs:
 * last `driver = ...` line wins; only `g31` (case-insensitive) enables G31. */
static bool parse_gpu_driver_ini(const char *path, bool *want_g31) {
    struct stat st;
    if (lstat(path, &st) != 0 || !S_ISREG(st.st_mode)) return false;
    FILE *f = fopen(path, "r");
    if (!f) return false;
    bool selected = false;
    bool first = true;
    char line[512];
    while (fgets(line, sizeof(line), f)) {
        char *p = line;
        if (first) {
            first = false;
            if ((unsigned char)p[0] == 0xEF &&
                (unsigned char)p[1] == 0xBB &&
                (unsigned char)p[2] == 0xBF) {
                p += 3;
            }
        }
        p = trim_ascii(p);
        if (!p[0] || p[0] == '#') continue;
        char *eq = strchr(p, '=');
        if (!eq) continue;
        *eq = '\0';
        char *key = trim_ascii(p);
        char *val = trim_ascii(eq + 1);
        if (strcasecmp(key, "driver") == 0) {
            selected = (strcasecmp(val, "g31") == 0);
        }
    }
    fclose(f);
    *want_g31 = selected;
    return true;
}

static bool read_latched_driver(const char *path, bool *want_g31) {
    struct stat st;
    if (lstat(path, &st) != 0 || !S_ISREG(st.st_mode)) return false;
    FILE *f = fopen(path, "r");
    if (!f) return false;
    char line[64];
    bool ok = false;
    if (fgets(line, sizeof(line), f)) {
        char *val = trim_ascii(line);
        if (strcasecmp(val, "g31") == 0) {
            *want_g31 = true;
            ok = true;
        } else if (strcasecmp(val, "mesa") == 0) {
            *want_g31 = false;
            ok = true;
        }
    }
    fclose(f);
    return ok;
}

static void mkdir_p(const char *path);

static void latch_driver(const char *path, bool use_g31) {
    if (!is_dir("/data/device") && !is_dir("/var/lib/gizlet/device")) return;
    mkdir_p("/run");
    if (mkdir("/run/gizlet", 0755) == 0) {
        (void)chmod("/run/gizlet", 0755);
    }
    char tmp[PATH_MAX];
    int n = snprintf(tmp, sizeof(tmp), "/run/gizlet/.gpu-driver.%ld.tmp", (long)getpid());
    if (n <= 0 || (size_t)n >= sizeof(tmp)) return;
    int fd = open(tmp, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW, 0644);
    if (fd < 0) return;
    const char *content = use_g31 ? "g31\n" : "mesa\n";
    size_t len = strlen(content);
    ssize_t wr = write(fd, content, len);
    /* Boot validation scripts run under umask 077; explicitly grant read
     * access so unprivileged apps read the same boot-latched driver. */
    int chmod_rc = fchmod(fd, 0644);
    int close_rc = close(fd);
    if (wr == (ssize_t)len && chmod_rc == 0 && close_rc == 0) {
        /* link() preserves the first boot-time latch if two processes race. */
        (void)link(tmp, path);
    }
    (void)unlink(tmp);
}

static bool resolve_use_g31(const char *runtime, bool *forced_mesa) {
    *forced_mesa = false;
    const char *sw = getenv("LIBGL_ALWAYS_SOFTWARE");
    if (sw && strcmp(sw, "1") == 0) {
        *forced_mesa = true;
        return false;
    }
    bool bundle_ok = has_g31_driver_bundle(runtime);
    const char *override = getenv("GIZLET_GPU_DRIVER");
    if (override && override[0]) {
        if (strcasecmp(override, "g31") == 0) {
            return bundle_ok;
        }
        if (strcasecmp(override, "mesa") == 0) {
            *forced_mesa = true;
            return false;
        }
    }
    if (!bundle_ok) return false;

    static const char *const latch_path = "/run/gizlet/gpu-driver";
    bool latched = false;
    if (read_latched_driver(latch_path, &latched)) {
        return latched;
    }

    bool want_g31 = false;
    if (!parse_gpu_driver_ini("/data/device/settings/gpu-driver.ini", &want_g31)) {
        (void)parse_gpu_driver_ini("/var/lib/gizlet/device/settings/gpu-driver.ini", &want_g31);
    }
    bool use_g31 = want_g31 && is_mali_g31_hardware();
    latch_driver(latch_path, use_g31);
    return use_g31;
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

    const char *sw = getenv("LIBGL_ALWAYS_SOFTWARE");
    bool force_sw = (sw && strcmp(sw, "1") == 0);
    bool has_panfrost = find_drm_render_node("panfrost", NULL);
    bool has_powervr = is_dir("/sys/module/powervr") || find_drm_render_node("powervr", NULL);
    bool has_hw_vk = !force_sw && (has_panfrost || has_powervr);

    bool forced_mesa = false;
    bool use_g31 = resolve_use_g31(runtime, &forced_mesa);
    setenv("GIZLET_GPU_DRIVER_ACTIVE", use_g31 ? "g31" : "mesa", 1);

    if (use_g31) {
        set_joined("__EGL_VENDOR_LIBRARY_DIRS", runtime, "/drivers/g31/share/glvnd/egl_vendor.d");
        unsetenv("GBM_BACKENDS_PATH");
        setenv("__GLX_VENDOR_LIBRARY_NAME", "g31", 0);
        const char *diag = getenv("G31_DIAGNOSTIC");
        if (!diag || !diag[0]) {
            setenv("G31_DIAGNOSTIC", "1", 1);
        }
        const char *node = getenv("G31_RENDER_NODE");
        if (!node || !node[0]) {
            char detected[64];
            find_panfrost_render_node(detected);
            setenv("G31_RENDER_NODE", detected, 1);
        }
        const char *vk = getenv("VK_DRIVER_FILES");
        if (!vk || !vk[0] || strstr(vk, "panfrost_icd.json") != NULL) {
            int n = has_panfrost
                ? snprintf(
                    path, sizeof(path),
                    "%s/drivers/g31/share/vulkan/icd.d/g31_icd.json",
                    runtime)
                : snprintf(
                    path, sizeof(path),
                    "%s/drivers/g31/share/vulkan/icd.d/g31_icd.json:%s/share/vulkan/icd.d/lvp_icd.json",
                    runtime, runtime);
            if (n > 0 && (size_t)n < sizeof(path)) {
                setenv("VK_DRIVER_FILES", path, 1);
            }
        }
    } else {
        set_joined("__EGL_VENDOR_LIBRARY_DIRS", runtime, "/share/glvnd/egl_vendor.d");
        set_joined("LIBGL_DRIVERS_PATH", runtime, "/lib/dri");
        set_joined("GBM_BACKENDS_PATH", runtime, "/lib/gbm");
        snprintf(path, sizeof(path), "%s/share/drirc.d", runtime);
        if (is_dir(path)) setenv("DRIRC_CONFIGDIR", path, 1);
        const char *glx = getenv("__GLX_VENDOR_LIBRARY_NAME");
        if (forced_mesa && glx && strcasecmp(glx, "g31") == 0) {
            unsetenv("__GLX_VENDOR_LIBRARY_NAME");
        }
        const char *vk = getenv("VK_DRIVER_FILES");
        bool inherited_runtime_vk = (vk && strncmp(vk, runtime, strlen(runtime)) == 0);
        if (!vk || !vk[0] ||
            (forced_mesa && strstr(vk, "g31_icd.json") != NULL) ||
            (force_sw && inherited_runtime_vk && strstr(vk, "lvp_icd.json") == NULL)) {
            int n;
            if (has_hw_vk) {
                if (has_panfrost && !has_powervr) {
                    n = snprintf(
                        path, sizeof(path),
                        "%s/share/vulkan/icd.d/panfrost_icd.json",
                        runtime);
                } else if (has_powervr && !has_panfrost) {
                    n = snprintf(
                        path, sizeof(path),
                        "%s/share/vulkan/icd.d/powervr_mesa_icd.json",
                        runtime);
                } else {
                    n = snprintf(
                        path, sizeof(path),
                        "%s/share/vulkan/icd.d/panfrost_icd.json:%s/share/vulkan/icd.d/powervr_mesa_icd.json",
                        runtime, runtime);
                }
            } else {
                n = snprintf(
                    path, sizeof(path),
                    "%s/share/vulkan/icd.d/panfrost_icd.json:%s/share/vulkan/icd.d/powervr_mesa_icd.json:%s/share/vulkan/icd.d/lvp_icd.json",
                    runtime, runtime, runtime);
            }
            if (n > 0 && (size_t)n < sizeof(path)) {
                setenv("VK_DRIVER_FILES", path, 1);
            }
        }
        const char *pan = getenv("PAN_I_WANT_A_BROKEN_VULKAN_DRIVER");
        if ((!pan || !pan[0]) && !force_sw && has_panfrost) {
            setenv("PAN_I_WANT_A_BROKEN_VULKAN_DRIVER", "1", 1);
        }
    }

    const char *pvr = getenv("PVR_I_WANT_A_BROKEN_VULKAN_DRIVER");
    if ((!pvr || !pvr[0]) && !force_sw && has_powervr) {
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
    char libdir[PATH_MAX * 2 + 64];
    int ln = snprintf(loader, sizeof(loader), "%s/lib/ld-linux-aarch64.so.1", runtime);
    int dn = use_g31
        ? snprintf(libdir, sizeof(libdir), "%s/drivers/g31/lib:%s/lib", runtime, runtime)
        : snprintf(libdir, sizeof(libdir), "%s/lib", runtime);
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
