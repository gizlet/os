"""Select the PR build matrix from the trusted workflow checkout, never from PR code."""

import json
import os
import re
import subprocess


SOCS = {
    "rockchip/rk3326": "rk3326",
    "allwinner/h700": "h700",
    "allwinner/a133": "a133",
    "rockchip/rk3566": "rk3566",
}
FULL = ("full", list(SOCS.values()))

# Keep this list narrow. Some Markdown (e.g. launcher/assets/) ships on the card.
DOCS = re.compile(
    r"AGENTS\.md|README(?:\.zh-CN)?\.md|(?:launcher|runtime|devops/bazel/(?:soc|krun))/README\.md"
    r"|docs/(?:[\w./-]+\.md|screenshots/[\w-]+\.png)"
)
UI = re.compile(r"launcher/src/(?:ui/\w+|i18n|layout|theme|confirm|keyboard)\.rs")
# The full boot scenario exercises the Store, navigation, services and audio.
# Keep the broker, permissions, volumes, OTA, inbox, packaging and new modules on full CI.
LAUNCHER = re.compile(
    r"launcher/(?:src/(?:app|app/(?:redesign|search|now_playing)|store|storefront|search_index"
    r"|input|audio_tuning|diagnostics/audio)|tests/(?:launcher_gates|store_catalog))\.rs"
)


def select(paths):
    if not paths:
        return FULL
    code = [path for path in paths if not DOCS.fullmatch(path)]
    if not code:
        return "docs", ["docs"]
    if all(UI.fullmatch(path) for path in code):
        return "ui", ["rk3326"]
    if all(UI.fullmatch(path) or LAUNCHER.fullmatch(path) for path in code):
        return "launcher", ["rk3326"]
    for family, soc in SOCS.items():
        if all(path.startswith((f"soc/{family}/", f"targets/sd_image/soc/{family}/")) for path in code):
            return "soc", [soc]
    return FULL


def git(*args):
    return subprocess.check_output(["git", *args])


def plan(head, base, force):
    if force or base != "main" or not re.fullmatch(r"[0-9a-f]{40}", head):
        return FULL
    try:
        # HEAD is the immutable main revision that handled this request. Only look at
        # tree metadata. --no-renames includes both sides of moves between scopes.
        bases = git("merge-base", "--all", "HEAD", head).splitlines()
        if len(bases) != 1:
            return FULL
        diff = git("diff", "--name-only", "--no-renames", "-z", bases[0].decode(), head, "--")
        if not diff.endswith(b"\0"):
            return FULL
        paths = diff.decode().split("\0")[:-1]
        mode, targets = select(paths)
        if mode != "full":
            # Old branches may predate the targets used by the fast paths.
            required = ["devops/scripts/doc_links.py", "launcher/test_card.sh"]
            for family, soc in SOCS.items():
                if soc in targets:
                    required.append(f"soc/{family}/BUILD.bazel")
            present = git("ls-tree", "--name-only", "-r", "-z", head, "--", *required)
            if set(present.decode().split("\0")[:-1]) != set(required):
                return FULL
        return mode, targets
    except (subprocess.CalledProcessError, UnicodeError):
        print("::warning::Incomplete PR history or paths. Running all four builds.")
        return FULL


if __name__ == "__main__":
    mode, targets = plan(os.getenv("PR_HEAD", ""), os.getenv("BASE_REF", ""), os.getenv("FULL") != "false")
    matrix = {"include": [
        {"target": target, "label": "Documentation" if target == "docs" else f"Bazel ({target.upper()})"}
        for target in targets
    ]}
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
        print(f"mode={mode}", file=output)
        print(f"matrix={json.dumps(matrix)}", file=output)
    note = f"Build scope **{mode}** · {', '.join(targets)}"
    print(note)
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as summary:
        print(note, file=summary)
