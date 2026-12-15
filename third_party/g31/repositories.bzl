"""Explicit development builds of gizlet/g31. No default candidate."""

def _digest(value, name):
    if type(value) != "string" or len(value) != 64 or not all([c in "0123456789abcdef" for c in value.elems()]):
        fail("Expected lowercase SHA-256 for " + name)
    return value

def _g31_impl(ctx):
    base = ctx.getenv("G31_DIST_URL", "").rstrip("/")
    if not base.startswith(("https://", "file:///")):
        fail("Set --repo_env=G31_DIST_URL to the absolute file:/// or HTTPS directory of the development package")
    pin = _digest(ctx.getenv("G31_MANIFEST_SHA256"), "G31_MANIFEST_SHA256")
    ctx.download(base + "/graphics.json", "graphics.json", sha256 = pin)
    manifest = json.decode(ctx.read("graphics.json"))
    if manifest.get("schema") != 1 or manifest.get("target") != "aarch64-unknown-linux-gnu" or manifest.get("qualification") != "development":
        fail("Expected the schema 1 Linux AArch64 G31 development manifest")
    archive = "g31-sdk-aarch64.tar" if ctx.attr.sdk else "g31-runtime-aarch64.tar"
    digest = _digest(manifest["files"].get(archive), archive)
    ctx.download(base + "/" + archive, archive, sha256 = digest)
    ctx.file("graphics.sha256", pin + "\n", executable = False)
    ctx.file("BUILD.bazel", 'exports_files(["graphics.json", "graphics.sha256", "%s"])\n' % archive)

g31_development = repository_rule(
    implementation = _g31_impl,
    attrs = {"sdk": attr.bool(default = False)},
    doc = "Fetches the pinned development manifest and exactly one matching archive.",
)
