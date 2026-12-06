"""Repositories of individually downloaded, SHA-256 pinned upstream files."""

def _pinned_files_impl(ctx):
    batch_size = ctx.attr.max_parallel
    if batch_size < 1:
        fail("max_parallel must be positive")
    items = sorted(ctx.attr.files.items())
    for start in range(0, len(items), batch_size):
        downloads = []
        for name, spec in items[start:start + batch_size]:
            if name.startswith("/") or ".." in name.split("/"):
                fail("Invalid file name: " + name)
            if len(spec) < 2:
                fail("Expected [url, ..., sha256] for " + name)
            urls, sha256 = spec[:-1], spec[-1]
            downloads.append(ctx.download(urls, name, sha256 = sha256, block = False))
        for download in downloads:
            download.wait()
    ctx.file("BUILD.bazel", "exports_files(%s, visibility = [\"//visibility:public\"])\n" % repr(sorted(ctx.attr.files.keys())))

pinned_files = repository_rule(
    implementation = _pinned_files_impl,
    doc = "Downloads each file without unpacking it. Archives stay intact for the native stages.",
    attrs = {
        "files": attr.string_list_dict(mandatory = True, doc = "File name -> [URL, ..., SHA-256]."),
        "max_parallel": attr.int(default = 8, doc = "Maximum concurrent downloads per batch."),
    },
)

def pinned_files_extension(name, files, doc, max_parallel = 8):
    """Returns a module extension that provides one pinned_files repository."""

    def _impl(module_ctx):
        pinned_files(name = name, files = files, max_parallel = max_parallel)
        return module_ctx.extension_metadata(reproducible = True)

    return module_extension(implementation = _impl, doc = doc)
