"""Render the shared boot and image layout from the installed profiles."""

def _render_impl(ctx):
    ctx.actions.expand_template(
        template = ctx.file.template,
        output = ctx.outputs.out,
        substitutions = ctx.attr.substitutions,
    )

_render = rule(
    implementation = _render_impl,
    attrs = {
        "template": attr.label(allow_single_file = True, mandatory = True),
        "out": attr.output(mandatory = True),
        "substitutions": attr.string_dict(),
    },
)

def image_templates(profiles, aliases):
    fallback = profiles[0]
    selection = []
    for profile in profiles[1:]:
        selection.append("""if test "${{hwrev}}" = {hwrev} && test -e mmc 1:1 {dtb}; then
    if test -e mmc 1:1 force-{boot_id}; then
        echo Using {fallback} display override
    else
        setenv gizlet_dtb {dtb}
        setenv gizlet_root {root}
    fi
fi""".format(hwrev = profile.hwrev, dtb = profile.dtb, fallback = fallback.name, boot_id = fallback.dtb.removesuffix(".dtb"), root = profile.root))
    _render(
        name = "boot_commands",
        template = "boot/boot.cmd.in",
        out = "boot/boot.cmd",
        substitutions = {"@DTB@": fallback.dtb, "@ROOT@": fallback.root, "@SELECTION@": "\n".join(selection)},
    )
    _render(
        name = "card_layout",
        template = "sdcard.cfg.in",
        out = "sdcard.cfg",
        substitutions = {"@TREES@": ", ".join(['"%s"' % name for name in [p.dtb for p in profiles] + aliases])},
    )
