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
    if ctx.file.launcher_flip:
        if not ctx.attr.testonly or not out.basename.endswith(".a"):
            fail("private flip observation requires a test-only static archive")
        inputs[ctx.file.launcher_flip] = "launcher_flip.h"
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
        "launcher_flip": attr.label(allow_single_file = [".h"]),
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

def _runtime_library_impl(ctx):
    out = ctx.outputs.out
    copyright = ctx.outputs.copyright_out
    archive = ctx.file.archive
    krun_action(
        ctx,
        root_disk = ctx.file._rootfs,
        inputs = {
            ctx.file.script: ctx.file.script.basename,
            archive: archive.basename,
        },
        outputs = [out, copyright],
        command = [
            "/bin/sh",
            "/in/" + ctx.file.script.basename,
            _package_path(ctx, out),
            archive.basename,
            _package_path(ctx, copyright),
        ],
        env = {"LC_ALL": "C", "SOURCE_DATE_EPOCH": str(ctx.attr.source_date_epoch), "TZ": "UTC"},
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
        "script": attr.label(mandatory = True, allow_single_file = True),
        "source_date_epoch": attr.int(default = 1704067200),
        "_rootfs": attr.label(default = Label("//devops/bazel/debian:rootfs"), allow_single_file = True, cfg = "exec"),
    },
)

def _g31_sdk_impl(ctx):
    if not ctx.attr.testonly:
        fail("G31 development SDKs are test-only")
    out = ctx.outputs.out
    krun_action(
        ctx,
        root_disk = ctx.file._rootfs,
        inputs = {
            ctx.file._checker: "build_runtime.sh",
            ctx.file.archive: "sdk.tar",
            ctx.file.manifest: "graphics.json",
            ctx.file.pin: "graphics.sha256",
        },
        outputs = [out],
        command = [
            "/bin/sh",
            "/in/build_runtime.sh",
            "--check-g31-sdk",
            "/in/graphics.json",
            "/in/sdk.tar",
            "/in/graphics.sha256",
            "/out/" + _package_path(ctx, out),
        ],
        env = {"LC_ALL": "C"},
        cpus = 1,
        mem = 1024,
        mnemonic = "G31Sdk",
        progress_message = "Checking the pinned application SDK %{output}",
    )
    return [DefaultInfo(files = depset([out]))]

g31_sdk = rule(
    implementation = _g31_sdk_impl,
    doc = "Checks an SDK in the isolated build VM and returns the original archive.",
    attrs = KRUN_ATTRS | {
        "archive": attr.label(mandatory = True, allow_single_file = [".tar"]),
        "manifest": attr.label(mandatory = True, allow_single_file = [".json"]),
        "pin": attr.label(mandatory = True, allow_single_file = [".sha256"]),
        "out": attr.output(mandatory = True),
        "_checker": attr.label(default = Label(":build_runtime.sh"), allow_single_file = True),
        "_rootfs": attr.label(default = Label("//devops/bazel/debian:rootfs"), allow_single_file = True, cfg = "exec"),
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
        ctx.file.g31_driver: "g31.tar",
    }
    driver = "mesa"
    if ctx.file.g31_manifest or ctx.file.g31_pin:
        if not ctx.file.g31_manifest or not ctx.file.g31_pin or not ctx.attr.testonly:
            fail("G31 development images require a test-only target, a manifest and its pin")
        driver = "g31-dev"
        inputs[ctx.file.g31_manifest] = "graphics.json"
        inputs[ctx.file.g31_pin] = "graphics.sha256"
        inputs[ctx.file._probe_identity] = "g31_probe.h"
        inputs[ctx.file._probe_shader] = "g31_compute_words.h"
        inputs[ctx.file._vulkan_headers] = "vulkan-headers.tar.gz"
    else:
        inputs[ctx.file._g31_defaults] = "00-gizlet-g31.conf"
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
        command = ["/bin/sh", "/in/build_runtime.sh", _package_path(ctx, out), driver],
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

gizlet_runtime = rule(
    implementation = _gizlet_runtime_impl,
    doc = "Lays out locked Debian libraries and built shared libraries as a Gizlet runtime and writes it as a read-only SquashFS image.",
    attrs = KRUN_ATTRS | {
        "debs": attr.label(mandatory = True, allow_files = [".deb"], doc = "The runtime's Debian libraries."),
        "standalone_debs": attr.label(allow_files = [".deb"], doc = "Debian packages locked without their dependencies; the build takes chosen files from them."),
        "font_inputs": attr.label(mandatory = True, allow_files = True),
        "g31_driver": attr.label(mandatory = True, allow_single_file = [".tar"], doc = "Runtime 1 graphics payload."),
        "g31_manifest": attr.label(allow_single_file = [".json"]),
        "g31_pin": attr.label(allow_single_file = [".sha256"]),
        "libraries": attr.label_list(allow_files = True, doc = "Shared libraries built here, installed in lib/ under their SONAMEs."),
        "notices": attr.label_keyed_string_dict(allow_files = True, doc = "Copyright notices of the built libraries -> name of their share/doc directory."),
        "out": attr.output(mandatory = True),
        "source_date_epoch": attr.int(default = 1704067200),
        "_app_header": attr.label(default = Label(":gizlet_app.h"), allow_single_file = True),
        "_g31_defaults": attr.label(default = Label(":00-gizlet-g31.conf"), allow_single_file = True),
        "_gl_info": attr.label(default = Label(":gl-info.c"), allow_single_file = True),
        "_vk_info": attr.label(default = Label(":vk-info.c"), allow_single_file = True),
        "_probe_identity": attr.label(default = Label(":g31_probe.h"), allow_single_file = True),
        "_probe_shader": attr.label(default = Label(":g31_compute_words.h"), allow_single_file = True),
        "_vulkan_headers": attr.label(default = Label("@sdl2//:SDL2-2.32.10.tar.gz"), allow_single_file = True),
        "_font_builder": attr.label(default = Label(":build_fonts.py"), allow_single_file = True),
        "_rootfs": attr.label(default = Label("//devops/bazel/debian:rootfs"), allow_single_file = True, cfg = "exec"),
        "_run": attr.label(default = Label(":gizlet-run.c"), allow_single_file = True),
        "_script": attr.label(default = Label(":build_runtime.sh"), allow_single_file = True),
    },
)
