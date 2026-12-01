"""PDFium's Linux arm64 build from bblanchon/pdfium-binaries, for Gizlet runtime 1.

The archive's `lib/libpdfium.so` needs only glibc and libgcc_s. Its LICENSE and
the notices of the libraries built into it under `licenses/` become one file,
`copyright`, which the runtime carries as `share/doc/pdfium/copyright`.
"""

_TAG = "chromium/8193"

def _basename(path):
    return path.basename

def _pdfium_impl(ctx):
    ctx.download_and_extract(
        url = "https://github.com/bblanchon/pdfium-binaries/releases/download/%s/pdfium-linux-arm64.tgz" % _TAG,
        sha256 = "b1277515589da87eff56325f56cbd2cf1c7e5a0cf9ab5ef82af46f3690d36792",
        output = "dist",
    )
    notice = ["PDFium %s, built by https://github.com/bblanchon/pdfium-binaries\n\n" % _TAG, ctx.read("dist/LICENSE")]
    for path in sorted(ctx.path("dist/licenses").readdir(), key = _basename):
        notice.append("\n\n==> licenses/%s <==\n\n" % path.basename)
        notice.append(ctx.read(path))
    ctx.file("copyright", "".join(notice))
    ctx.symlink("dist/lib/libpdfium.so", "libpdfium.so")
    ctx.file("BUILD.bazel", 'exports_files(["copyright", "libpdfium.so"], visibility = ["//visibility:public"])\n')

_pdfium_repository = repository_rule(implementation = _pdfium_impl)

def _pdfium_extension(module_ctx):
    _pdfium_repository(name = "pdfium")
    return module_ctx.extension_metadata(reproducible = True)

pdfium = module_extension(implementation = _pdfium_extension)
