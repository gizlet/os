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
    branches = []
    for profile in profiles[1:]:
        override = "force-" + profile.dtb.removesuffix(".dtb")
        branches.append("""elif test -e mmc 1:1 {override} && test -e mmc 1:1 {dtb}; then
    setenv gizlet_selection override-{name}
    setenv gizlet_dtb {dtb}
    setenv gizlet_root {root}""".format(
            override = override,
            name = profile.name,
            dtb = profile.dtb,
            root = profile.root,
        ))
    for profile in profiles:
        conditions = [
            "test \"${%s}\" = '%s'" % (key, value)
            for key, value in profile.detect.items()
        ] + ["test -e mmc 1:1 " + profile.dtb]
        branches.append("""elif {conditions}; then
    setenv gizlet_selection {name}
    setenv gizlet_dtb {dtb}
    setenv gizlet_root {root}""".format(
            conditions = " && ".join(conditions),
            name = profile.name,
            dtb = profile.dtb,
            root = profile.root,
        ))
    _render(
        name = "boot_commands",
        template = "boot/boot.cmd.in",
        out = "boot/boot.cmd",
        substitutions = {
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
        substitutions = {"@TREES@": ", ".join(['"%s"' % name for name in [p.dtb for p in profiles] + aliases])},
    )
