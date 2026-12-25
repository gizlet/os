"""Render the Allwinner sunxi boot script, board metadata, and SD card layout from board profiles."""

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

def sunxi_image_templates(profiles, console, variant = "", disk_signature = None):
    rule_suffix = "_" + variant if variant else ""
    file_suffix = "-" + variant if variant else ""
    fallback = profiles[0]
    manual_board_branches = []
    for profile in profiles:
        if profile.root == fallback.root:
            continue
        keyword = "if" if not manual_board_branches else "elif"
        manual_board_branches.append(
            '    %s test "${gizlet_select_file}" = \'%s\'; then\n        setenv gizlet_root %s' % (
                keyword,
                profile.dtb,
                profile.root,
            ),
        )
    manual_boards = ("\n" + "\n".join(manual_board_branches) + "\n    fi") if manual_board_branches else ""

    branches = []
    for profile in profiles[1:]:
        override = "force-" + profile.dtb.removesuffix(".dtb")
        branches.append("""elif test -e mmc 0:1 {override} && test -e mmc 0:1 dtbs/{dtb}; then
    setenv gizlet_selection override-{name}
    setenv gizlet_dtb dtbs/{dtb}
    setenv gizlet_root {root}""".format(
            override = override,
            name = profile.name,
            dtb = profile.dtb,
            root = profile.root,
        ))
    _render(
        name = "boot_commands" + rule_suffix,
        template = "boot/boot.cmd.in",
        out = "boot/boot%s.cmd" % file_suffix,
        substitutions = {
            "@CONSOLE@": console,
            "@DTB@": fallback.dtb,
            "@ROOT@": fallback.root,
            "@OVERRIDE@": "force-" + fallback.dtb.removesuffix(".dtb"),
            "@MANUAL_BOARDS@": manual_boards,
            "@DETECT@": ("\n" + "\n".join(branches)) if branches else "",
        },
    )
    if not variant:
        _write(
            name = "boot_selection",
            out = "boot/selection.txt",
            content = fallback.dtb + "\n",
        )
    boards_manifest = {
        "schema_version": 1,
        "supports_auto": False,
        "default_dtb": fallback.dtb,
        "boards": [_board_manifest_entry(p) for p in profiles],
    }
    _write(
        name = "boards_manifest" + rule_suffix,
        out = "boot/boards%s.json" % file_suffix,
        content = json.encode_indent(boards_manifest, indent = "  ") + "\n",
    )
    card_substitutions = {
        "@DTBS@": "\n".join(['        file "dtbs/%s" { image = "%s" }' % (p.dtb, p.dtb) for p in profiles]),
    }
    if disk_signature != None:
        card_substitutions["@DISK_SIGNATURE@"] = disk_signature
    _render(
        name = "card_layout" + rule_suffix,
        template = "sdcard.cfg.in",
        out = "sdcard%s.cfg" % file_suffix,
        substitutions = card_substitutions,
    )
