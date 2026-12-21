"""gizlet-lan's headless Linux arm64 release for Gizlet OS Virtual LAN."""

_VERSION = "v0.3.0"
_BASE = "https://github.com/gizlet/lan/releases/download/%s" % _VERSION

def _gizlet_lan_impl(ctx):
    ctx.download(
        url = "%s/gizlet-lan-linux-aarch64" % _BASE,
        output = "gizlet-lan",
        sha256 = "f2fd2a80d6c74764ed7b0ae7525be926faf4cf511316055f197e2c5af65d690a",
        executable = True,
    )
    ctx.download(
        url = "%s/LICENSE-MIT" % _BASE,
        output = "LICENSE-MIT",
        sha256 = "4359e387cae8e41155d2587d19fce35179b2416c94bd0a5b41b39f27bc640b7a",
    )
    ctx.download(
        url = "%s/LICENSE-APACHE" % _BASE,
        output = "LICENSE-APACHE",
        sha256 = "2d3b806e6fd270f11819d0f797f721747adb0d497760e1b9053b6cd1fae4cf54",
    )
    ctx.file("BUILD.bazel", 'exports_files(["gizlet-lan", "LICENSE-MIT", "LICENSE-APACHE"], visibility = ["//visibility:public"])\n')

_gizlet_lan_repository = repository_rule(implementation = _gizlet_lan_impl)

def _gizlet_lan_extension(module_ctx):
    _gizlet_lan_repository(name = "gizlet_lan")
    return module_ctx.extension_metadata(reproducible = True)

gizlet_lan = module_extension(implementation = _gizlet_lan_extension)
