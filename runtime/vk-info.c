// gizlet-vk-info: enumerates the Vulkan physical devices the runtime's Mesa
// ICDs expose and reports instance VK_KHR_display and device VK_KHR_swapchain
// support.
//
// With a Panfrost render node (/dev/dri/renderD*) and
// PAN_I_WANT_A_BROKEN_VULKAN_DRIVER=1 on Mali-G31 (Bifrost v7), PanVK reports
// Mali-G31 alongside Lavapipe. Without a GPU render node, as in QEMU, Lavapipe
// reports llvmpipe on the CPU. libvulkan.so.1 is opened with dlopen so this
// builds without Vulkan headers in the build VM.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#ifdef GIZLET_G31_DEV
#define VK_NO_PROTOTYPES
#include <vulkan/vulkan_core.h>
#else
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

#endif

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

#ifdef GIZLET_G31_DEV
#include "g31_probe.h"
#include "g31_compute_words.h"

static bool readback_ok(const unsigned char *bytes, size_t size, size_t offset, uint32_t expected) {
    if (offset > size || size - offset < sizeof(expected)) return false;
    uint32_t result;
    memcpy(&result, bytes + offset, sizeof(result));
    if (result != expected) return false;
    for (size_t i = 0; i < size; ++i) {
        if ((i < offset || i >= offset + sizeof(result)) && bytes[i] != 0x3c) return false;
    }
    return true;
}

#define INSTANCE_API(X) \
    X(DestroyInstance) X(EnumeratePhysicalDevices) X(GetPhysicalDeviceProperties) \
    X(GetPhysicalDeviceMemoryProperties) X(GetPhysicalDeviceQueueFamilyProperties) \
    X(CreateDevice) X(GetDeviceProcAddr)
#define DEVICE_API(X) \
    X(DestroyDevice) X(GetDeviceQueue) X(CreateBuffer) X(GetBufferMemoryRequirements) \
    X(AllocateMemory) X(BindBufferMemory) X(MapMemory) X(UnmapMemory) X(CreateShaderModule) \
    X(CreateDescriptorSetLayout) X(CreatePipelineLayout) X(CreateComputePipelines) \
    X(CreateDescriptorPool) X(AllocateDescriptorSets) X(UpdateDescriptorSets) \
    X(CreateCommandPool) X(AllocateCommandBuffers) X(BeginCommandBuffer) X(CmdBindPipeline) \
    X(CmdBindDescriptorSets) X(CmdPushConstants) X(CmdDispatch) X(CmdPipelineBarrier) \
    X(EndCommandBuffer) X(CreateFence) X(QueueSubmit) X(WaitForFences) X(DestroyFence) \
    X(DestroyCommandPool) X(DestroyDescriptorPool) X(DestroyPipeline) X(DestroyPipelineLayout) \
    X(DestroyDescriptorSetLayout) X(DestroyShaderModule) X(DestroyBuffer) X(FreeMemory)

static int compute(void *loader, const char *root, int diagnostic) {
    const char *const mapped[] = { "libvulkan.so.1", "libvulkan_g31.so", "libg31_core.so.1" };
    int status = 2;
    VkInstance instance = VK_NULL_HANDLE;
    VkPhysicalDevice gpu = VK_NULL_HANDLE;
    VkDevice device = VK_NULL_HANDLE;
    VkBuffer buffer = VK_NULL_HANDLE;
    VkQueue queue = VK_NULL_HANDLE;
    VkDeviceMemory memory = VK_NULL_HANDLE;
    VkShaderModule module = VK_NULL_HANDLE;
    VkDescriptorSetLayout set_layout = VK_NULL_HANDLE;
    VkDescriptorPool descriptors = VK_NULL_HANDLE;
    VkDescriptorSet set = VK_NULL_HANDLE;
    VkPipelineLayout layout = VK_NULL_HANDLE;
    VkPipeline pipeline = VK_NULL_HANDLE;
    VkCommandPool commands = VK_NULL_HANDLE;
    VkCommandBuffer cmd = VK_NULL_HANDLE;
    VkFence fence = VK_NULL_HANDLE;
    void *data = NULL;
    const uint32_t offset = 256, bytes = 512;
    const uint32_t values[2] = { 73013, 53 };
    const uint32_t expected = values[0] * 17u + values[1];

#define DECLARE(name) PFN_vk##name name = NULL;
    INSTANCE_API(DECLARE)
    DEVICE_API(DECLARE)
#undef DECLARE
#define CHECK(expr) do { if (!(expr)) { \
    fprintf(stderr, "gizlet-vk-info: G31 check failed at %s\n", #expr); goto done; \
} } while (0)
#define VK(call) do { VkResult result = (call); if (result != VK_SUCCESS) { \
    fprintf(stderr, "gizlet-vk-info: %s returned %d\n", #call, result); goto done; \
} } while (0)
    PFN_vkGetInstanceProcAddr GetInstanceProcAddr = symbol(loader, "vkGetInstanceProcAddr");
    CHECK(GetInstanceProcAddr);
    PFN_vkCreateInstance CreateInstance = (PFN_vkCreateInstance)GetInstanceProcAddr(NULL, "vkCreateInstance");
    CHECK(CreateInstance);
    const VkApplicationInfo app = { .sType=VK_STRUCTURE_TYPE_APPLICATION_INFO,
        .pApplicationName="Gizlet G31 compute probe", .apiVersion=VK_API_VERSION_1_3 };
    const VkInstanceCreateInfo launch = { .sType=VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, .pApplicationInfo=&app };
    VK(CreateInstance(&launch, NULL, &instance));
#define GET_INSTANCE(name) name = (PFN_vk##name)GetInstanceProcAddr(instance, "vk" #name); CHECK(name);
    INSTANCE_API(GET_INSTANCE)
#undef GET_INSTANCE
    CHECK(g31_loaded(root, mapped, sizeof(mapped)/sizeof(mapped[0])));
    uint32_t count = 0;
    VK(EnumeratePhysicalDevices(instance, &count, NULL));
    CHECK(count == 1);
    VK(EnumeratePhysicalDevices(instance, &count, &gpu));
    CHECK(count == 1 && gpu);
    VkPhysicalDeviceProperties props = {0};
    GetPhysicalDeviceProperties(gpu, &props);
    props.deviceName[sizeof(props.deviceName)-1] = 0;
    CHECK(props.deviceType == VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU &&
          props.vendorID == 0x13b5 && props.deviceID <= 0xffff && (props.deviceID & 0xf00f) == 0x7003 &&
          strstr(props.deviceName, "Mali-G31") && strstr(props.deviceName, "Gizlet"));
    if (!diagnostic) {
        CHECK(VK_API_VERSION_VARIANT(props.apiVersion) == 0 && props.apiVersion >= VK_API_VERSION_1_3);
    }
    CHECK(props.limits.minStorageBufferOffsetAlignment &&
          offset % props.limits.minStorageBufferOffsetAlignment == 0 && props.limits.maxPushConstantsSize >= sizeof(values));
    uint32_t families = 0;
    GetPhysicalDeviceQueueFamilyProperties(gpu, &families, NULL);
    VkQueueFamilyProperties found[32];
    CHECK(families && families <= sizeof(found)/sizeof(found[0]));
    GetPhysicalDeviceQueueFamilyProperties(gpu, &families, found);
    uint32_t family = 0;
    while (family < families && (!found[family].queueCount || !(found[family].queueFlags & VK_QUEUE_COMPUTE_BIT))) ++family;
    CHECK(family < families);
    const float priority = 1.0f;
    const VkDeviceQueueCreateInfo q = { .sType=VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
        .queueFamilyIndex=family, .queueCount=1, .pQueuePriorities=&priority };
    const VkDeviceCreateInfo create = { .sType=VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
        .queueCreateInfoCount=1, .pQueueCreateInfos=&q };
    VK(CreateDevice(gpu, &create, NULL, &device));
#define GET_DEVICE(name) name = (PFN_vk##name)GetDeviceProcAddr(device, "vk" #name); CHECK(name);
    DEVICE_API(GET_DEVICE)
#undef GET_DEVICE
    GetDeviceQueue(device, family, 0, &queue);
    CHECK(queue);
    status = 1;
    const VkBufferCreateInfo b = { .sType=VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
        .size=bytes, .usage=VK_BUFFER_USAGE_STORAGE_BUFFER_BIT, .sharingMode=VK_SHARING_MODE_EXCLUSIVE };
    VK(CreateBuffer(device, &b, NULL, &buffer));
    VkMemoryRequirements requirements = {0};
    GetBufferMemoryRequirements(device, buffer, &requirements);
    VkPhysicalDeviceMemoryProperties memory_types = {0};
    GetPhysicalDeviceMemoryProperties(gpu, &memory_types);
    const VkMemoryPropertyFlags host = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
    uint32_t type = 0;
    CHECK(memory_types.memoryTypeCount <= VK_MAX_MEMORY_TYPES && requirements.size >= bytes);
    while (type < memory_types.memoryTypeCount && (!(requirements.memoryTypeBits & (1u<<type)) ||
           (memory_types.memoryTypes[type].propertyFlags & host) != host)) ++type;
    CHECK(type < memory_types.memoryTypeCount);
    const VkMemoryAllocateInfo allocation = { .sType=VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
        .allocationSize=requirements.size, .memoryTypeIndex=type };
    VK(AllocateMemory(device, &allocation, NULL, &memory));
    VK(BindBufferMemory(device, buffer, memory, 0));
    VK(MapMemory(device, memory, 0, bytes, 0, &data));
    CHECK(data);
    memset(data, 0x3c, bytes);
    UnmapMemory(device, memory);
    const VkShaderModuleCreateInfo shader = { .sType=VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
        .codeSize=sizeof(g31_shader), .pCode=g31_shader };
    VK(CreateShaderModule(device, &shader, NULL, &module));
    const VkDescriptorSetLayoutBinding binding = { .binding=0, .descriptorCount=1,
        .descriptorType=VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, .stageFlags=VK_SHADER_STAGE_COMPUTE_BIT };
    const VkDescriptorSetLayoutCreateInfo schema = { .sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
        .bindingCount=1, .pBindings=&binding };
    VK(CreateDescriptorSetLayout(device, &schema, NULL, &set_layout));
    const VkPushConstantRange push = { .stageFlags=VK_SHADER_STAGE_COMPUTE_BIT, .size=sizeof(values) };
    const VkPipelineLayoutCreateInfo shape = { .sType=VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
        .setLayoutCount=1, .pSetLayouts=&set_layout, .pushConstantRangeCount=1, .pPushConstantRanges=&push };
    VK(CreatePipelineLayout(device, &shape, NULL, &layout));
    const VkComputePipelineCreateInfo program = { .sType=VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
        .stage={ .sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
                 .stage=VK_SHADER_STAGE_COMPUTE_BIT, .module=module, .pName="main" }, .layout=layout };
    VK(CreateComputePipelines(device, VK_NULL_HANDLE, 1, &program, NULL, &pipeline));
    const VkDescriptorPoolSize sizes = { VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1 };
    const VkDescriptorPoolCreateInfo pool = { .sType=VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
        .maxSets=1, .poolSizeCount=1, .pPoolSizes=&sizes };
    VK(CreateDescriptorPool(device, &pool, NULL, &descriptors));
    const VkDescriptorSetAllocateInfo set_info = { .sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
        .descriptorPool=descriptors, .descriptorSetCount=1, .pSetLayouts=&set_layout };
    VK(AllocateDescriptorSets(device, &set_info, &set));
    const VkDescriptorBufferInfo view = { buffer, offset, sizeof(expected) };
    const VkWriteDescriptorSet write = { .sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
        .dstSet=set, .descriptorCount=1, .descriptorType=VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, .pBufferInfo=&view };
    UpdateDescriptorSets(device, 1, &write, 0, NULL);
    const VkCommandPoolCreateInfo create_commands = { .sType=VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
        .queueFamilyIndex=family };
    VK(CreateCommandPool(device, &create_commands, NULL, &commands));
    const VkCommandBufferAllocateInfo record = { .sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
        .commandPool=commands, .level=VK_COMMAND_BUFFER_LEVEL_PRIMARY, .commandBufferCount=1 };
    VK(AllocateCommandBuffers(device, &record, &cmd));
    const VkCommandBufferBeginInfo begin = { .sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
        .flags=VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT };
    VK(BeginCommandBuffer(cmd, &begin));
    CmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, pipeline);
    CmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, layout, 0, 1, &set, 0, NULL);
    CmdPushConstants(cmd, layout, VK_SHADER_STAGE_COMPUTE_BIT, 0, sizeof(values), values);
    CmdDispatch(cmd, 1, 1, 1);
    const VkMemoryBarrier barrier = { .sType=VK_STRUCTURE_TYPE_MEMORY_BARRIER,
        .srcAccessMask=VK_ACCESS_SHADER_WRITE_BIT, .dstAccessMask=VK_ACCESS_HOST_READ_BIT };
    CmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT, VK_PIPELINE_STAGE_HOST_BIT,
                       0, 1, &barrier, 0, NULL, 0, NULL);
    VK(EndCommandBuffer(cmd));
    const VkFenceCreateInfo create_fence = { .sType=VK_STRUCTURE_TYPE_FENCE_CREATE_INFO };
    VK(CreateFence(device, &create_fence, NULL, &fence));
    const VkSubmitInfo submit = { .sType=VK_STRUCTURE_TYPE_SUBMIT_INFO,
        .commandBufferCount=1, .pCommandBuffers=&cmd };
    VK(QueueSubmit(queue, 1, &submit, fence));
    VkResult waited = WaitForFences(device, 1, &fence, VK_TRUE, UINT64_C(5000000000));
    if (waited != VK_SUCCESS) {
        // Never free resources whose completion could not be confirmed.
        // The standalone probe exits and kernel job references protect its BOs.
        fprintf(stderr, "gizlet-vk-info: fence did not complete successfully (%d)\n", waited);
        return 1;
    }
    data = NULL;
    VK(MapMemory(device, memory, 0, bytes, 0, &data));
    CHECK(data);
    const bool correct = readback_ok(data, bytes, offset, expected);
    UnmapMemory(device, memory);
    CHECK(correct && g31_loaded(root, mapped, sizeof(mapped)/sizeof(mapped[0])));
    status = 0;
done:
    if (fence) DestroyFence(device, fence, NULL);
    if (commands) DestroyCommandPool(device, commands, NULL);
    if (descriptors) DestroyDescriptorPool(device, descriptors, NULL);
    if (pipeline) DestroyPipeline(device, pipeline, NULL);
    if (layout) DestroyPipelineLayout(device, layout, NULL);
    if (set_layout) DestroyDescriptorSetLayout(device, set_layout, NULL);
    if (module) DestroyShaderModule(device, module, NULL);
    if (buffer) DestroyBuffer(device, buffer, NULL);
    if (memory) FreeMemory(device, memory, NULL);
    if (device && DestroyDevice) DestroyDevice(device, NULL);
    if (instance && DestroyInstance) DestroyInstance(instance, NULL);
    if (!status) puts(diagnostic ? "G31 diagnostic compute readback: ok" : "G31 compute readback: ok");
    return status;
#undef CHECK
#undef VK
}
#endif

int main(int argc, char **argv) {
    int requested = argc >= 2 && !strcmp(argv[1], "--g31-compute");
    int diagnostic = requested && argc == 3 && !strcmp(argv[2], "--diagnostic");
    if (argc != 1 && !(requested && (argc == 2 || diagnostic))) {
        fputs("usage: gizlet-vk-info [--g31-compute [--diagnostic]]\n", stderr);
        return 2;
    }
    if (requested) {
#ifdef GIZLET_G31_DEV
        const char *mode = getenv("G31_DIAGNOSTIC");
        char root[PATH_MAX];
        if (diagnostic != (mode && !strcmp(mode, "1")) || !g31_payload(root)) {
            fputs("gizlet-vk-info: G31 runtime or diagnostic mode mismatch\n", stderr);
            return 2;
        }
        void *loader = dlopen("libvulkan.so.1", RTLD_NOW | RTLD_LOCAL);
        if (!loader) { fprintf(stderr, "gizlet-vk-info: %s\n", dlerror()); return 2; }
        return compute(loader, root, diagnostic);
#else
        return 2;
#endif
    }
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
