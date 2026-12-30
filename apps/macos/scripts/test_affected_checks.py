import unittest

from affected_checks import affected_tests


class AffectedTests(unittest.TestCase):
    def test_all_release_inputs_select_native_and_shared_checks(self):
        for path in ("apps/desktop/src/window.rs", "apps/web/main.js", "apps/macos/Bridge/Menu.swift",
                     "apps/macos/Tests/Shared/page-answers.json", "apps/macos/Package.swift",
                     "server/Cargo.lock", "scripts/release/test_vectors.json", "Resources/AppIcon.icns"):
            with self.subTest(path=path):
                self.assertEqual(affected_tests([path]), ["desktop", "bridge", "packaging"])

    def test_unrelated_and_invalid_paths(self):
        self.assertEqual(affected_tests(["docs/server/ui.md", "apps/web-old/main.js"]), [])
        for path in ("../apps/web", "/apps/macos"):
            with self.assertRaises(ValueError):
                affected_tests([path])
