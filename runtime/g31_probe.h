/* Runtime 1 development probes share the exact payload pins baked into the
 * image before the runtime ID is computed. No path from the build host
 * survives. The mandatory loader manifests select this mount exclusively. */
#ifndef GIZLET_G31_PROBE_H
#define GIZLET_G31_PROBE_H
#include <limits.h>
#include <openssl/evp.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>

static const struct g31_pin { const char *name, *sha; } g31_pins[] = {
#include "g31_probe_files.h"
};

static inline bool g31_verify_file(const char *file, const char *sha) {
    struct stat st;
    if (lstat(file, &st) || !S_ISREG(st.st_mode) || !st.st_size) return false;
    FILE *f = fopen(file, "rb");
    if (!f) return false;
    EVP_MD_CTX *ctx = EVP_MD_CTX_new();
    unsigned char buf[16384], digest[EVP_MAX_MD_SIZE];
    unsigned int size = 0;
    bool ok = ctx && EVP_DigestInit_ex(ctx, EVP_sha256(), NULL) == 1;
    while (ok) {
        size_t n = fread(buf, 1, sizeof(buf), f);
        if (n == 0) break;
        ok = EVP_DigestUpdate(ctx, buf, n) == 1;
    }
    ok = ok && !ferror(f) && EVP_DigestFinal_ex(ctx, digest, &size) == 1 && size == 32;
    EVP_MD_CTX_free(ctx);
    fclose(f);
    if (!ok || strlen(sha) != 64) return false;
    static const char hex[] = "0123456789abcdef";
    for (unsigned int i = 0; i < size; ++i) {
        if (sha[2*i] != hex[digest[i] >> 4] || sha[2*i+1] != hex[digest[i] & 15]) return false;
    }
    return true;
}

static inline bool g31_path(char path[PATH_MAX], const char *root, const char *relative) {
    int n = snprintf(path, PATH_MAX, "%s/%s", root, relative);
    return n > 0 && n < PATH_MAX;
}

static inline bool g31_payload(char root[PATH_MAX]) {
    const char *vk = getenv("VK_DRIVER_FILES");
    const char *egl = getenv("__EGL_VENDOR_LIBRARY_FILENAMES");
    const char *suffix = "/share/vulkan/icd.d/g31_icd.json";
    if (!vk || !egl || *vk != '/' || strchr(vk, ':') || strchr(egl, ':') ||
        strlen(vk) <= strlen(suffix) || strlen(vk) >= PATH_MAX) return false;
    size_t prefix = strlen(vk) - strlen(suffix);
    if (strcmp(vk + prefix, suffix)) return false;
    char base[PATH_MAX], path[PATH_MAX], resolved[PATH_MAX];
    memcpy(base, vk, prefix);
    base[prefix] = 0;
    if (!realpath(base, root) ||
        !g31_path(path, root, "share/glvnd/egl_vendor.d/50_g31.json") ||
        !realpath(egl, resolved) || strcmp(resolved, path)) return false;
    const char *explicit_root = getenv("GIZLET_RUNTIME_1");
    if (explicit_root && (!realpath(explicit_root, resolved) || strcmp(resolved, root))) return false;
    for (size_t i = 0; i < sizeof(g31_pins)/sizeof(g31_pins[0]); ++i) {
        if (!g31_path(path, root, g31_pins[i].name) ||
            !realpath(path, resolved) || strcmp(path, resolved) ||
            !g31_verify_file(path, g31_pins[i].sha)) {
            fprintf(stderr, "G31 payload mismatch for %s\n", g31_pins[i].name);
            return false;
        }
    }
    return true;
}

static inline bool g31_graphics_name(const char *base) {
    static const char *const prefixes[] = {
        "libg31_core.", "libEGL", "libGLES", "libGLX", "libGLdispatch.",
        "libgbm.", "libgallium", "libgl4es", "libvulkan", "libVkLayer",
    };
    for (size_t i = 0; i < sizeof(prefixes)/sizeof(prefixes[0]); ++i) {
        if (!strncmp(base, prefixes[i], strlen(prefixes[i]))) return true;
    }
    return strstr(base, "_dri.so") != NULL;
}

/* Check the actual mapped inode and canonical path. Multiple PT_LOAD
 * mappings are normal. Reject every unexpected graphics provider. */
static inline bool g31_loaded(const char *root, const char *const *sonames, size_t count) {
    enum { MAX_LIBS = 12 };
    if (!count || count > MAX_LIBS) return false;
    char expected[MAX_LIBS][PATH_MAX], lib[PATH_MAX], path[PATH_MAX];
    struct stat ids[MAX_LIBS];
    if (!g31_path(lib, root, "lib")) return false;
    for (size_t i = 0; i < count; ++i) {
        if (!g31_path(path, lib, sonames[i]) || !realpath(path, expected[i]) ||
            strncmp(expected[i], lib, strlen(lib)) || expected[i][strlen(lib)] != '/' ||
            stat(expected[i], &ids[i])) return false;
    }
    FILE *maps = fopen("/proc/self/maps", "r");
    if (!maps) return false;
    char line[PATH_MAX + 512];
    unsigned int seen = 0;
    bool ok = true;
    while (fgets(line, sizeof(line), maps)) {
        unsigned int maj, min;
        unsigned long long inode;
        int offset = 0;
        if (sscanf(line, "%*s %*s %*s %x:%x %llu %n", &maj, &min, &inode, &offset) != 3 ||
            !offset || line[offset] != '/') continue;
        char *name = line + offset;
        name[strcspn(name, "\n")] = 0;
        const char *base = strrchr(name, '/') + 1;
        if (!g31_graphics_name(base)) continue;
        size_t i = 0;
        while (i < count && strcmp(name, expected[i])) ++i;
        if (i == count || ids[i].st_ino != inode || major(ids[i].st_dev) != maj ||
            minor(ids[i].st_dev) != min) {
            fprintf(stderr, "Unexpected G31 mapping %s\n", name);
            ok = false;
            break;
        }
        seen |= 1u << i;
    }
    ok = ok && !ferror(maps) && seen == (1u << count) - 1;
    fclose(maps);
    return ok;
}
#endif
