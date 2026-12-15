#!/bin/sh
# Checks the documentation references of the repository the test's files come
# from (see doc_links.py): Bazel cannot list every Markdown, BUILD and .bzl
# file as an input, so the test reads them from the work tree with git, is
# never cached and runs outside the sandbox.
set -eu
exec python3 -I "$1" "$1"
