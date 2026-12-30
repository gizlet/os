// gizlet-vk-info: enumerates the Vulkan physical devices the runtime's Mesa
// ICDs expose and reports instance VK_KHR_display and device VK_KHR_swapchain
// support.
//
// With a Panfrost render node (/dev/dri/renderD*) and
// PAN_I_WANT_A_BROKEN_VULKAN_DRIVER=1 on Mali-G31 (Bifrost v7), PanVK reports
// Mali-G31 alongside Lavapipe. Without a GPU render node, as in QEMU, Lavapipe
// reports llvmpipe on the CPU. libvulkan.so.1 is opened with dlopen so this
// builds without Vulkan headers in the build VM.
#include <dlfcn.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef int32_t VkResult;
typedef uint32_t VkFlags;
typedef uint32_t VkStructureType;
typedef void *VkInstance;
typedef void *VkPhysicalDevice;

#define VK_SUCCESS 0
#define VK_INCOMPLETE 5
#define VK_STRUCTURE_TYPE_APPLICATION_INFO 0
#define VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO 1
#define VK_MAKE_API_VERSION(variant, major, minor, patch) \
    ((((uint32_t)(variant)) << 29) | (((uint32_t)(major)) << 22) | (((uint32_t)(minor)) << 12) | ((uint32_t)(patch)))
#define VK_API_VERSION_MAJOR(v) (((uint32_t)(v) >> 22) & 0x7FU)
#define VK_API_VERSION_MINOR(v) (((uint32_t)(v) >> 12) & 0x3FFU)
#define VK_API_VERSION_PATCH(v) ((uint32_t)(v) & 0xFFFU)

typedef struct {
    VkStructureType sType;
    const void *pNext;
    const char *pApplicationName;
    uint32_t applicationVersion;
    const char *pEngineName;
    uint32_t engineVersion;
    uint32_t apiVersion;
} VkApplicationInfo;

typedef struct {
    VkStructureType sType;
    const void *pNext;
    VkFlags flags;
    const VkApplicationInfo *pApplicationInfo;
    uint32_t enabledLayerCount;
    const char *const *ppEnabledLayerNames;
    uint32_t enabledExtensionCount;
    const char *const *ppEnabledExtensionNames;
} VkInstanceCreateInfo;

typedef struct {
    char extensionName[256];
    uint32_t specVersion;
} VkExtensionProperties;

// Frozen Vulkan 1.0 header layout; limits + sparseProperties occupy bytes
// 292..823, padded generously so vkGetPhysicalDeviceProperties cannot overrun.
typedef struct {
    uint32_t apiVersion;
    uint32_t driverVersion;
    uint32_t vendorID;
    uint32_t deviceID;
    uint32_t deviceType;
    char deviceName[256];
    uint8_t pipelineCacheUUID[16];
    uint64_t rest[160];
} VkPhysicalDeviceProperties;

static int missing;

static void *symbol(void *lib, const char *name) {
    void *f = dlsym(lib, name);
    if (!f) {
        fprintf(stderr, "gizlet-vk-info: missing %s\n", name);
        missing = 1;
    }
    return f;
}

static const char *device_type_name(uint32_t t) {
    switch (t) {
        case 1: return "integrated-gpu";
        case 2: return "discrete-gpu";
        case 3: return "virtual-gpu";
        case 4: return "cpu";
        default: return "other";
    }
}

static int has_extension(const VkExtensionProperties *exts, uint32_t count, const char *name) {
    for (uint32_t i = 0; i < count; i++) {
        if (strcmp(exts[i].extensionName, name) == 0) return 1;
    }
    return 0;
}

int main(void) {
    void *vk = dlopen("libvulkan.so.1", RTLD_NOW);
    if (!vk) {
        fprintf(stderr, "gizlet-vk-info: %s\n", dlerror());
        return 1;
    }

    VkResult (*EnumerateInstanceExtensionProperties)(const char *, uint32_t *, VkExtensionProperties *) =
        symbol(vk, "vkEnumerateInstanceExtensionProperties");
    VkResult (*CreateInstance)(const VkInstanceCreateInfo *, const void *, VkInstance *) =
        symbol(vk, "vkCreateInstance");
    void (*DestroyInstance)(VkInstance, const void *) = symbol(vk, "vkDestroyInstance");
    VkResult (*EnumeratePhysicalDevices)(VkInstance, uint32_t *, VkPhysicalDevice *) =
        symbol(vk, "vkEnumeratePhysicalDevices");
    void (*GetPhysicalDeviceProperties)(VkPhysicalDevice, VkPhysicalDeviceProperties *) =
        symbol(vk, "vkGetPhysicalDeviceProperties");
    VkResult (*EnumerateDeviceExtensionProperties)(VkPhysicalDevice, const char *, uint32_t *, VkExtensionProperties *) =
        symbol(vk, "vkEnumerateDeviceExtensionProperties");
    if (missing) return 1;

    uint32_t inst_ext_count = 0;
    int khr_display = 0;
    if (EnumerateInstanceExtensionProperties(NULL, &inst_ext_count, NULL) == VK_SUCCESS && inst_ext_count > 0) {
        VkExtensionProperties *exts = calloc(inst_ext_count, sizeof(*exts));
        if (!exts) return 1;
        VkResult r = EnumerateInstanceExtensionProperties(NULL, &inst_ext_count, exts);
        if (r == VK_SUCCESS || r == VK_INCOMPLETE) {
            khr_display = has_extension(exts, inst_ext_count, "VK_KHR_display");
        }
        free(exts);
    }
    printf("instance: VK_KHR_display=%s\n", khr_display ? "yes" : "no");

    VkApplicationInfo app = {0};
    app.sType = VK_STRUCTURE_TYPE_APPLICATION_INFO;
    app.pApplicationName = "gizlet-vk-info";
    app.apiVersion = VK_MAKE_API_VERSION(0, 1, 3, 0);

    VkInstanceCreateInfo ci = {0};
    ci.sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO;
    ci.pApplicationInfo = &app;

    VkInstance instance = NULL;
    VkResult res = CreateInstance(&ci, NULL, &instance);
    if (res != VK_SUCCESS || !instance) {
        fprintf(stderr, "gizlet-vk-info: vkCreateInstance failed (%d)\n", res);
        return 1;
    }

    uint32_t dev_count = 0;
    res = EnumeratePhysicalDevices(instance, &dev_count, NULL);
    if (res != VK_SUCCESS || dev_count == 0) {
        fprintf(stderr, "gizlet-vk-info: no Vulkan physical devices (%d)\n", res);
        DestroyInstance(instance, NULL);
        return 1;
    }

    VkPhysicalDevice *devs = calloc(dev_count, sizeof(*devs));
    if (!devs) {
        DestroyInstance(instance, NULL);
        return 1;
    }
    res = EnumeratePhysicalDevices(instance, &dev_count, devs);
    if ((res != VK_SUCCESS && res != VK_INCOMPLETE) || dev_count == 0) {
        fprintf(stderr, "gizlet-vk-info: vkEnumeratePhysicalDevices failed (%d)\n", res);
        free(devs);
        DestroyInstance(instance, NULL);
        return 1;
    }

    for (uint32_t i = 0; i < dev_count; i++) {
        VkPhysicalDeviceProperties props;
        memset(&props, 0, sizeof(props));
        GetPhysicalDeviceProperties(devs[i], &props);
        props.deviceName[sizeof(props.deviceName) - 1] = '\0';

        uint32_t ext_count = 0;
        int khr_swapchain = 0;
        if (EnumerateDeviceExtensionProperties(devs[i], NULL, &ext_count, NULL) == VK_SUCCESS && ext_count > 0) {
            VkExtensionProperties *exts = calloc(ext_count, sizeof(*exts));
            if (exts) {
                VkResult er = EnumerateDeviceExtensionProperties(devs[i], NULL, &ext_count, exts);
                if (er == VK_SUCCESS || er == VK_INCOMPLETE) {
                    khr_swapchain = has_extension(exts, ext_count, "VK_KHR_swapchain");
                }
                free(exts);
            }
        }

        printf("device[%u]: %s\ntype[%u]: %s\napi[%u]: %u.%u.%u\nswapchain[%u]: %s\n",
               i, props.deviceName,
               i, device_type_name(props.deviceType),
               i, VK_API_VERSION_MAJOR(props.apiVersion), VK_API_VERSION_MINOR(props.apiVersion),
               VK_API_VERSION_PATCH(props.apiVersion),
               i, khr_swapchain ? "yes" : "no");
    }
    printf("vulkan: ok (%u)\n", dev_count);

    free(devs);
    DestroyInstance(instance, NULL);
    return 0;
}
