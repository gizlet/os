"""Checks the repository's documentation references.

Every relative link in a tracked Markdown file names a tracked file or folder,
and a #fragment in a link to a Markdown file names one of its headings, as
GitHub writes their anchors, or an HTML id. Every rootfs/usr/... path in a
comment of a BUILD or .bzl file names a tracked file or folder. The render
batch runtime/README.md states, `N × M`, is the one
runtime/raylib/build_raylib.sh builds raylib with.

Usage: doc_links.py FILE_IN_THE_REPOSITORY

The repository is the git work tree holding the file, which doc_links_test.sh
passes through Bazel's runfiles.
"""

from pathlib import Path, PurePosixPath
import re
import subprocess
import sys
from urllib.parse import unquote

INLINE_LINK = re.compile(r"!?\[(?:[^\[\]]|\[[^\[\]]*\])*\]\(\s*<?([^()\s>]*(?:\([^()\s]*\)[^()\s>]*)*)>?(?:\s+\"[^\"]*\")?\s*\)")
REFERENCE = re.compile(r"^ {0,3}\[[^\]]+\]:\s*<?(\S+?)>?(?:\s+\"[^\"]*\")?\s*$")
HEADING = re.compile(r"^ {0,3}(#{1,6})\s+(.*?)\s*#*\s*$")
HTML_ID = re.compile(r"""<[^>]*\b(?:id|name)\s*=\s*["']([^"']+)["']""")
ROOTFS_PATH = re.compile(r"rootfs/usr/[\w./+-]*[\w+-]")
EXTERNAL = re.compile(r"^(?:[a-z][a-z0-9+.-]*:|//)", re.I)


def git_files(root):
    out = subprocess.run(["git", "-C", str(root), "ls-files", "-z"], check=True, capture_output=True).stdout
    return [name for name in out.decode().split("\0") if name]


def strip_code(text):
    """The text with fenced code blocks blanked and code spans emptied, lines kept in place."""
    lines = text.split("\n")
    fence = None
    for i, line in enumerate(lines):
        match = re.match(r"^ {0,3}(`{3,}|~{3,})", line)
        if fence:
            if match and match.group(1)[0] == fence[0] and len(match.group(1)) >= len(fence):
                fence = None
            lines[i] = ""
        elif match:
            fence = match.group(1)
            lines[i] = ""
        else:
            lines[i] = re.sub(r"(`+)(?:(?!\1).)+?\1", "``", line)
    return lines


def slug(heading):
    """The anchor GitHub gives a heading."""
    text = re.sub(r"!?\[([^\]]*)\]\([^)]*\)", r"\1", heading)
    text = re.sub(r"<[^>]+>", "", text)
    text = text.replace("`", "").strip().lower()
    text = re.sub(r"[^\w\- ]", "", text)
    return text.replace(" ", "-")


def anchors(path):
    found = set()
    counts = {}
    for line in strip_code(path.read_text(encoding="utf-8")):
        match = HEADING.match(line)
        if match:
            base = slug(match.group(2))
            n = counts.get(base, 0)
            counts[base] = n + 1
            found.add(base if n == 0 else f"{base}-{n}")
    for line in path.read_text(encoding="utf-8").split("\n"):
        found.update(HTML_ID.findall(line))
    return found


def check_markdown(root, tracked, folders):
    problems = []
    cache = {}
    for name in sorted(n for n in tracked if n.endswith(".md")):
        here = PurePosixPath(name).parent
        for number, line in enumerate(strip_code((root / name).read_text(encoding="utf-8")), 1):
            targets = INLINE_LINK.findall(line)
            reference = REFERENCE.match(line)
            if reference:
                targets.append(reference.group(1))
            for target in targets:
                if not target or EXTERNAL.match(target):
                    continue
                path, _, fragment = target.partition("#")
                path = unquote(path.split("?")[0])
                if path:
                    joined = PurePosixPath(path[1:]) if path.startswith("/") else here / path
                    parts = []
                    for part in joined.parts:
                        if part == "..":
                            if not parts:
                                parts = None
                                break
                            parts.pop()
                        elif part != ".":
                            parts.append(part)
                    resolved = "/".join(parts) if parts is not None else None
                    if resolved is None or (resolved not in tracked and resolved not in folders):
                        problems.append(f"{name}:{number}: {target}: no such file in the repository")
                        continue
                else:
                    resolved = name
                if fragment and resolved.endswith(".md"):
                    if resolved not in cache:
                        cache[resolved] = anchors(root / resolved)
                    if unquote(fragment) not in cache[resolved]:
                        problems.append(f"{name}:{number}: {target}: {resolved} has no heading or id {fragment}")
    return problems


def check_build_comments(root, tracked, folders):
    problems = []
    for name in sorted(tracked):
        base = PurePosixPath(name).name
        if base not in ("BUILD", "BUILD.bazel") and not base.endswith(".bzl"):
            continue
        for number, line in enumerate((root / name).read_text(encoding="utf-8").split("\n"), 1):
            comment = comment_of(line)
            for path in ROOTFS_PATH.findall(comment):
                if path not in tracked and path not in folders:
                    problems.append(f"{name}:{number}: {path}: no such file in the repository")
    return problems


def check_raylib_batch(root):
    """runtime/README.md's `N × M` render batch against build_raylib.sh's -D values."""
    script = (root / "runtime/raylib/build_raylib.sh").read_text(encoding="utf-8")
    buffers = re.findall(r"-DRL_DEFAULT_BATCH_BUFFERS=(\d+)", script)
    elements = re.findall(r"-DRL_DEFAULT_BATCH_BUFFER_ELEMENTS=(\d+)", script)
    if len(buffers) != 1 or len(elements) != 1:
        return [f"runtime/raylib/build_raylib.sh: expected one RL_DEFAULT_BATCH_BUFFERS and one RL_DEFAULT_BATCH_BUFFER_ELEMENTS, "
                f"found {buffers} and {elements}"]
    built = f"{buffers[0]} × {elements[0]}"
    readme = (root / "runtime/README.md").read_text(encoding="utf-8").split("\n")
    stated = [(number, match) for number, line in enumerate(readme, 1)
              for match in re.findall(r"`(\d+ × \d+)` render batch", line)]
    if len(stated) != 1:
        return [f"runtime/README.md: expected one `N × M` render batch, found {len(stated)}"]
    number, batch = stated[0]
    if batch != built:
        return [f"runtime/README.md:{number}: `{batch}` render batch, but build_raylib.sh builds raylib with {built}"]
    return []


def comment_of(line):
    """The comment of a Starlark line: from a # outside a string to the end."""
    quote = None
    i = 0
    while i < len(line):
        c = line[i]
        if quote:
            if c == "\\":
                i += 1
            elif line.startswith(quote, i):
                i += len(quote) - 1
                quote = None
        elif line.startswith('"""', i) or line.startswith("'''", i):
            quote = line[i:i + 3]
            i += 2
        elif c in "\"'":
            quote = c
        elif c == "#":
            return line[i:]
        i += 1
    return ""


def main():
    root = Path(sys.argv[1]).resolve().parent
    root = Path(subprocess.run(["git", "-C", str(root), "rev-parse", "--show-toplevel"], check=True, capture_output=True,
                               text=True).stdout.strip())
    tracked = set(git_files(root))
    folders = {str(parent) for name in tracked for parent in PurePosixPath(name).parents if str(parent) != "."}
    problems = check_markdown(root, tracked, folders) + check_build_comments(root, tracked, folders) + check_raylib_batch(root)
    for problem in problems:
        print(problem)
    if problems:
        print(f"{len(problems)} broken documentation references", file=sys.stderr)
        sys.exit(1)
    print(f"documentation references ok in {root}")


if __name__ == "__main__":
    main()
