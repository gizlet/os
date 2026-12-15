// Exercise the packaged driver with Mesa's no-op DRM shim. It never draws pixels.
#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GLES2/gl2.h>
#include <assert.h>
#include <fcntl.h>
#include <gbm.h>
#include <glob.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static int has_worker(void) {
    glob_t paths;
    assert(glob("/proc/self/task/*/comm", 0, NULL, &paths) == 0);
    int found = 0;
    for (size_t i = 0; i < paths.gl_pathc; ++i) {
        char name[32];
        FILE *f = fopen(paths.gl_pathv[i], "r");
        if (!f) continue;
        if (fgets(name, sizeof(name), f) && strstr(name, ":gl0")) found = 1;
        fclose(f);
    }
    globfree(&paths);
    return found;
}

static void attach(GLuint program, GLenum type, const char *src) {
    GLuint shader = glCreateShader(type);
    glShaderSource(shader, 1, &src, NULL);
    glCompileShader(shader);
    GLint ok;
    glGetShaderiv(shader, GL_COMPILE_STATUS, &ok);
    assert(ok);
    glAttachShader(program, shader);
    glDeleteShader(shader);
}

// A surfaceless context alone can pass even if the launcher cannot create
// its DRM window. Check the legacy count query and raylib's ES3 request.
static void check_window_config(void) {
    const char *ext = eglQueryString(EGL_NO_DISPLAY, EGL_EXTENSIONS);
    assert(ext && strstr(ext, "EGL_KHR_platform_gbm"));
    assert(strstr(ext, "EGL_KHR_platform_wayland"));
    assert(strstr(ext, "EGL_KHR_platform_x11"));
    int fd = open("/dev/dri/renderD128", O_RDWR | O_CLOEXEC);
    assert(fd >= 0);
    struct gbm_device *device = gbm_create_device(fd);
    assert(device);
    EGLDisplay display = eglGetPlatformDisplay(EGL_PLATFORM_GBM_KHR, device, NULL);
    assert(eglInitialize(display, NULL, NULL));
    const EGLint attrs[] = {
        EGL_RENDERABLE_TYPE, EGL_OPENGL_ES3_BIT, EGL_SURFACE_TYPE, EGL_WINDOW_BIT,
        EGL_RED_SIZE, 8, EGL_GREEN_SIZE, 8, EGL_BLUE_SIZE, 8, EGL_ALPHA_SIZE, 8,
        EGL_DEPTH_SIZE, 24, EGL_SAMPLE_BUFFERS, 0, EGL_SAMPLES, 0, EGL_NONE,
    };
    EGLint legacy, count, written;
    assert(eglChooseConfig(display, NULL, NULL, 0, &legacy) && legacy > 0);
    assert(eglChooseConfig(display, attrs, NULL, 0, &count) && count > 0);
    EGLConfig *configs = calloc(count, sizeof(*configs));
    assert(configs);
    assert(eglChooseConfig(display, attrs, configs, count, &written) && written == count);
    int found = 0;
    for (int i = 0; i < written; ++i) {
        EGLint visual;
        assert(eglGetConfigAttrib(display, configs[i], EGL_NATIVE_VISUAL_ID, &visual));
        if (visual == GBM_FORMAT_ARGB8888) found = 1;
    }
    assert(found);
    printf("GBM window configs legacy=%d ES3=%d ARGB8888 available\n", legacy, count);
    free(configs);
    assert(eglTerminate(display));
    gbm_device_destroy(device);
    close(fd);
}

int main(int argc, char **argv) {
    assert(argc == 2);
    if (!strcmp(argv[1], "window")) {
        check_window_config();
        return 0;
    }
    EGLDisplay display = eglGetPlatformDisplay(EGL_PLATFORM_SURFACELESS_MESA, NULL, NULL);
    assert(eglInitialize(display, NULL, NULL));
    const EGLint attributes[] = {EGL_CONTEXT_CLIENT_VERSION, 3, EGL_NONE};
    EGLContext ctx = eglCreateContext(display, EGL_NO_CONFIG_KHR, EGL_NO_CONTEXT, attributes);
    assert(eglMakeCurrent(display, EGL_NO_SURFACE, EGL_NO_SURFACE, ctx));
    const char *renderer = (const char *)glGetString(GL_RENDERER);
    assert(renderer && strstr(renderer, "Mali-G31") && strstr(renderer, "Panfrost"));
    const char *version = (const char *)glGetString(GL_VERSION);
    assert(version && strstr(version, "Mesa 26.3.2"));

    GLuint fbo, target, indices;
    glGenFramebuffers(1, &fbo);
    glBindFramebuffer(GL_FRAMEBUFFER, fbo);
    glGenRenderbuffers(1, &target);
    glBindRenderbuffer(GL_RENDERBUFFER, target);
    glRenderbufferStorage(GL_RENDERBUFFER, GL_RGBA4, 64, 64);
    glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, target);
    assert(glCheckFramebufferStatus(GL_FRAMEBUFFER) == GL_FRAMEBUFFER_COMPLETE);
    glViewport(0, 0, 64, 64);
    GLuint program = glCreateProgram();
    attach(program, GL_VERTEX_SHADER,
           "#version 300 es\nvoid main(){gl_PointSize=1.;gl_Position=vec4(float(gl_VertexID==1),float(gl_VertexID==2),0.,1.);}");
    attach(program, GL_FRAGMENT_SHADER,
           "#version 300 es\nprecision mediump float; uniform int mode; out vec4 color;"
           "void main(){color=mode>1 ? vec4(float(mode)*0.01) : vec4(1.);}");
    glLinkProgram(program);
    GLint linked;
    glGetProgramiv(program, GL_LINK_STATUS, &linked);
    assert(linked);
    glUseProgram(program);
    GLint mode = glGetUniformLocation(program, "mode");
    assert(mode >= 0);
    glGenBuffers(1, &indices);
    glBindBuffer(GL_ELEMENT_ARRAY_BUFFER, indices);
    glBufferData(GL_ELEMENT_ARRAY_BUFFER, 6, NULL, GL_DYNAMIC_DRAW);
    for (int i = 0; i < 160; i++) {
        GLushort order[] = {0, 1, 2};
        order[0] = i % 3;
        glBufferSubData(GL_ELEMENT_ARRAY_BUFFER, 0, sizeof(order), order);
        glUniform1i(mode, i);
        glDrawElements(GL_TRIANGLES, 3, GL_UNSIGNED_SHORT, NULL);
        // Reuse the last uniform across primitive changes at the variant limit.
        if (i == 63) {
            glDrawArrays(GL_POINTS, 0, 1);
            glDrawArrays(GL_TRIANGLES, 0, 3);
        }
        if (i % 16 == 0) glFlush();
    }
    glFlush();
    assert(glGetError() == GL_NO_ERROR);
    int worker = has_worker();
    printf("%s GL worker %d\n", renderer, worker);
    assert(worker == atoi(argv[1]));
    assert(eglMakeCurrent(display, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT));
    assert(eglDestroyContext(display, ctx));
    assert(eglTerminate(display));
    return 0;
}
