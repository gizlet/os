"""Builds a Gizlet runtime image, and the libraries it adds to Debian's, in the build VM."""

load("//devops/bazel/krun:defs.bzl", "KRUN_ATTRS", "krun_action")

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
        env = {"LC_ALL": "C", "SOURCE_DATE_EPOCH": str(ctx.attr.source_date_epoch), "TZ": "UTC"},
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

def _sdl2_library_impl(ctx):
    out = ctx.outputs.out
    copyright = ctx.outputs.copyright_out
    archive = ctx.file.archive
    outputs = [out]
    copyright_arg = ""
    if copyright:
        outputs.append(copyright)
        copyright_arg = _package_path(ctx, copyright)
    krun_action(
        ctx,
        root_disk = ctx.file._rootfs,
        inputs = {
            ctx.file._script: "build_sdl2.sh",
            archive: archive.basename,
        },
        outputs = outputs,
        command = [
            "/bin/sh",
            "/in/build_sdl2.sh",
            _package_path(ctx, out),
            archive.basename,
            copyright_arg,
        ],
        env = {"LC_ALL": "C", "SOURCE_DATE_EPOCH": str(ctx.attr.source_date_epoch), "TZ": "UTC"},
        cpus = 4,
        mem = 4096,
        mnemonic = "SDL2",
        progress_message = "Building %{output} in the build VM",
    )
    providers = [DefaultInfo(files = depset([out]))]
    if copyright:
        providers.append(OutputGroupInfo(copyright = depset([copyright])))
    return providers

sdl2_library = rule(
    implementation = _sdl2_library_impl,
    doc = "Builds SDL2 as a slim shared library for KMSDRM, EGL/GLES, Wayland client, ALSA and udev from a pinned upstream archive.",
    attrs = KRUN_ATTRS | {
        "archive": attr.label(default = Label("@sdl2//:SDL2-2.32.10.tar.gz"), allow_single_file = True),
        "copyright_out": attr.output(doc = "Optional copyright notice output file, also exposed via the copyright output group."),
        "out": attr.output(mandatory = True),
        "source_date_epoch": attr.int(default = 1704067200),
        "_rootfs": attr.label(default = Label("//devops/bazel/debian:rootfs"), allow_single_file = True, cfg = "exec"),
        "_script": attr.label(default = Label(":build_sdl2.sh"), allow_single_file = True),
    },
)

def _gizlet_runtime_impl(ctx):
    out = ctx.outputs.out
    inputs = {
        ctx.file._script: "build_runtime.sh",
        ctx.file._run: "gizlet-run.c",
        ctx.file._gl_info: "gl-info.c",
        ctx.file._vk_info: "vk-info.c",
        ctx.file._font_builder: "build_fonts.py",
        ctx.file._app_header: "gizlet_app.h",
    }
    for font_input in ctx.files.font_inputs:
        inputs[font_input] = "font-inputs/" + font_input.basename
    for deb in ctx.files.debs:
        inputs[deb] = "debs/" + deb.basename
    for deb in ctx.files.standalone_debs:
        inputs[deb] = "standalone/" + deb.basename
    for i, library in enumerate(ctx.files.libraries):
        inputs[library] = "libraries/%d/%s" % (i, library.basename)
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
            "GIZLET_RELEASE_VERSION": ctx.var.get("gizlet_release_version", ""),
        },
        cpus = 4,
        mem = 4096,
        mnemonic = "GizletRuntime",
        progress_message = "Building the Gizlet runtime %{output} in the build VM",
    )
    return [DefaultInfo(files = depset([out]))]

gizlet_runtime = rule(
    implementation = _gizlet_runtime_impl,
    doc = "Lays out locked Debian libraries and built shared libraries as a Gizlet runtime and writes it as a read-only SquashFS image.",
    attrs = KRUN_ATTRS | {
        "debs": attr.label(mandatory = True, allow_files = [".deb"], doc = "The runtime's Debian libraries."),
        "standalone_debs": attr.label(allow_files = [".deb"], doc = "Debian packages locked without their dependencies; the build takes chosen files from them."),
        "font_inputs": attr.label(mandatory = True, allow_files = True),
        "libraries": attr.label_list(allow_files = True, doc = "Shared libraries built here, installed in lib/ under their SONAMEs."),
        "notices": attr.label_keyed_string_dict(allow_files = True, doc = "Copyright notices of the built libraries -> name of their share/doc directory."),
        "out": attr.output(mandatory = True),
        "source_date_epoch": attr.int(default = 1704067200),
        "_app_header": attr.label(default = Label(":gizlet_app.h"), allow_single_file = True),
        "_gl_info": attr.label(default = Label(":gl-info.c"), allow_single_file = True),
        "_vk_info": attr.label(default = Label(":vk-info.c"), allow_single_file = True),
        "_font_builder": attr.label(default = Label(":build_fonts.py"), allow_single_file = True),
        "_rootfs": attr.label(default = Label("//devops/bazel/debian:rootfs"), allow_single_file = True, cfg = "exec"),
        "_run": attr.label(default = Label(":gizlet-run.c"), allow_single_file = True),
        "_script": attr.label(default = Label(":build_runtime.sh"), allow_single_file = True),
    },
)
