import subprocess
import unittest
from unittest.mock import patch

import check_deploy as checks


class DeployTests(unittest.TestCase):
    def setUp(self):
        self.run_suite = self.enterContext(patch.object(checks.subprocess, "run"))
        self.web = self.enterContext(patch.object(checks, "verify_desktop"))
        self.sources = self.enterContext(patch.object(checks, "sources", return_value={"app": "digest"}))

    def test_matching_inputs_still_run_every_check(self):
        checks.check()
        checks.check()
        self.assertEqual(self.run_suite.call_count, 2)
        self.assertEqual(self.web.call_count, 2)
        self.assertIn("test_*.py", self.run_suite.call_args.args[0])
        self.assertTrue(self.run_suite.call_args.kwargs["check"])

    def test_package_changes_block_the_stage(self):
        self.sources.side_effect = [{"app": "old"}, {"app": "new"}]
        with self.assertRaisesRegex(ValueError, "inputs changed"):
            checks.check()

    def test_missing_and_symlink_inputs_are_refused(self):
        for flag, value in (("is_file", False), ("is_symlink", True)):
            with patch.object(checks.Path, flag, return_value=value), self.assertRaises(ValueError):
                checks.check()
        self.run_suite.assert_not_called()

    def test_wrong_bundle_stops_before_tests(self):
        self.web.side_effect = ValueError("digest")
        with self.assertRaisesRegex(ValueError, "digest"):
            checks.check()
        self.run_suite.assert_not_called()

    def test_suite_failure_propagates(self):
        self.run_suite.side_effect = subprocess.CalledProcessError(1, "checks")
        with self.assertRaises(subprocess.CalledProcessError):
            checks.check()
