"""Render the Allwinner sunxi boot script and SD card layout from board profiles."""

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

def sunxi_image_templates(profiles, console):
    fallback = profiles[0]
    branches = []
    for profile in profiles[1:]:
        override = "force-" + profile.dtb.removesuffix(".dtb")
        branches.append("""elif test -e mmc 0:1 {override} && test -e mmc 0:1 {dtb}; then
    setenv gizlet_selection override-{name}
    setenv gizlet_dtb {dtb}
    setenv gizlet_root {root}""".format(
            override = override,
            name = profile.name,
            dtb = profile.dtb,
            root = profile.root,
        ))
    _render(
        name = "boot_commands",
        template = "boot/boot.cmd.in",
        out = "boot/boot.cmd",
        substitutions = {
            "@CONSOLE@": console,
            "@DTB@": fallback.dtb,
            "@ROOT@": fallback.root,
            "@OVERRIDE@": "force-" + fallback.dtb.removesuffix(".dtb"),
            "@DETECT@": "\n".join(branches),
        },
    )
    _render(
        name = "card_layout",
        template = "sdcard.cfg.in",
        out = "sdcard.cfg",
        substitutions = {"@TREES@": ", ".join(['"%s"' % p.dtb for p in profiles])},
    )
