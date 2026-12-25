"""G31 experimental Rust userspace graphics drivers for Mali-G31 (ARM64)."""

_VERSION = "v0.1.0-rc.2"
_BASE = "https://github.com/gizlet/g31/releases/download/%s" % _VERSION

def _g31_impl(ctx):
    ctx.download(
        url = "%s/g31-runtime-aarch64.tar" % _BASE,
        output = "g31-runtime-aarch64.tar",
        sha256 = "6e6a0eaa8bda6a5c752a833e0526d683f5d1ccd684f3228d87958e45951e435f",
    )
    ctx.download(
        url = "%s/g31-weston-aarch64.tar" % _BASE,
        output = "g31-weston-aarch64.tar",
        sha256 = "4c51e461b0108a6f9191e4ad4223c9db18daa18518c931c046a97f1899845a5b",
    )
    ctx.file(
        "BUILD.bazel",
        'exports_files(["g31-runtime-aarch64.tar", "g31-weston-aarch64.tar"], visibility = ["//visibility:public"])\n',
    )

_g31_repository = repository_rule(implementation = _g31_impl)

def _g31_extension(module_ctx):
    _g31_repository(name = "g31")
    return module_ctx.extension_metadata(reproducible = True)

g31 = module_extension(implementation = _g31_extension)
