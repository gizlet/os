// Report what the dynamic loader selected, including indirect dependencies.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <limits.h>
#include <link.h>
#include <stdio.h>
#include <stdlib.h>

static int report(struct dl_phdr_info *info, size_t size, void *arg) {
    (void)size;
    (void)arg;
    puts(info->dlpi_name);
    return 0;
}

int main(void) {
#ifdef GIZLET_G31_DEV
    if (!dlopen("libgbm.so.1", RTLD_NOW) ||
        !dlopen("libEGL_g31.so.0", RTLD_NOW) ||
        !dlopen("libvulkan_g31.so", RTLD_NOW)) {
#else
    const char *dir = getenv("GBM_BACKENDS_PATH");
    if (!dir) return 1;
    char backend[PATH_MAX];
    int n = snprintf(backend, sizeof(backend), "%s/dri_gbm.so", dir);
    if (n < 0 || (size_t)n >= sizeof(backend)) return 1;
    if (!dlopen("libgbm.so.1", RTLD_NOW) ||
        !dlopen("libEGL_mesa.so.0", RTLD_NOW) ||
        !dlopen("libGLX_mesa.so.0", RTLD_NOW) ||
        !dlopen(backend, RTLD_NOW)) {
#endif
        fprintf(stderr, "%s\n", dlerror());
        return 1;
    }
    return dl_iterate_phdr(report, NULL);
}
