"""Cargo inputs for programs built in the build VM: crates vendored from a
Cargo.lock by checksum or pinned git archive, and the Rust toolchain that runs
there.

The build VM is AArch64 Linux, so its Rust is the official aarch64-unknown-linux-gnu
release, pinned like the host toolchain in MODULE.bazel.
"""

_RUST_DIST = "https://static.rust-lang.org/dist/2026-11-12/"
_RUST_VERSION = "1.100.0"
_RUST_TRIPLE = "aarch64-unknown-linux-gnu"

# Component -> (archive SHA-256, directory inside the archive).
_RUST_COMPONENTS = {
    "cargo": ("d07ee80eb6ba3c5845c554ac88086e1ff5d63f83d99c3c09cb32504cbedd6844", "cargo"),
    "rust-std": ("c73f62fbe5d837f9807ed9e0076575dd8d3475c79af2b30e3570d328e6713f8f", "rust-std-" + _RUST_TRIPLE),
    "rustc": ("fcbfa5b8a0cb28f0c4edfb6dda6910ee910993db31f05258613f5cd5b851263a", "rustc"),
}

_CRATES = "https://static.crates.io/crates/{name}/{name}-{version}.crate"
_REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"

# The Launcher's git dependencies: repository URL -> (commit, SHA-256 of
# GitHub's archive of that commit). Cargo.lock names the commit of each git
# dependency; a dependency missing here, or locked to another commit, fails.
_LAUNCHER_GIT = {
    "https://github.com/gizlet/device-input": ("f6adbbaacd71c1079348b961f3ed67b78bcf3ff8", "8e0014ac75ce72e129cf455fe8ae5573ef2001ce5a30ebfaf9a43371e7d06d5a"),
    "https://github.com/gizlet/gizlet": ("e1c5faca49393494b32c71472295b4c81024ec2f", "2fc3043194f0209fc2e9d0b7130479523144b21b55c09c5d7c1cf8df024c8794"),
    "https://github.com/gizlet/rayui": ("d82788be4e40bda11ff96460d872778ce479ddf6", "994ee2d6f63b8b229322668edc42eb1a9d070d52ffb0d8441cfcf2336d25d186"),
    "https://github.com/gizlet/rom-index": ("242021da53ae22768878742983c40f2ecfa5ccd8", "168d883b8f78c4aa357d4b03eed7788f9c97d7bdba7344626ddbb897f85cf490"),
}

def cargo_lock_packages(text):
    """Returns the [[package]] tables of a Cargo.lock as dicts of string fields."""
    packages = []
    current = None
    for line in text.splitlines():
        line = line.strip()
        if line == "[[package]]":
            current = {}
            packages.append(current)
        elif line.startswith("["):
            current = None
        elif current != None and " = \"" in line:
            key, value = line.split(" = ", 1)
            current[key] = value.strip("\"")
    return packages

def _git_source(source):
    """Splits `git+URL?KIND=VALUE#COMMIT` into (URL, KIND, VALUE, COMMIT)."""
    url, _, commit = source.removeprefix("git+").partition("#")
    url, _, query = url.partition("?")
    kind, _, value = query.partition("=")
    return url, kind, value, commit

def _vendored_crates_impl(ctx):
    pending = []
    git = []
    sources = {}
    for package in cargo_lock_packages(ctx.read(ctx.attr.lock)):
        source = package.get("source")
        if source == None:
            continue
        if source.startswith("git+"):
            url, kind, value, commit = _git_source(source)
            pinned = ctx.attr.git.get(url, "").split(" ")
            if pinned[0] != commit or len(pinned) != 2:
                fail("Unpinned git dependency %s at %s: add its commit and archive SHA-256 to repositories.bzl" % (url, commit))
            git.append((package["name"], package["version"], url, commit, pinned[1]))
            sources[source.partition("#")[0]] = (url, kind, value)
            continue
        if source != _REGISTRY or "checksum" not in package:
            fail("Unsupported Cargo.lock source for %s: %s" % (package["name"], source))
        directory = "%s-%s" % (package["name"], package["version"])
        archive = "crates/%s.crate" % directory
        pending.append((directory, package["checksum"], archive, ctx.download(
            url = _CRATES.format(name = package["name"], version = package["version"]),
            output = archive,
            sha256 = package["checksum"],
            block = False,
        )))
    for directory, checksum, archive, download in pending:
        download.wait()
        ctx.extract(archive, output = "vendor/" + directory, strip_prefix = directory, type = "tar.gz")
        ctx.file("vendor/%s/.cargo-checksum.json" % directory, json.encode({"files": {}, "package": checksum}))
        ctx.delete(archive)

    # A git dependency is the crate at the root of its repository, at the
    # commit Cargo.lock names. Cargo reads it from the same directory through
    # the source replacement in cargo-sources.toml.
    for name, version, url, commit, sha256 in git:
        owner_repo = url.removeprefix("https://github.com/").removesuffix(".git")
        if owner_repo == url:
            fail("Only GitHub git dependencies are supported: %s" % url)
        directory = "vendor/%s-%s" % (name, version)
        ctx.download_and_extract(
            url = "https://codeload.github.com/%s/tar.gz/%s" % (owner_repo, commit),
            output = directory,
            sha256 = sha256,
            type = "tar.gz",
            strip_prefix = "%s-%s" % (owner_repo.split("/")[1], commit),
        )
        if not ctx.path(directory + "/Cargo.toml").exists:
            fail("%s has no crate at its root" % url)
        ctx.file(directory + "/.cargo-checksum.json", json.encode({"files": {}, "package": None}))
    config = []
    for source, (url, kind, value) in sorted(sources.items()):
        config.append('[source."%s"]\ngit = "%s"\n' % (source, url))
        if kind:
            config.append('%s = "%s"\n' % (kind, value))
        config.append('replace-with = "vendored"\n\n')
    ctx.file("cargo-sources.toml", "".join(config))

    # Files of git crates that a build installs, such as font and IME notices,
    # under names that stay the same across versions: CRATE/DIRECTORY/FILE.
    exported = []
    for name, version, _, _, _ in git:
        for subdirectory in ctx.attr.exports.get(name, []):
            for f in ctx.path("vendor/%s-%s/%s" % (name, version, subdirectory)).readdir():
                path = "%s/%s/%s" % (name, subdirectory, f.basename)
                ctx.symlink(f, path)
                exported.append(path)
    ctx.file("BUILD.bazel", """\
package(default_visibility = ["//visibility:public"])

exports_files(%s)

filegroup(
    name = "vendor",
    srcs = glob(["vendor/**"]) + ["cargo-sources.toml"],
)
""" % json.encode(sorted(exported)))

vendored_crates = repository_rule(
    implementation = _vendored_crates_impl,
    doc = """Downloads every package of a Cargo.lock into vendor/, for Cargo's directory source.

crates.io packages are checked against the lock's checksums, and git packages
against the archive SHA-256 in `git`. cargo-sources.toml points their git
sources at the same directory: append it to a Cargo configuration whose
`vendored` source is that directory.""",
    attrs = {
        "lock": attr.label(mandatory = True, allow_single_file = True),
        "git": attr.string_dict(doc = "Git repository URL -> \"COMMIT SHA256\" of GitHub's archive of the commit."),
        "exports": attr.string_list_dict(doc = "Git crate name -> directories of it whose files to export as CRATE/DIRECTORY/FILE."),
    },
)

def _rust_linux_impl(ctx):
    for component, (sha256, inner) in _RUST_COMPONENTS.items():
        name = "%s-%s-%s" % (component, _RUST_VERSION, _RUST_TRIPLE)
        ctx.download_and_extract(
            url = _RUST_DIST + name + ".tar.xz",
            sha256 = sha256,
            output = component,
            strip_prefix = name + "/" + inner,
        )
    ctx.file("BUILD.bazel", """\
package(default_visibility = ["//visibility:public"])

filegroup(
    name = "toolchain",
    srcs = glob(["cargo/**", "rust-std/**", "rustc/**"]),
)
""")

rust_linux = repository_rule(
    implementation = _rust_linux_impl,
    doc = "Rust %s for %s: rustc, cargo and the standard library as separate trees." % (_RUST_VERSION, _RUST_TRIPLE),
)

def _cargo_impl(module_ctx):
    vendored_crates(
        name = "launcher_crates",
        lock = Label("//launcher:Cargo.lock"),
        git = {url: "%s %s" % pin for url, pin in _LAUNCHER_GIT.items()},
        # rayui's bundled fonts and offline IME dictionaries, whose notices ship with the Launcher.
        exports = {"rayui": ["fonts", "assets/ime"]},
    )
    rust_linux(name = "rust_aarch64_linux")
    return module_ctx.extension_metadata(reproducible = True)

cargo = module_extension(
    implementation = _cargo_impl,
    doc = "Provides the launcher's vendored crates and the build VM's Rust toolchain.",
)
