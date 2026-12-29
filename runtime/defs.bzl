"""Builds a Gizlet runtime image, and the libraries it adds to Debian's, in the build VM."""

load("//devops/bazel/krun:defs.bzl", "KRUN_ATTRS", "krun_action")
load("//devops/bazel/soc:defs.bzl", "PatchedArchiveInfo")

def _applied_patches(ctx):
    base = ctx.attr.archive[PatchedArchiveInfo].patches if PatchedArchiveInfo in ctx.attr.archive else []
    return base + [f.short_path for f in ctx.files.patches]

def _package_path(ctx, out):
    return out.path.removeprefix(ctx.bin_dir.path + "/" + ctx.label.package + "/")

def _raylib_library_impl(ctx):
    out = ctx.outputs.out
    copyright = ctx.outputs.copyright_out
    if copyright and (not ctx.attr.version or not ctx.attr.upstream_url):
        fail("version and upstream_url are required when copyright_out is set")
    archive = ctx.file.archive
    inputs = {
        ctx.file._script: "build_raylib.sh",
        archive: archive.basename,
        ctx.file._app_source: "gizlet_app.c",
        ctx.file._app_header: "gizlet_app.h",
        ctx.file._audio_source: "gizlet_audio.c",
        ctx.file._drm_source: "gizlet_drm.c",
    }
    if len(ctx.files.patches) > 999:
        fail("Too many raylib patches: %d" % len(ctx.files.patches))
    for i, patch in enumerate(ctx.files.patches):
        inputs[patch] = "patches/%s/%s" % (str(1000 + i)[1:], patch.basename)
    outputs = [out]
    copyright_arg = ""
    if copyright:
        outputs.append(copyright)
        copyright_arg = _package_path(ctx, copyright)
    krun_action(
        ctx,
        root_disk = ctx.file._rootfs,
        inputs = inputs,
        outputs = outputs,
        command = [
            "/bin/sh",
            "/in/build_raylib.sh",
            _package_path(ctx, out),
            ctx.attr.soname_suffix,
            archive.basename,
            copyright_arg,
            ctx.attr.version,
            ctx.attr.upstream_url,
        ],
        env = {
            "APPLIED_PATCHES": ", ".join(_applied_patches(ctx)),
            "LC_ALL": "C",
            "SOURCE_DATE_EPOCH": str(ctx.attr.source_date_epoch),
            "TZ": "UTC",
        },
        cpus = 4,
        mem = 4096,
        mnemonic = "RaylibDrm",
        progress_message = "Building %{output} in the build VM",
    )
    providers = [DefaultInfo(files = depset([out]))]
    if copyright:
        providers.append(OutputGroupInfo(copyright = depset([copyright])))
    return providers

raylib_library = rule(
    implementation = _raylib_library_impl,
    doc = "Builds raylib as a shared library for DRM with OpenGL ES 3.0 from a pinned upstream archive.",
    attrs = KRUN_ATTRS | {
        "archive": attr.label(mandatory = True, allow_single_file = True, doc = "Pinned upstream raylib source tarball."),
        "copyright_out": attr.output(doc = "Optional copyright notice output file, also exposed via the copyright output group."),
        "out": attr.output(mandatory = True),
        "patches": attr.label_list(allow_files = True, doc = "Ordered patches applied with patch --batch --fuzz=0 -p1."),
        "soname_suffix": attr.string(default = "600"),
        "source_date_epoch": attr.int(default = 1704067200),
        "upstream_url": attr.string(default = "", doc = "Upstream archive URL recorded in the copyright notice."),
        "version": attr.string(default = "", doc = "Upstream raylib version recorded in the copyright notice."),
        "_app_header": attr.label(default = Label(":gizlet_app.h"), allow_single_file = True),
        "_app_source": attr.label(default = Label(":gizlet_app.c"), allow_single_file = True),
        "_audio_source": attr.label(default = Label(":gizlet_audio.c"), allow_single_file = True),
        "_drm_source": attr.label(default = Label(":gizlet_drm.c"), allow_single_file = True),
        "_rootfs": attr.label(default = Label("//devops/bazel/debian:rootfs"), allow_single_file = True, cfg = "exec"),
        "_script": attr.label(default = Label(":build_raylib.sh"), allow_single_file = True),
    },
)

# Private backing libraries for Runtime 1's bundled gstreamer1.0-libav plugin
# (built with --disable-everything for only the decoders/encoders GStreamer
# uses; not part of the public app-facing Runtime 1 ABI). SONAMEs track the
# Debian suite's gstreamer1.0-libav package.
_FFMPEG_LIBRARIES = ["libavcodec.so.63", "libavformat.so.63", "libavfilter.so.12", "libavutil.so.61"]

def _ffmpeg_libraries_impl(ctx):
    libraries = [ctx.actions.declare_file(ctx.attr.name + "/" + name) for name in _FFMPEG_LIBRARIES]
    copyright = ctx.actions.declare_file(ctx.attr.name + "/ffmpeg.copyright")
    archive = ctx.file._archive
    krun_action(
        ctx,
        root_disk = ctx.file._rootfs,
        inputs = {ctx.file._script: "build_ffmpeg.sh", archive: archive.basename},
        outputs = libraries + [copyright],
        command = ["/bin/sh", "/in/build_ffmpeg.sh", _package_path(ctx, copyright).rpartition("/")[0]],
        env = {"LC_ALL": "C", "SOURCE_DATE_EPOCH": str(ctx.attr.source_date_epoch), "TZ": "UTC"},
        cpus = 4,
        mem = 4096,
        mnemonic = "FFmpeg",
        progress_message = "Building FFmpeg's libraries in the build VM",
    )
    return [
        DefaultInfo(files = depset(libraries)),
        OutputGroupInfo(copyright = depset([copyright])),
    ]

ffmpeg_libraries = rule(
    implementation = _ffmpeg_libraries_impl,
    doc = "Builds FFmpeg's shared libraries with its LGPL decoders and encoders and no external libraries. The copyright output group holds the notice.",
    attrs = KRUN_ATTRS | {
        "source_date_epoch": attr.int(default = 1704067200),
        "_archive": attr.label(default = Label("@ffmpeg//:ffmpeg-9.0.2.tar.xz"), allow_single_file = True),
        "_rootfs": attr.label(default = Label("//devops/bazel/debian:rootfs"), allow_single_file = True, cfg = "exec"),
        "_script": attr.label(default = Label(":build_ffmpeg.sh"), allow_single_file = True),
    },
)

def _runtime_library_impl(ctx):
    out = ctx.outputs.out
    copyright = ctx.outputs.copyright_out
    archive = ctx.file.archive
    inputs = {
        ctx.file.script: ctx.file.script.basename,
        archive: archive.basename,
    }
    if len(ctx.files.patches) > 999:
        fail("Too many patches: %d" % len(ctx.files.patches))
    for i, patch in enumerate(ctx.files.patches):
        inputs[patch] = "patches/%s/%s" % (str(1000 + i)[1:], patch.basename)
    krun_action(
        ctx,
        root_disk = ctx.file._rootfs,
        inputs = inputs,
        outputs = [out, copyright],
        command = [
            "/bin/sh",
            "/in/" + ctx.file.script.basename,
            _package_path(ctx, out),
            archive.basename,
            _package_path(ctx, copyright),
        ],
        env = {
            "APPLIED_PATCHES": ", ".join(_applied_patches(ctx)),
            "LC_ALL": "C",
            "SOURCE_DATE_EPOCH": str(ctx.attr.source_date_epoch),
            "TZ": "UTC",
        },
        cpus = 4,
        mem = 4096,
        mnemonic = ctx.attr.mnemonic,
        progress_message = "Building %{output} in the build VM",
    )
    return [
        DefaultInfo(files = depset([out])),
        OutputGroupInfo(copyright = depset([copyright])),
    ]

runtime_library = rule(
    implementation = _runtime_library_impl,
    doc = "Builds a shared library from a pinned source archive and exports its copyright notice.",
    attrs = KRUN_ATTRS | {
        "archive": attr.label(mandatory = True, allow_single_file = True),
        "copyright_out": attr.output(mandatory = True),
        "mnemonic": attr.string(mandatory = True),
        "out": attr.output(mandatory = True),
        "patches": attr.label_list(allow_files = [".patch"], doc = "Ordered patches applied with patch --batch --fuzz=0 -p1."),
        "script": attr.label(mandatory = True, allow_single_file = True),
        "source_date_epoch": attr.int(default = 1704067200),
        "_rootfs": attr.label(default = Label("//devops/bazel/debian:rootfs"), allow_single_file = True, cfg = "exec"),
    },
)

def _ladspa_plugin_impl(ctx):
    out = ctx.outputs.out
    sources = [f for f in ctx.files.srcs if f.extension == "c"]
    if not sources:
        fail("srcs must contain at least one C file")
    krun_action(
        ctx,
        root_disk = ctx.file._rootfs,
        inputs = {f: f.basename for f in ctx.files.srcs},
        outputs = [out],
        command = [
            "gcc",
            "-std=c11",
            "-shared",
            "-fPIC",
            "-DPIC",
            "-O2",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-fvisibility=hidden",
            "-ffile-prefix-map=/in/=",
            "-Wl,-soname," + out.basename,
            "-Wl,--as-needed",
            "-static-libgcc",
            "-s",
            "-o",
            "/out/" + _package_path(ctx, out),
        ] + ["/in/" + f.basename for f in sources],
        env = {"LC_ALL": "C", "SOURCE_DATE_EPOCH": str(ctx.attr.source_date_epoch), "TZ": "UTC"},
        cpus = 2,
        mem = 1024,
        mnemonic = "LadspaPlugin",
        progress_message = "Building LADSPA plugin %{output} in the build VM",
    )
    return [DefaultInfo(files = depset([out]))]

ladspa_plugin = rule(
    implementation = _ladspa_plugin_impl,
    doc = "Compiles an AArch64 Linux LADSPA v1.1 plugin shared library in the build VM.",
    attrs = KRUN_ATTRS | {
        "out": attr.output(mandatory = True),
        "source_date_epoch": attr.int(default = 1704067200),
        "srcs": attr.label_list(mandatory = True, allow_files = [".c", ".h"]),
        "_rootfs": attr.label(default = Label("//devops/bazel/debian:rootfs"), allow_single_file = True, cfg = "exec"),
    },
)

def _gptokeyb2_runtime_impl(ctx):
    bin_out = ctx.outputs.bin_out
    interpose_out = ctx.outputs.interpose_out
    copyright_out = ctx.outputs.copyright_out
    archive = ctx.file.archive
    sdl2_archive = ctx.file.sdl2_archive
    inputs = {
        ctx.file._script: "build_gptokeyb2.sh",
        archive: archive.basename,
        sdl2_archive: sdl2_archive.basename,
        ctx.file.sdl2_library: "libSDL2-2.0.so.0",
    }
    for i, patch in enumerate(ctx.files.patches):
        inputs[patch] = "patches/%s/%s" % (str(1000 + i)[1:], patch.basename)
    for deb in ctx.files.libevdev_debs:
        inputs[deb] = "libevdev/" + deb.basename
    krun_action(
        ctx,
        root_disk = ctx.file._rootfs,
        inputs = inputs,
        outputs = [bin_out, interpose_out, copyright_out],
        command = [
            "/bin/sh",
            "/in/build_gptokeyb2.sh",
            _package_path(ctx, bin_out),
            _package_path(ctx, interpose_out),
            _package_path(ctx, copyright_out),
            archive.basename,
            sdl2_archive.basename,
        ],
        env = {
            "APPLIED_PATCHES": ", ".join(_applied_patches(ctx)),
            "LC_ALL": "C",
            "SOURCE_DATE_EPOCH": str(ctx.attr.source_date_epoch),
            "TZ": "UTC",
        },
        cpus = 4,
        mem = 2048,
        mnemonic = "Gptokeyb2",
        progress_message = "Building gptokeyb2 in the build VM",
    )
    return [
        DefaultInfo(files = depset([bin_out])),
        OutputGroupInfo(
            interpose = depset([interpose_out]),
            copyright = depset([copyright_out]),
        ),
    ]

gptokeyb2_runtime = rule(
    implementation = _gptokeyb2_runtime_impl,
    doc = "Builds gptokeyb2 and libinterpose.aarch64.so from a pinned upstream archive for Gizlet runtime 1.",
    attrs = KRUN_ATTRS | {
        "archive": attr.label(mandatory = True, allow_single_file = True),
        "bin_out": attr.output(mandatory = True),
        "copyright_out": attr.output(mandatory = True),
        "interpose_out": attr.output(mandatory = True),
        "libevdev_debs": attr.label_list(mandatory = True, allow_files = [".deb"]),
        "patches": attr.label_list(allow_files = True),
        "sdl2_archive": attr.label(mandatory = True, allow_single_file = True),
        "sdl2_library": attr.label(mandatory = True, allow_single_file = True),
        "source_date_epoch": attr.int(default = 1704067200),
        "_rootfs": attr.label(default = Label("//devops/bazel/debian:rootfs"), allow_single_file = True, cfg = "exec"),
        "_script": attr.label(default = Label(":build_gptokeyb2.sh"), allow_single_file = True),
    },
)

def _gizlet_runtime_impl(ctx):
    out = ctx.outputs.out
    inputs = {
        ctx.file._script: "build_runtime.sh",
        ctx.file._run: "gizlet-run.c",
        ctx.file._gl_info: "gl-info.c",
        ctx.file._vk_info: "vk-info.c",
        ctx.file._video_info: "video-info.c",
        ctx.file._video_sample: "video-sample.h264",
        ctx.file._font_builder: "build_fonts.py",
        ctx.file._app_header: "gizlet_app.h",
        ctx.file.g31_driver: "g31.tar",
        ctx.file.g31_rust_runtime: "g31-rust-runtime.tar",
        ctx.file.g31_rust_weston: "g31-rust-weston.tar",
        ctx.file._g31_defaults: "00-gizlet-g31.conf",
        ctx.file._pw_client_conf: "10-gizlet-client.conf",
    }
    for font_input in ctx.files.font_inputs:
        inputs[font_input] = "font-inputs/" + font_input.basename
    for deb in ctx.files.debs:
        inputs[deb] = "debs/" + deb.basename
    for deb in ctx.files.standalone_debs:
        inputs[deb] = "standalone/" + deb.basename
    for i, library in enumerate(ctx.files.libraries):
        inputs[library] = "libraries/%d/%s" % (i, library.basename)
    for binary in ctx.files.bins:
        inputs[binary] = "bins/" + binary.basename
    for target, package in ctx.attr.notices.items():
        files = target.files.to_list()
        if len(files) != 1 or "/" in package or package in ("", ".", ".."):
            fail("Invalid notice for %s: %s" % (package, files))
        inputs[files[0]] = "notices/" + package
    krun_action(
        ctx,
        root_disk = ctx.file._rootfs,
        inputs = inputs,
        outputs = [out],
        command = ["/bin/sh", "/in/build_runtime.sh", _package_path(ctx, out)],
        env = {
            "LC_ALL": "C",
            "SOURCE_DATE_EPOCH": str(ctx.attr.source_date_epoch),
            "TZ": "UTC",
        },
        cpus = 4,
        mem = 4096,
        mnemonic = "GizletRuntime",
        progress_message = "Building the Gizlet runtime %{output} in the build VM",
    )
    return [DefaultInfo(files = depset([out]))]

def _pipewire_client_overlay_impl(ctx):
    out = ctx.outputs.out
    inputs = {
        ctx.file._script: "build_pipewire_compat.sh",
        ctx.file._run: "gizlet-run.c",
        ctx.file._pw_client_conf: "10-gizlet-client.conf",
    }
    for deb in ctx.files.standalone_debs:
        inputs[deb] = "standalone/" + deb.basename
    krun_action(
        ctx,
        root_disk = ctx.file._rootfs,
        inputs = inputs,
        outputs = [out],
        command = ["/bin/sh", "/in/build_pipewire_compat.sh", _package_path(ctx, out)],
        env = {
            "LC_ALL": "C",
            "SOURCE_DATE_EPOCH": str(ctx.attr.source_date_epoch),
            "TZ": "UTC",
        },
        cpus = 2,
        mem = 2048,
        mnemonic = "PipeWireCompatOverlay",
        progress_message = "Building PipeWire Runtime 1 compatibility overlay %{output}",
    )
    return [DefaultInfo(files = depset([out]))]

pipewire_client_overlay = rule(
    implementation = _pipewire_client_overlay_impl,
    doc = "Builds a deterministic tarball of Runtime 1's PipeWire client stack and gizlet-run for read-only overlay migration of retained pre-PipeWire Runtime 1 images.",
    attrs = KRUN_ATTRS | {
        "out": attr.output(mandatory = True),
        "source_date_epoch": attr.int(default = 1704067200),
        "standalone_debs": attr.label(mandatory = True, allow_files = [".deb"]),
        "_pw_client_conf": attr.label(default = Label(":10-gizlet-client.conf"), allow_single_file = True),
        "_rootfs": attr.label(default = Label("//devops/bazel/debian:rootfs"), allow_single_file = True, cfg = "exec"),
        "_run": attr.label(default = Label(":gizlet-run.c"), allow_single_file = True),
        "_script": attr.label(default = Label(":build_pipewire_compat.sh"), allow_single_file = True),
    },
)

gizlet_runtime = rule(
    implementation = _gizlet_runtime_impl,
    doc = "Lays out locked Debian libraries and built shared libraries as a Gizlet runtime and writes it as a read-only SquashFS image.",
    attrs = KRUN_ATTRS | {
        "bins": attr.label_list(allow_files = True, doc = "Executables built here, installed in bin/."),
        "debs": attr.label(mandatory = True, allow_files = [".deb"], doc = "The runtime's Debian libraries."),
        "standalone_debs": attr.label(allow_files = [".deb"], doc = "Debian packages locked without their dependencies; the build takes chosen files from them."),
        "font_inputs": attr.label(mandatory = True, allow_files = True),
        "g31_driver": attr.label(mandatory = True, allow_single_file = [".tar"], doc = "Runtime 1 Mesa libraries and profiles."),
        "g31_rust_runtime": attr.label(mandatory = True, allow_single_file = [".tar"], doc = "Optional G31 Rust userspace EGL/GLES/GBM/Vulkan driver tarball."),
        "g31_rust_weston": attr.label(mandatory = True, allow_single_file = [".tar"], doc = "Optional G31 Rust userspace GLX driver tarball."),
        "libraries": attr.label_list(allow_files = True, doc = "Shared libraries built here, installed in lib/ under their SONAMEs."),
        "notices": attr.label_keyed_string_dict(allow_files = True, doc = "Copyright notices of the built libraries -> name of their share/doc directory."),
        "out": attr.output(mandatory = True),
        "source_date_epoch": attr.int(default = 1704067200),
        "_app_header": attr.label(default = Label(":gizlet_app.h"), allow_single_file = True),
        "_g31_defaults": attr.label(default = Label(":00-gizlet-g31.conf"), allow_single_file = True),
        "_pw_client_conf": attr.label(default = Label(":10-gizlet-client.conf"), allow_single_file = True),
        "_gl_info": attr.label(default = Label(":gl-info.c"), allow_single_file = True),
        "_vk_info": attr.label(default = Label(":vk-info.c"), allow_single_file = True),
        "_video_info": attr.label(default = Label(":video-info.c"), allow_single_file = True),
        "_video_sample": attr.label(default = Label(":video-sample.h264"), allow_single_file = True),
        "_font_builder": attr.label(default = Label(":build_fonts.py"), allow_single_file = True),
        "_rootfs": attr.label(default = Label("//devops/bazel/debian:rootfs"), allow_single_file = True, cfg = "exec"),
        "_run": attr.label(default = Label(":gizlet-run.c"), allow_single_file = True),
        "_script": attr.label(default = Label(":build_runtime.sh"), allow_single_file = True),
    },
)
