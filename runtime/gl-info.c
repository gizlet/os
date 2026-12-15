// gizlet-gl-info: prints the OpenGL ES renderer the runtime's Mesa provides,
// then clears an off-screen texture and reads one pixel back.
//
// With a render node (/dev/dri/renderD*), Mesa drives the GPU through GBM;
// the R36S reports Mali-G31 (Panfrost). Without one, as in QEMU, EGL's
// surfaceless platform falls back to llvmpipe on the CPU. The libraries are
// opened at run time, so this builds without EGL or GLES headers.
#define _GNU_SOURCE
#include <dirent.h>
#include <dlfcn.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

typedef void *EGLDisplay;
typedef void *EGLConfig;
typedef void *EGLContext;
typedef int32_t EGLint;
typedef unsigned EGLBoolean;
typedef unsigned EGLenum;
typedef intptr_t EGLAttrib;

#define EGL_PLATFORM_GBM_KHR 0x31D7
#define EGL_PLATFORM_SURFACELESS_MESA 0x31DD
#define EGL_NONE 0x3038
#define EGL_RENDERABLE_TYPE 0x3040
#define EGL_SURFACE_TYPE 0x3033
#define EGL_OPENGL_ES3_BIT 0x0040
#define EGL_CONTEXT_CLIENT_VERSION 0x3098
#define EGL_OPENGL_ES_API 0x30A0

#define GL_VENDOR 0x1F00
#define GL_RENDERER 0x1F01
#define GL_VERSION 0x1F02
#define GL_TEXTURE_2D 0x0DE1
#define GL_RGBA 0x1908
#define GL_UNSIGNED_BYTE 0x1401
#define GL_FRAMEBUFFER 0x8D40
#define GL_COLOR_ATTACHMENT0 0x8CE0
#define GL_FRAMEBUFFER_COMPLETE 0x8CD5
#define GL_COLOR_BUFFER_BIT 0x4000

static int missing;

static void *symbol(void *lib, const char *name) {
    void *f = dlsym(lib, name);
    if (!f) {
        fprintf(stderr, "gizlet-gl-info: missing %s\n", name);
        missing = 1;
    }
    return f;
}

// The first render node that opens, or -1.
static int render_node(char *path, size_t size) {
    DIR *dir = opendir("/dev/dri");
    struct dirent *e;
    int fd = -1;
    if (!dir) return -1;
    while (fd < 0 && (e = readdir(dir))) {
        if (strncmp(e->d_name, "renderD", 7) != 0) continue;
        snprintf(path, size, "/dev/dri/%s", e->d_name);
        fd = open(path, O_RDWR | O_CLOEXEC);
    }
    closedir(dir);
    return fd;
}

#ifdef GIZLET_G31_DEV
#include "g31_probe.h"
static int draw_and_check(void *gles) {
    unsigned (*CreateShader)(unsigned)=symbol(gles,"glCreateShader");
    void (*ShaderSource)(unsigned,int,const char *const *,const int*)=symbol(gles,"glShaderSource");
    void (*CompileShader)(unsigned)=symbol(gles,"glCompileShader");
    void (*GetShaderiv)(unsigned,unsigned,int*)=symbol(gles,"glGetShaderiv");
    unsigned (*CreateProgram)(void)=symbol(gles,"glCreateProgram");
    void (*AttachShader)(unsigned,unsigned)=symbol(gles,"glAttachShader");
    void (*LinkProgram)(unsigned)=symbol(gles,"glLinkProgram");
    void (*GetProgramiv)(unsigned,unsigned,int*)=symbol(gles,"glGetProgramiv");
    void (*UseProgram)(unsigned)=symbol(gles,"glUseProgram");
    void (*GenBuffers)(int,unsigned*)=symbol(gles,"glGenBuffers");
    void (*BindBuffer)(unsigned,unsigned)=symbol(gles,"glBindBuffer");
    void (*BufferData)(unsigned,intptr_t,const void*,unsigned)=symbol(gles,"glBufferData");
    void (*VertexAttribPointer)(unsigned,int,unsigned,unsigned char,int,const void*)=symbol(gles,"glVertexAttribPointer");
    void (*EnableVertexAttribArray)(unsigned)=symbol(gles,"glEnableVertexAttribArray");
    void (*DrawArrays)(unsigned,int,int)=symbol(gles,"glDrawArrays");
    void (*Viewport)(int,int,int,int)=symbol(gles,"glViewport");
    void (*Scissor)(int,int,int,int)=symbol(gles,"glScissor");
    void (*Enable)(unsigned)=symbol(gles,"glEnable");
    void (*ClearColor)(float,float,float,float)=symbol(gles,"glClearColor");
    void (*Clear)(unsigned)=symbol(gles,"glClear");
    void (*ReadPixels)(int,int,int,int,unsigned,unsigned,void*)=symbol(gles,"glReadPixels");
    unsigned (*Error)(void)=symbol(gles,"glGetError");
    void (*DeleteShader)(unsigned)=symbol(gles,"glDeleteShader");
    void (*DeleteProgram)(unsigned)=symbol(gles,"glDeleteProgram");
    void (*DeleteBuffers)(int,const unsigned*)=symbol(gles,"glDeleteBuffers");
    if (missing || Error()) return 0;
    const char *source[]={
        "#version 300 es\nlayout(location=0) in vec2 p; void main(){gl_Position=vec4(p,0.0,1.0);}",
        "#version 300 es\nprecision highp float; layout(location=0) out vec4 c; void main(){c=vec4(1.0,0.0,0.0,1.0);}"
    };
    unsigned program=CreateProgram();
    if (!program) return 0;
    for (int i=0;i<2;i++){
        int built=0;
        unsigned shader=CreateShader(i?0x8b30:0x8b31);
        ShaderSource(shader,1,&source[i],NULL);
        CompileShader(shader);
        GetShaderiv(shader,0x8b81,&built);
        if (!built) return 0;
        AttachShader(program,shader);
        DeleteShader(shader);
    }
    LinkProgram(program);
    int linked=0;
    GetProgramiv(program,0x8b82,&linked);
    if (!linked) return 0;
    UseProgram(program);
    static const float quad[]={-1,-1, 1,-1, -1,1, 1,-1, 1,1, -1,1};
    unsigned vbo=0;
    GenBuffers(1,&vbo);
    BindBuffer(0x8892,vbo);
    BufferData(0x8892,sizeof quad,quad,0x88e4);
    VertexAttribPointer(0,2,0x1406,0,0,NULL);
    EnableVertexAttribArray(0);
    Viewport(0,0,16,16);
    ClearColor(0,0,1,1);
    Clear(GL_COLOR_BUFFER_BIT);
    Enable(0x0c11);
    Scissor(2,3,7,5);
    DrawArrays(4,0,6);
    // Deleting names after the call must preserve the pending draw.
    DeleteBuffers(1,&vbo);
    UseProgram(0);
    DeleteProgram(program);
    unsigned char pixels[16*16][4];
    memset(pixels,0x9a,sizeof(pixels));
    ReadPixels(0,0,16,16,GL_RGBA,GL_UNSIGNED_BYTE,pixels);
    if (Error()) return 0;
    for (int y=0;y<16;y++) for (int x=0;x<16;x++) {
        const unsigned char *p=pixels[16*y+x];
        int red=x>=2 && x<9 && y>=3 && y<8;
        if (p[0]!=(red?255:0) || p[1] || p[2]!=(red?0:255) || p[3]!=255){
            fprintf(stderr,"gizlet-gl-info: unexpected pixel at %d,%d\n",x,y);
            return 0;
        }
    }
    return 1;
}
#endif

int main(int argc, char **argv) {
    if (argc == 2 && !strcmp(argv[1],"--g31-verify-payload")) {
#ifdef GIZLET_G31_DEV
        // Run after the runner establishes its mount namespace. No EGL or
        // DRM activity and no capability claim on this integrity-only path.
        char mounted[PATH_MAX];
        if (!g31_payload(mounted)) return 2;
        puts("G31 payload: ok");
        return 0;
#else
        return 2;
#endif
    }
    int requested = argc >= 2 && strcmp(argv[1], "--g31-render") == 0;
    int diagnostic = requested && argc == 3 && strcmp(argv[2], "--diagnostic") == 0;
    if (argc != 1 && !(requested && (argc == 2 || diagnostic))) {
        fputs("usage: gizlet-gl-info [--g31-verify-payload | --g31-render [--diagnostic]]\n",stderr);
        return 2;
    }
#ifdef GIZLET_G31_DEV
    char root[PATH_MAX];
    if (requested) {
        const char *setting = getenv("G31_DIAGNOSTIC");
        if (diagnostic != (setting && !strcmp(setting,"1")) || !g31_payload(root)) {
            fputs("gizlet-gl-info: G31 runtime or diagnostic mode mismatch\n", stderr);
            return 2;
        }
    }
#else
    if (requested) return 2;
#endif
    void *egl = dlopen("libEGL.so.1", RTLD_NOW);
    void *gles = egl ? dlopen("libGLESv2.so.2", RTLD_NOW) : NULL;
    void *gbm = gles ? dlopen("libgbm.so.1", RTLD_NOW) : NULL;
    if (!gbm) {
        fprintf(stderr, "gizlet-gl-info: %s\n", dlerror());
        return 1;
    }
    EGLDisplay (*GetPlatformDisplay)(EGLenum, void *, const EGLAttrib *) = symbol(egl, "eglGetPlatformDisplay");
    EGLBoolean (*Initialize)(EGLDisplay, EGLint *, EGLint *) = symbol(egl, "eglInitialize");
    EGLBoolean (*BindAPI)(EGLenum) = symbol(egl, "eglBindAPI");
    EGLBoolean (*ChooseConfig)(EGLDisplay, const EGLint *, EGLConfig *, EGLint, EGLint *) = symbol(egl, "eglChooseConfig");
    EGLContext (*CreateContext)(EGLDisplay, EGLConfig, EGLContext, const EGLint *) = symbol(egl, "eglCreateContext");
    EGLBoolean (*MakeCurrent)(EGLDisplay, void *, void *, EGLContext) = symbol(egl, "eglMakeCurrent");
    EGLint (*GetError)(void) = symbol(egl, "eglGetError");
    EGLBoolean (*Terminate)(EGLDisplay) = symbol(egl, "eglTerminate");
    void *(*CreateDevice)(int) = symbol(gbm, "gbm_create_device");
    const char *(*GetString)(unsigned) = symbol(gles, "glGetString");
    void (*GenTextures)(int, unsigned *) = symbol(gles, "glGenTextures");
    void (*BindTexture)(unsigned, unsigned) = symbol(gles, "glBindTexture");
    void (*TexImage2D)(unsigned, int, int, int, int, int, unsigned, unsigned, const void *) = symbol(gles, "glTexImage2D");
    void (*GenFramebuffers)(int, unsigned *) = symbol(gles, "glGenFramebuffers");
    void (*BindFramebuffer)(unsigned, unsigned) = symbol(gles, "glBindFramebuffer");
    void (*FramebufferTexture2D)(unsigned, unsigned, unsigned, unsigned, int) = symbol(gles, "glFramebufferTexture2D");
    unsigned (*CheckFramebufferStatus)(unsigned) = symbol(gles, "glCheckFramebufferStatus");
    void (*ClearColor)(float, float, float, float) = symbol(gles, "glClearColor");
    void (*Clear)(unsigned) = symbol(gles, "glClear");
    void (*ReadPixels)(int, int, int, int, unsigned, unsigned, void *) = symbol(gles, "glReadPixels");
    if (missing) return 1;

    char node[300] = "";
    int fd = render_node(node, sizeof node);
    if (requested && fd < 0) {
        fputs("gizlet-gl-info: missing DRM render node\n",stderr);
        return 2;
    }
    EGLDisplay display;
    void *device = NULL;
    if (fd >= 0) {
        device = CreateDevice(fd);
        printf("platform: gbm on %s\n", node);
        display = device ? GetPlatformDisplay(EGL_PLATFORM_GBM_KHR, device, NULL) : NULL;
    } else {
        printf("platform: surfaceless (no render node)\n");
        display = GetPlatformDisplay(EGL_PLATFORM_SURFACELESS_MESA, NULL, NULL);
    }
    EGLint major = 0, minor = 0, count = 0;
    EGLConfig config = NULL;
    // Rendering goes to a texture, so any surface type will do: the surfaceless
    // platform has no window configs, while EGL asks for one by default.
    const EGLint config_attribs[] = {EGL_RENDERABLE_TYPE, EGL_OPENGL_ES3_BIT, EGL_SURFACE_TYPE, 0, EGL_NONE};
    const EGLint context_attribs[] = {EGL_CONTEXT_CLIENT_VERSION, 3, EGL_NONE};
    const EGLint es32[] = {EGL_CONTEXT_CLIENT_VERSION, 3, 0x30fb, 2, EGL_NONE};
    if (!display) {
        fprintf(stderr, "gizlet-gl-info: no EGL display (0x%x)\n", GetError());
        return 1;
    }
    if (!Initialize(display, &major, &minor)) {
        fprintf(stderr, "gizlet-gl-info: eglInitialize failed (0x%x)\n", GetError());
        return 1;
    }
    if (!BindAPI(EGL_OPENGL_ES_API)) {
        fprintf(stderr, "gizlet-gl-info: no OpenGL ES API (0x%x)\n", GetError());
        return 1;
    }
    // Without a matching config, Mesa still makes a context (EGL_KHR_no_config_context).
    if (!ChooseConfig(display, config_attribs, &config, 1, &count) || count < 1) config = NULL;
    EGLContext context = CreateContext(display, config, NULL,
        (requested && !diagnostic) ? es32 : context_attribs);
    if (!context || !MakeCurrent(display, NULL, NULL, context)) {
        fprintf(stderr, "gizlet-gl-info: no OpenGL ES 3.0 context (0x%x)\n", GetError());
        return 1;
    }
    const char *vendor=GetString(GL_VENDOR), *renderer=GetString(GL_RENDERER);
    const char *version=diagnostic?"unqualified":GetString(GL_VERSION);
    if (!vendor || !renderer || !version) return 2;
    printf("egl: %d.%d\nvendor: %s\nrenderer: %s\nversion: %s\n",
           major,minor,vendor,renderer,version);
#ifdef GIZLET_G31_DEV
    const char *const required[] = {
        "libEGL.so.1","libGLESv2.so.2","libGLdispatch.so.0","libEGL_g31.so.0",
        "libgbm.so.1","libg31_core.so.1"
    };
    if (requested && (strcmp(vendor,"Gizlet") || strcmp(renderer,"Mali-G31 (Gizlet G31)") ||
        (!diagnostic && strncmp(version,"OpenGL ES 3.2",13)) ||
        !g31_loaded(root,required,sizeof required / sizeof required[0]))) return 2;
#endif

    unsigned texture = 0, framebuffer = 0;
    unsigned char pixel[4] = {0};
    GenTextures(1, &texture);
    BindTexture(GL_TEXTURE_2D, texture);
    TexImage2D(GL_TEXTURE_2D, 0, GL_RGBA, 16, 16, 0, GL_RGBA, GL_UNSIGNED_BYTE, NULL);
    GenFramebuffers(1, &framebuffer);
    BindFramebuffer(GL_FRAMEBUFFER, framebuffer);
    FramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, texture, 0);
    if (CheckFramebufferStatus(GL_FRAMEBUFFER) != GL_FRAMEBUFFER_COMPLETE) {
        fprintf(stderr, "gizlet-gl-info: incomplete framebuffer\n");
        return 1;
    }
    ClearColor(0.25f, 0.5f, 0.75f, 1.0f);
    Clear(GL_COLOR_BUFFER_BIT);
    ReadPixels(0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, pixel);
    int ok = pixel[0] >= 63 && pixel[0] <= 65 && pixel[1] >= 127 && pixel[1] <= 129 && pixel[2] >= 190 &&
             pixel[2] <= 192;
    printf("render: %s (%u %u %u)\n", ok ? "ok" : "wrong", pixel[0], pixel[1], pixel[2]);
#ifdef GIZLET_G31_DEV
    if (requested) {
        EGLBoolean (*DestroyContext)(EGLDisplay,EGLContext)=symbol(egl,"eglDestroyContext");
        void (*DestroyDevice)(void *)=symbol(gbm,"gbm_device_destroy");
        void (*DeleteTextures)(int,const unsigned *)=symbol(gles,"glDeleteTextures");
        void (*DeleteFramebuffers)(int,const unsigned *)=symbol(gles,"glDeleteFramebuffers");
        if (missing) return 2;
        ok=ok && draw_and_check(gles) && g31_loaded(root,required,sizeof required / sizeof required[0]);
        DeleteFramebuffers(1,&framebuffer);
        DeleteTextures(1,&texture);
        if (!MakeCurrent(display,NULL,NULL,NULL) || !DestroyContext(display,context)) ok=0;
        if (!Terminate(display)) ok=0;
        DestroyDevice(device);
        close(fd);
        if (ok) puts(diagnostic?"G31 diagnostic render readback: ok":"G31 render readback: ok");
        return ok?0:1;
    }
#endif
    Terminate(display);
    return ok ? 0 : 1;
}
