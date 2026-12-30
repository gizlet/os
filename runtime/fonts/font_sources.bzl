"""Pinned inputs for the shared Gizlet Sans fonts."""

_RAW = "https://raw.githubusercontent.com/"
_ATKINSON = _RAW + "google/fonts/38f49ace70adb7c6cfa5953562eba3fd59a01cb7/ofl/atkinsonhyperlegiblenext/"
_NOTO = _RAW + "notofonts/noto-cjk/523d033d6cb47f4a80c58a35753646f5c3608a78/"
_PHOSPHOR = _RAW + "phosphor-icons/web/3d40a3eaa73b25d20d263f0e1e55c9fed3e66809/"

_INPUTS = {
    "Atkinson.ttf": (_ATKINSON + "AtkinsonHyperlegibleNext%5Bwght%5D.ttf", "5a455d1cfa099b601ab70751bb9673e8fe1854dc4500c80e1a220d0d75e31745"),
    "Atkinson-OFL.txt": (_ATKINSON + "OFL.txt", "aca6a428580965d2297d1b718042dd427c2a9443ece3b0d02d758e161e0c4030"),
    "Noto.ttf": (_NOTO + "Sans/Variable/TTF/NotoSansCJKsc-VF.ttf", "990c807e79c25662a5a9ecf7f971baeb2bf2eab9a559e5ecf15cdfdb8561d21f"),
    "Noto-OFL.txt": (_NOTO + "LICENSE", "6a73f9541c2de74158c0e7cf6b0a58ef774f5a780bf191f2d7ec9cc53efe2bf2"),
    "Phosphor-Regular.ttf": (_PHOSPHOR + "src/regular/Phosphor.ttf", "06b91e022b7ee899a63efced879392a74f0bacbda54e4467e9f663220d173a10"),
    "Phosphor-Bold.ttf": (_PHOSPHOR + "src/bold/Phosphor-Bold.ttf", "10a0a1cb4f8156a420f9f84cf34c4e9871e58ed2ddea1f6a8079ad07243a7fb2"),
    "Phosphor.css": (_PHOSPHOR + "src/regular/style.css", "873761b8711147dc516b6102936e9ad005f3a3015349efcde1a496f0326f1051"),
    "Phosphor-MIT.txt": (_PHOSPHOR + "LICENSE", "687fbe52d0eb5c2353eca27a4037e889145ee0b584d3b1abf67581c4a4a4e47c"),
    "fonttools.whl": ("https://files.pythonhosted.org/packages/c7/4e/ce75a57ff3aebf6fc1f4e9d508b8e5810618a33d900ad6c19eb30b290b97/fonttools-4.61.1-py3-none-any.whl", "17d2bf5d541add43822bcf0c43d7d847b160c9bb01d15d5007d84e2217aaa371"),
}

def _sources_impl(ctx):
    downloads = [
        ctx.download(url, name, sha256 = digest, block = False)
        for name, (url, digest) in _INPUTS.items()
    ]
    for download in downloads:
        download.wait()
    ctx.file("BUILD.bazel", """
filegroup(
    name = "inputs",
    srcs = %s,
    visibility = ["//visibility:public"],
)
""" % repr(sorted(_INPUTS.keys())))

_sources = repository_rule(implementation = _sources_impl)

def _fonts_impl(_ctx):
    _sources(name = "gizlet_font_sources")
    return _ctx.extension_metadata(reproducible = True)

fonts = module_extension(implementation = _fonts_impl)
