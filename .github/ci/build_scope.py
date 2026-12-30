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
ALL_SOCS = tuple(SOCS.values())
SOC_PREFIXES = {
    "rk3326": ("soc/rockchip/rk3326/", "targets/sd_image/soc/rockchip/rk3326/"),
    "h700": ("soc/allwinner/h700/", "targets/sd_image/soc/allwinner/h700/"),
    "a133": ("soc/allwinner/a133/", "targets/sd_image/soc/allwinner/a133/"),
    "rk3566": ("soc/rockchip/rk3566/", "targets/sd_image/soc/rockchip/rk3566/"),
}
# What the two SoCs of a vendor share. A change there concerns both of them.
COMMON_PREFIXES = {
    "soc/rockchip/common/": ("rk3326", "rk3566"),
    "soc/allwinner/common/": ("h700", "a133"),
}
# Shared ARM64 userspace trees whose QEMU guest checks run the same Cortex-A35
# virtual machine across all four boards. On PRs limited to these (and optional
# SoC trees), RK3326 runs the complete release_tests suite while untouched
# boards still build their card images and run image/rootfs checks without
# repeating QEMU boot_test; pushes to main and /ci full run QEMU on all four.
SHARED_USERSPACE = ("launcher/", "rootfs/", "runtime/", "services/", "examples/")
KNOWN_SOC_PREFIXES = tuple(COMMON_PREFIXES) + tuple(p for prefixes in SOC_PREFIXES.values() for p in prefixes)
FULL = ("full", [(soc, True) for soc in ALL_SOCS])

# Keep this list narrow. Some Markdown (e.g. launcher/assets/) ships on the card.
DOCS = re.compile(
    r"(?:AGENTS|CLAUDE)\.md|(?:README|CONTRIBUTING)(?:\.zh-CN)?\.md|\.github/pull_request_template\.md"
    r"|(?:launcher|runtime|devops/bazel/(?:soc|krun))/README\.md"
    r"|docs/(?:[\w./-]+\.md|screenshots/[\w-]+\.png)"
)


def _touches_soc(paths, soc):
    prefixes = SOC_PREFIXES[soc] + tuple(common for common, socs in COMMON_PREFIXES.items() if soc in socs)
    return any(path.startswith(prefixes) for path in paths)


def select(paths):
    if not paths or any(not path or "\n" in path or "\r" in path or ".." in path.split("/") for path in paths):
        return FULL
    code = [path for path in paths if not DOCS.fullmatch(path)]
    if not code:
        return "docs", [("docs", False)]
    for soc in ALL_SOCS:
        if all(path.startswith(SOC_PREFIXES[soc]) for path in code):
            return "soc", [(soc, True)]
    for common, socs in COMMON_PREFIXES.items():
        vendor = (common,) + tuple(p for soc in socs for p in SOC_PREFIXES[soc])
        if all(path.startswith(vendor) for path in code):
            return "soc", [(soc, True) for soc in socs]
    # Fail closed: anything outside shared userspace and known SoC trees
    # (such as .github/, devops/, third_party/, MODULE.bazel, targets/sd_image/soc/defs.bzl)
    # runs QEMU on all four boards.
    if not all(path.startswith(SHARED_USERSPACE + KNOWN_SOC_PREFIXES) for path in code):
        return FULL
    entries = [(soc, soc == "rk3326" or _touches_soc(code, soc)) for soc in ALL_SOCS]
    if all(qemu for _, qemu in entries):
        return FULL
    return "pr", entries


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
        mode, entries = select(paths)
        if mode != "full":
            # Old branches may predate the targets used by the fast paths.
            targets = {target for target, _ in entries}
            required = ["devops/scripts/doc_links.py", "launcher/test_card.sh"]
            for family, soc in SOCS.items():
                if soc in targets:
                    required.append(f"soc/{family}/BUILD.bazel")
            present = git("ls-tree", "--name-only", "-r", "-z", head, "--", *required)
            if set(present.decode().split("\0")[:-1]) != set(required):
                return FULL
        return mode, entries
    except (subprocess.CalledProcessError, UnicodeError):
        print("::warning::Incomplete PR history or paths. Running all four builds.")
        return FULL


if __name__ == "__main__":
    mode, entries = plan(os.getenv("PR_HEAD", ""), os.getenv("BASE_REF", ""), os.getenv("FULL") != "false")
    matrix = {"include": [
        {
            "target": target,
            "label": "Documentation" if target == "docs" else f"Bazel ({target.upper()})",
            "qemu": qemu,
        }
        for target, qemu in entries
    ]}
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
        print(f"mode={mode}", file=output)
        print(f"matrix={json.dumps(matrix)}", file=output)
    rendered = ", ".join(
        target if target == "docs" else f"{target} ({'qemu' if qemu else 'image'})"
        for target, qemu in entries
    )
    note = f"Build scope **{mode}** · {rendered}"
    print(note)
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as summary:
        print(note, file=summary)
