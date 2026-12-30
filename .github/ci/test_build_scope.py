"""Exercise the build policy with the standard library on the trusted runner."""

import subprocess
import unittest
from unittest.mock import patch

import build_scope as scope


class BuildScopeTest(unittest.TestCase):
    def test_docs_do_not_include_packaged_markdown(self):
        self.assertEqual(
            scope.select([
                "AGENTS.md",
                "CLAUDE.md",
                "CONTRIBUTING.md",
                "CONTRIBUTING.zh-CN.md",
                ".github/pull_request_template.md",
                "launcher/README.md",
                "docs/screenshots/launcher.png",
            ]),
            ("docs", [("docs", False)]),
        )
        self.assertEqual(
            scope.select(["launcher/assets/launcher-readme.md"]),
            ("pr", [("rk3326", True), ("h700", False), ("a133", False), ("rk3566", False)]),
        )

    def test_shared_userspace_skips_redundant_secondary_qemu_without_filename_lists(self):
        expected = ("pr", [("rk3326", True), ("h700", False), ("a133", False), ("rk3566", False)])
        for paths in [
            ["launcher/README.md", "launcher/src/ui/chrome.rs", "launcher/src/i18n.rs"],
            ["launcher/src/new_module.rs", "launcher/crates/packages/src/ota.rs", "launcher/Cargo.lock"],
            ["rootfs/usr/lib/gizlet/gizlet-mount-data"],
            ["runtime/defs.bzl", "services/power/main.c", "examples/print-worksheet/worksheet.js"],
        ]:
            with self.subTest(paths=paths):
                self.assertEqual(scope.select(paths), expected)

    def test_board_scope(self):
        for family, soc in scope.SOCS.items():
            with self.subTest(soc=soc):
                paths = [f"soc/{family}/kernel.config", f"targets/sd_image/soc/{family}/BUILD.bazel"]
                self.assertEqual(scope.select(paths + ["README.md"]), ("soc", [(soc, True)]))

        self.assertEqual(
            scope.select(["soc/allwinner/common/config/gizlet-power.conf"]),
            ("soc", [("h700", True), ("a133", True)]),
        )
        self.assertEqual(
            scope.select(["soc/allwinner/common/foo", "soc/allwinner/h700/bar", "README.md"]),
            ("soc", [("h700", True), ("a133", True)]),
        )
        self.assertEqual(
            scope.select(["soc/rockchip/common/config/gizlet-power.conf"]),
            ("soc", [("rk3326", True), ("rk3566", True)]),
        )
        self.assertEqual(
            scope.select(["soc/rockchip/common/foo", "soc/rockchip/rk3566/bar", "README.md"]),
            ("soc", [("rk3326", True), ("rk3566", True)]),
        )
        self.assertEqual(
            scope.select(["soc/rockchip/common/foo", "soc/allwinner/common/bar"]),
            scope.FULL,
        )
        self.assertEqual(
            scope.select(["soc/allwinner/h700/a", "soc/rockchip/rk3566/b"]),
            ("pr", [("rk3326", True), ("h700", True), ("a133", False), ("rk3566", True)]),
        )

    def test_mixed_userspace_and_soc_enables_qemu_on_touched_socs(self):
        self.assertEqual(
            scope.select(["launcher/src/app.rs", "soc/allwinner/h700/kernel.config"]),
            ("pr", [("rk3326", True), ("h700", True), ("a133", False), ("rk3566", False)]),
        )
        self.assertEqual(
            scope.select(["launcher/src/app.rs", "soc/allwinner/common/foo"]),
            ("pr", [("rk3326", True), ("h700", True), ("a133", True), ("rk3566", False)]),
        )
        self.assertEqual(
            scope.select(["launcher/src/app.rs", "soc/rockchip/common/foo"]),
            ("pr", [("rk3326", True), ("h700", False), ("a133", False), ("rk3566", True)]),
        )
        self.assertEqual(
            scope.select([
                "launcher/src/app.rs",
                "soc/allwinner/common/foo",
                "soc/rockchip/rk3566/bar",
            ]),
            scope.FULL,
        )

    def test_uncertain_infra_and_third_party_changes_are_full(self):
        self.assertEqual(scope.select([]), scope.FULL)
        for path in [
            "soc/rockchip/rk3326-unknown/x",
            "new/file",
            "launcher/src/ui/x.rs\ny",
            ".github/workflows/build.yml",
            ".github/ci/build_scope.py",
            "devops/bazel/debian/defs.bzl",
            "devops/bazel/soc/tests/qemu_test.py",
            "third_party/linux/patch.diff",
            "targets/sd_image/soc/defs.bzl",
            "targets/sd_image/soc/features",
            "MODULE.bazel",
            ".bazelrc",
        ]:
            with self.subTest(path=path):
                self.assertEqual(scope.select(["launcher/src/ui/mod.rs", path]), scope.FULL)

    def test_standalone_and_forced_builds(self):
        for args in [
            ("", "", False),
            ("a" * 40, "main", True),
            ("a" * 40, "other", False),
            ("not-a-commit", "main", False),
        ]:
            self.assertEqual(scope.plan(*args), scope.FULL)

    @patch.object(scope, "git")
    def test_existing_head_needs_no_ci_scripts(self, git):
        git.side_effect = [
            b"base\n",
            b"launcher/src/ui/scene.rs\0",
            b"launcher/test_card.sh\0"
            b"devops/scripts/doc_links.py\0"
            b"soc/rockchip/rk3326/BUILD.bazel\0"
            b"soc/allwinner/h700/BUILD.bazel\0"
            b"soc/allwinner/a133/BUILD.bazel\0"
            b"soc/rockchip/rk3566/BUILD.bazel\0",
        ]
        self.assertEqual(
            scope.plan("a" * 40, "main", False),
            ("pr", [("rk3326", True), ("h700", False), ("a133", False), ("rk3566", False)]),
        )

    @patch("builtins.print")
    @patch.object(scope, "git")
    def test_missing_or_ambiguous_history(self, git, _notice):
        git.side_effect = [subprocess.CalledProcessError(1, "git"), b"base1\nbase2\n"]
        for _ in range(2):
            self.assertEqual(scope.plan("a" * 40, "main", False), scope.FULL)

    @patch.object(scope, "git")
    def test_rename_and_old_head(self, git):
        head = "a" * 40
        git.side_effect = [b"base\n", b"devops/scripts/flash.sh\0README.md\0"]
        self.assertEqual(scope.plan(head, "main", False), scope.FULL)
        git.assert_called_with("diff", "--name-only", "--no-renames", "-z", "base", head, "--")
        git.side_effect = [b"base\n", b"launcher/src/ui/scene.rs\0", b"devops/scripts/doc_links.py\0"]
        self.assertEqual(scope.plan(head, "main", False), scope.FULL)
