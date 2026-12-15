"""Explicit development builds of gizlet/g31. No default candidate."""

_ARCHIVE = "g31-runtime-aarch64.tar"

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
    digest = _digest(manifest["files"].get(_ARCHIVE), _ARCHIVE)
    ctx.download(base + "/" + _ARCHIVE, _ARCHIVE, sha256 = digest)
    ctx.file("graphics.sha256", pin + "\n", executable = False)
    ctx.file("BUILD.bazel", 'exports_files(["graphics.json", "graphics.sha256", "%s"])\n' % _ARCHIVE)

g31_development = repository_rule(
    implementation = _g31_impl,
    doc = "Fetches the explicitly pinned manifest, then its matching Runtime 1 tar.",
)
