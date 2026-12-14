"""Render the shared boot, board metadata, and image layout from the installed profiles."""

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

def _write_impl(ctx):
    ctx.actions.write(
        output = ctx.outputs.out,
        content = ctx.attr.content,
    )

_write = rule(
    implementation = _write_impl,
    attrs = {
        "out": attr.output(mandatory = True),
        "content": attr.string(mandatory = True),
    },
)

def image_templates(profiles, aliases):
    fallback = profiles[0]
    manual_root_branches = []
    for profile in profiles:
        if profile.root != fallback.root:
            keyword = "if" if not manual_root_branches else "elif"
            manual_root_branches.append(
                '    %s test "${gizlet_select_file}" = \'%s\'; then\n        setenv gizlet_root %s' % (
                    keyword,
                    profile.dtb,
                    profile.root,
                ),
            )
    manual_roots = ("\n".join(manual_root_branches) + "\n    fi") if manual_root_branches else ""

    branches = []
    for profile in profiles:
        conditions = [
            "test \"${%s}\" = '%s'" % (key, value)
            for key, value in profile.detect.items()
        ] + ["test -e mmc 1:1 dtbs/" + profile.dtb]
        branches.append("""elif {conditions}; then
    setenv gizlet_selection {name}
    setenv gizlet_dtb dtbs/{dtb}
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
            "@MANUAL_ROOTS@": manual_roots,
            "@DETECT@": "\n".join(branches),
        },
    )
    _write(
        name = "boot_selection",
        out = "boot/selection.txt",
        content = "auto\n",
    )
    boards_manifest = {
        "schema_version": 1,
        "default_dtb": fallback.dtb,
        "boards": [
            {
                "id": p.name,
                "dtb": p.dtb,
                "name": p.label,
                "hint": p.hint,
                "root": p.root,
            }
            for p in profiles
        ],
    }
    _write(
        name = "boards_manifest",
        out = "boot/boards.json",
        content = json.encode_indent(boards_manifest, indent = "  ") + "\n",
    )
    _render(
        name = "card_layout",
        template = "sdcard.cfg.in",
        out = "sdcard.cfg",
        substitutions = {
            "@ALIASES@": ", ".join(['"%s"' % name for name in aliases]),
            "@DTBS@": "\n".join(['        file "dtbs/%s" { image = "%s" }' % (p.dtb, p.dtb) for p in profiles]),
        },
    )
