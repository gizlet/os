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
#include <time.h>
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

// Compile and first-draw a high-register-pressure ES3 fragment shader modeled
// on Godot 4's lighting/shadow canvas ubershader (two dynamic loops, PCF13
// shadow taps, nested branches, and a backedge swap of live accumulators) to
// exercise Bifrost spilled-PHI lowering and LCRA scalability under Mali-G31.
static void check_ra_stress(void) {
    typedef void (*draw_instanced_fn)(GLenum, GLsizei, GLenum, const void *, GLsizei);
    void (*proc)(void) = eglGetProcAddress("glDrawElementsInstanced");
    assert(proc);
    draw_instanced_fn draw_instanced = NULL;
    memcpy(&draw_instanced, &proc, sizeof(draw_instanced));

    EGLDisplay display = eglGetPlatformDisplay(EGL_PLATFORM_SURFACELESS_MESA, NULL, NULL);
    assert(eglInitialize(display, NULL, NULL));
    const EGLint attributes[] = {EGL_CONTEXT_CLIENT_VERSION, 3, EGL_NONE};
    EGLContext ctx = eglCreateContext(display, EGL_NO_CONFIG_KHR, EGL_NO_CONTEXT, attributes);
    assert(eglMakeCurrent(display, EGL_NO_SURFACE, EGL_NO_SURFACE, ctx));
    const char *renderer = (const char *)glGetString(GL_RENDERER);
    assert(renderer && strstr(renderer, "Mali-G31") && strstr(renderer, "Panfrost"));

    GLuint fbo, target, tex, indices;
    glGenFramebuffers(1, &fbo);
    glBindFramebuffer(GL_FRAMEBUFFER, fbo);
    glGenRenderbuffers(1, &target);
    glBindRenderbuffer(GL_RENDERBUFFER, target);
    glRenderbufferStorage(GL_RENDERBUFFER, GL_RGBA4, 64, 64);
    glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, target);
    assert(glCheckFramebufferStatus(GL_FRAMEBUFFER) == GL_FRAMEBUFFER_COMPLETE);
    glViewport(0, 0, 64, 64);

    glGenTextures(1, &tex);
    glBindTexture(GL_TEXTURE_2D, tex);
    static const unsigned char px[16] = {255, 128, 64, 255, 64, 255, 128, 255,
                                         128, 64, 255, 255, 255, 255, 255, 255};
    glTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA, 2, 2, 0, GL_RGBA, GL_UNSIGNED_BYTE, px);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);

    static const char vs_src[] =
        "#version 300 es\n"
        "out vec2 v_uv;\n"
        "out vec4 v_a;\n"
        "out vec4 v_b;\n"
        "flat out uvec4 v_flags;\n"
        "void main() {\n"
        "  vec2 p = vec2(float(gl_VertexID & 1), float((gl_VertexID >> 1) & 1));\n"
        "  v_uv = p;\n"
        "  v_a = vec4(p, p.x + 0.25, p.y + 0.5);\n"
        "  v_b = vec4(p.y, p.x, 1.0 - p.x, 1.0 - p.y);\n"
        "  v_flags = uvec4(uint(gl_InstanceID + 3), 5u, 7u, 11u);\n"
        "  gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);\n"
        "}\n";

    static const char fs_src[] =
        "#version 300 es\n"
        "precision highp float;\n"
        "in vec2 v_uv;\n"
        "in vec4 v_a;\n"
        "in vec4 v_b;\n"
        "flat in uvec4 v_flags;\n"
        "uniform sampler2D u_tex;\n"
        "uniform int u_dir_count;\n"
        "uniform int u_pt_count;\n"
        "uniform vec4 u_lights[32];\n"
        "uniform vec4 u_params[16];\n"
        "out vec4 frag_color;\n"
        "float pcf13(vec2 uv, float px, float z) {\n"
        "  float s = 0.0;\n"
        "  s += step(textureLod(u_tex, uv + vec2(-6.0 * px, 0.0), 0.0).r, z);\n"
        "  s += step(textureLod(u_tex, uv + vec2(-5.0 * px, 0.0), 0.0).r, z);\n"
        "  s += step(textureLod(u_tex, uv + vec2(-4.0 * px, 0.0), 0.0).r, z);\n"
        "  s += step(textureLod(u_tex, uv + vec2(-3.0 * px, 0.0), 0.0).r, z);\n"
        "  s += step(textureLod(u_tex, uv + vec2(-2.0 * px, 0.0), 0.0).r, z);\n"
        "  s += step(textureLod(u_tex, uv + vec2(-1.0 * px, 0.0), 0.0).r, z);\n"
        "  s += step(textureLod(u_tex, uv, 0.0).r, z);\n"
        "  s += step(textureLod(u_tex, uv + vec2( 1.0 * px, 0.0), 0.0).r, z);\n"
        "  s += step(textureLod(u_tex, uv + vec2( 2.0 * px, 0.0), 0.0).r, z);\n"
        "  s += step(textureLod(u_tex, uv + vec2( 3.0 * px, 0.0), 0.0).r, z);\n"
        "  s += step(textureLod(u_tex, uv + vec2( 4.0 * px, 0.0), 0.0).r, z);\n"
        "  s += step(textureLod(u_tex, uv + vec2( 5.0 * px, 0.0), 0.0).r, z);\n"
        "  s += step(textureLod(u_tex, uv + vec2( 6.0 * px, 0.0), 0.0).r, z);\n"
        "  return s * (1.0 / 13.0);\n"
        "}\n"
        "void main() {\n"
        "  vec4 c0 = texture(u_tex, v_uv) * v_a;\n"
        "  vec4 c1 = texture(u_tex, v_uv.yx) * v_b;\n"
        "  vec4 k0 = u_params[0] + v_a * 0.5;\n"
        "  vec4 k1 = u_params[1] + v_b * 0.5;\n"
        "  vec4 k2 = u_params[2] + vec4(v_uv, v_a.zw);\n"
        "  vec4 k3 = u_params[3] + vec4(v_b.xy, v_uv.yx);\n"
        "  vec4 k4 = u_params[4] + c0 * 0.25;\n"
        "  vec4 k5 = u_params[5] + c1 * 0.25;\n"
        "  vec4 k6 = u_params[6] + k0 * k1;\n"
        "  vec4 k7 = u_params[7] + k2 * k3;\n"
        "  vec4 k8 = u_params[8] + k4 - k5;\n"
        "  vec4 k9 = u_params[9] + k6 - k7;\n"
        "  vec4 k10 = u_params[10] + k8 * 0.7;\n"
        "  vec4 k11 = u_params[11] + k9 * 0.7;\n"
        "  vec4 k12 = u_params[12] + k0 + k5;\n"
        "  vec4 k13 = u_params[13] + k1 + k4;\n"
        "  vec4 k14 = u_params[14] + k2 + k7;\n"
        "  vec4 k15 = u_params[15] + k3 + k6;\n"
        "  vec4 accA = c0;\n"
        "  vec4 accB = c1;\n"
        "  vec4 accC = k0;\n"
        "  vec4 accD = k1;\n"
        "  for (int i = 0; i < u_dir_count; ++i) {\n"
        "    vec4 lp = u_lights[i & 15];\n"
        "    vec4 lc = u_lights[(i + 16) & 31];\n"
        "    vec3 n = normalize(vec3(k2.xy + lp.xy, max(0.1, k3.z)));\n"
        "    vec3 lv = normalize(vec3(lp.zw - v_uv, lp.x + 0.5));\n"
        "    float ndl = max(0.0, dot(n, lv));\n"
        "    float spec = pow(max(0.0, dot(n, normalize(lv + vec3(0.0, 0.0, 1.0)))), 8.0);\n"
        "    float sh = 1.0;\n"
        "    if ((v_flags.x & 1u) != 0u) {\n"
        "      if ((v_flags.y & 2u) != 0u) {\n"
        "        sh = pcf13(v_uv + lp.xy * 0.01, 0.002, lp.z);\n"
        "      } else {\n"
        "        sh = step(textureLod(u_tex, v_uv + lp.zw * 0.01, 0.0).r, lp.w);\n"
        "      }\n"
        "    }\n"
        "    vec4 contrib = (lc * ndl + k4 * spec) * sh;\n"
        "    vec4 nextA = accB + contrib * k5;\n"
        "    vec4 nextB = accA + contrib * k6;\n"
        "    accA = nextA;\n"
        "    accB = nextB;\n"
        "    accC = mix(accC, accD + lc, 0.25);\n"
        "    accD = mix(accD, accC - contrib, 0.25);\n"
        "  }\n"
        "  for (int j = 0; j < 16; ++j) {\n"
        "    if (j >= u_pt_count) break;\n"
        "    uint idx = (j < 8) ? ((j < 4) ? v_flags.x : v_flags.y)\n"
        "                       : ((j < 12) ? v_flags.z : v_flags.w);\n"
        "    int b = int((idx + uint(j)) & 15u);\n"
        "    vec4 lp = u_lights[b];\n"
        "    vec2 tuv = v_uv * lp.xy + lp.zw;\n"
        "    if (tuv.x < -1.0 || tuv.y < -1.0 || tuv.x > 2.0 || tuv.y > 2.0) continue;\n"
        "    vec4 sample_c = textureLod(u_tex, tuv, 0.0);\n"
        "    float sh = 1.0;\n"
        "    if (((v_flags.z >> uint(j & 7)) & 1u) != 0u) {\n"
        "      float ofs = (tuv.y > 0.0)\n"
        "          ? ((tuv.x > 0.0) ? (tuv.y * 0.125 + 0.125) : (-tuv.x * 0.125 + 0.375))\n"
        "          : ((tuv.x < 0.0) ? (-tuv.y * 0.125 + 0.625) : (tuv.x * 0.125 + 0.875));\n"
        "      sh = pcf13(vec2(ofs, lp.y), 0.003, lp.w);\n"
        "    }\n"
        "    vec4 prevC = accC;\n"
        "    accC = accA + sample_c * sh * (k7 + k8 * 0.1);\n"
        "    accA = prevC + sample_c * (k9 + k10 * 0.1);\n"
        "    accB += (k11 + k12) * sh * 0.05;\n"
        "    accD += (k13 + k14 + k15) * (1.0 - sh) * 0.05;\n"
        "  }\n"
        "  frag_color = (accA + accB + accC + accD) * 0.125\n"
        "             + (k0 + k1 + k2 + k3 + k4 + k5 + k6 + k7\n"
        "              + k8 + k9 + k10 + k11 + k12 + k13 + k14 + k15) * 0.01;\n"
        "}\n";

    struct timespec t0, t1;
    assert(clock_gettime(CLOCK_MONOTONIC, &t0) == 0);

    GLuint program = glCreateProgram();
    attach(program, GL_VERTEX_SHADER, vs_src);
    attach(program, GL_FRAGMENT_SHADER, fs_src);
    glLinkProgram(program);
    GLint linked = 0;
    glGetProgramiv(program, GL_LINK_STATUS, &linked);
    assert(linked);
    glUseProgram(program);
    glUniform1i(glGetUniformLocation(program, "u_tex"), 0);
    glUniform1i(glGetUniformLocation(program, "u_dir_count"), 2);
    glUniform1i(glGetUniformLocation(program, "u_pt_count"), 4);

    static const GLuint quad_idx[6] = {0, 1, 2, 2, 1, 3};
    glGenBuffers(1, &indices);
    glBindBuffer(GL_ELEMENT_ARRAY_BUFFER, indices);
    glBufferData(GL_ELEMENT_ARRAY_BUFFER, sizeof(quad_idx), quad_idx, GL_STATIC_DRAW);
    draw_instanced(GL_TRIANGLES, 6, GL_UNSIGNED_INT, NULL, 1);
    glFlush();
    assert(glGetError() == GL_NO_ERROR);

    assert(clock_gettime(CLOCK_MONOTONIC, &t1) == 0);
    double elapsed_ms = (double)(t1.tv_sec - t0.tv_sec) * 1000.0 +
                        (double)(t1.tv_nsec - t0.tv_nsec) / 1e6;
    printf("%s RA stress compile+draw %.1f ms\n", renderer, elapsed_ms);
    assert(elapsed_ms < 5000.0);

    assert(eglMakeCurrent(display, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT));
    assert(eglDestroyContext(display, ctx));
    assert(eglTerminate(display));
}

int main(int argc, char **argv) {
    assert(argc == 2);
    if (!strcmp(argv[1], "window")) {
        check_window_config();
        return 0;
    }
    if (!strcmp(argv[1], "ra-stress")) {
        check_ra_stress();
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
