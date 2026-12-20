"""Exercise the build policy with the standard library on the trusted runner."""

import subprocess
import unittest
from unittest.mock import patch

import build_scope as scope


class BuildScopeTest(unittest.TestCase):
    def test_docs_do_not_include_packaged_markdown(self):
        self.assertEqual(scope.select(["AGENTS.md", "launcher/README.md", "docs/screenshots/launcher.png"]),
                         ("docs", ["docs"]))
        self.assertEqual(scope.select(["launcher/assets/launcher-readme.md"]), scope.FULL)

    def test_launcher(self):
        ui = ["launcher/README.md", "launcher/src/ui/chrome.rs", "launcher/src/i18n.rs"]
        self.assertEqual(scope.select(ui), ("ui", ["rk3326"]))
        for path in ["app.rs", "app/search.rs", "store.rs", "diagnostics/audio.rs"]:
            with self.subTest(path=path):
                self.assertEqual(scope.select(ui + ["launcher/src/" + path]), ("launcher", ["rk3326"]))

    def test_board_scope(self):
        for family, soc in scope.SOCS.items():
            with self.subTest(soc=soc):
                paths = [f"soc/{family}/kernel.config", f"targets/sd_image/soc/{family}/BUILD.bazel"]
                self.assertEqual(scope.select(paths + ["README.md"]), ("soc", [soc]))
                self.assertEqual(scope.select(paths + ["launcher/src/ui/home.rs"]), scope.FULL)
        self.assertEqual(scope.select(["soc/allwinner/h700/a", "soc/rockchip/rk3566/b"]), scope.FULL)

    def test_uncertain_and_sensitive_changes_are_full(self):
        self.assertEqual(scope.select([]), scope.FULL)
        for path in ["soc/allwinner/common/foo", "soc/rockchip/rk3326-unknown/x", "new/file",
                     "launcher/assets/tf1-apps-README.md", "launcher/src/new.rs", "launcher/src/ui/x.rs\ny",
                     "launcher/src/permissions.rs", "launcher/src/ota.rs", "launcher/src/storage_v2.rs",
                     "launcher/src/app/launcher.rs", "launcher/src/inbox.rs", "launcher/Cargo.lock",
                     "rootfs/init", "runtime/defs.bzl", ".github/workflows/build.yml", ".github/ci/build_scope.py"]:
            with self.subTest(path=path):
                self.assertEqual(scope.select(["launcher/src/ui/mod.rs", path]), scope.FULL)

    def test_standalone_and_forced_builds(self):
        for args in [("", "", False), ("a" * 40, "main", True), ("a" * 40, "other", False),
                     ("not-a-commit", "main", False)]:
            self.assertEqual(scope.plan(*args), scope.FULL)

    @patch.object(scope, "git")
    def test_existing_head_needs_no_ci_scripts(self, git):
        git.side_effect = [b"base\n", b"launcher/src/ui/scene.rs\0",
                           b"launcher/test_card.sh\0soc/rockchip/rk3326/BUILD.bazel\0devops/scripts/doc_links.py\0"]
        self.assertEqual(scope.plan("a" * 40, "main", False), ("ui", ["rk3326"]))

    @patch("builtins.print")
    @patch.object(scope, "git")
    def test_missing_or_ambiguous_history(self, git, _notice):
        git.side_effect = [subprocess.CalledProcessError(1, "git"), b"base1\nbase2\n"]
        for _ in range(2):
            self.assertEqual(scope.plan("a" * 40, "main", False), scope.FULL)

    @patch.object(scope, "git")
    def test_rename_and_old_head(self, git):
        head = "a" * 40
        git.side_effect = [b"base\n", b"launcher/src/ota.rs\0README.md\0"]
        self.assertEqual(scope.plan(head, "main", False), scope.FULL)
        git.assert_called_with("diff", "--name-only", "--no-renames", "-z", "base", head, "--")
        git.side_effect = [b"base\n", b"launcher/src/ui/scene.rs\0", b"devops/scripts/doc_links.py\0"]
        self.assertEqual(scope.plan(head, "main", False), scope.FULL)
