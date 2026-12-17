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

def _board_manifest_entry(profile):
    return {
        "id": profile.name,
        "dtb": profile.dtb,
        "name": profile.label,
        "hint": profile.hint,
        "root": profile.root,
    }

def image_templates(profiles, aliases):
    fallback = profiles[0]
    manual_board_branches = []
    for profile in profiles:
        lines = ["        setenv gizlet_freq_managed 1"]
        if profile.root != fallback.root:
            lines.append("        setenv gizlet_root %s" % profile.root)
        keyword = "if" if not manual_board_branches else "elif"
        manual_board_branches.append(
            '    %s test "${gizlet_select_file}" = \'%s\'; then\n%s' % (
                keyword,
                profile.dtb,
                "\n".join(lines),
            ),
        )
    manual_boards = ("\n".join(manual_board_branches) + "\n    fi") if manual_board_branches else ""

    branches = []
    for profile in profiles:
        if not profile.detect:
            continue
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
            "@MANUAL_BOARDS@": manual_boards,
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
        "supports_auto": True,
        "default_dtb": fallback.dtb,
        "boards": [_board_manifest_entry(p) for p in profiles],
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
