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

def _oc_opp(profile, kind):
    spec = getattr(profile, "overclock", {}).get(kind)
    return spec["opp"] if spec else "none"

def _board_manifest_entry(profile):
    entry = {
        "id": profile.name,
        "dtb": profile.dtb,
        "name": profile.label,
        "hint": profile.hint,
        "root": profile.root,
    }
    overclock = getattr(profile, "overclock", {})
    if overclock:
        entry["overclock"] = {
            kind: {
                "default_mhz": spec["default_mhz"],
                "max_mhz": spec["max_mhz"],
            }
            for kind, spec in overclock.items()
        }
    return entry

def image_templates(profiles, aliases):
    fallback = profiles[0]
    manual_board_branches = []
    for profile in profiles:
        lines = []
        if profile.root != fallback.root:
            lines.append("        setenv gizlet_root %s" % profile.root)
        cpu_opp = _oc_opp(profile, "cpu")
        gpu_opp = _oc_opp(profile, "gpu")
        if cpu_opp != "none":
            lines.append("        setenv gizlet_oc_cpu_opp %s" % cpu_opp)
        if gpu_opp != "none":
            lines.append("        setenv gizlet_oc_gpu_opp %s" % gpu_opp)
        if lines:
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
    setenv gizlet_root {root}
    setenv gizlet_oc_cpu_opp {oc_cpu_opp}
    setenv gizlet_oc_gpu_opp {oc_gpu_opp}""".format(
            conditions = " && ".join(conditions),
            name = profile.name,
            dtb = profile.dtb,
            root = profile.root,
            oc_cpu_opp = _oc_opp(profile, "cpu"),
            oc_gpu_opp = _oc_opp(profile, "gpu"),
        ))
    _render(
        name = "boot_commands",
        template = "boot/boot.cmd.in",
        out = "boot/boot.cmd",
        substitutions = {
            "@DTB@": fallback.dtb,
            "@ROOT@": fallback.root,
            "@OC_CPU_OPP@": _oc_opp(fallback, "cpu"),
            "@OC_GPU_OPP@": _oc_opp(fallback, "gpu"),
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
