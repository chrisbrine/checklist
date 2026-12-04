import subprocess
import sys
import unittest
from pathlib import Path


HERE = Path(__file__).resolve().parent
PREP_PATH = HERE / "fixtures/render-prep.caddy"
PREP = PREP_PATH.read_text()
LOGGERS = ("http.log.access", "http.handlers.reverse_proxy", "http.log.error", "http.log.trace")


def render(*args):
    return subprocess.check_output(
        [sys.executable, str(HERE / "render-api-site.py"), *args], text=True, stdin=subprocess.DEVNULL,
    )


class RenderSiteTests(unittest.TestCase):
    def test_both_profiles_emit_only_the_closed_sites(self):
        for profile in ("application", "recovery"):
            with self.subTest(profile=profile):
                result = render("--profile", profile, str(PREP_PATH))
                options, sites = result.split("\n}\n\n", 1)
                self.assertEqual(sites, PREP)
                self.assertIn("exclude " + " ".join(LOGGERS), options)
                self.assertEqual(sites.count("output discard"), 2)
                self.assertNotIn("reverse_proxy", sites)

    def test_fleet_import_preserves_sites_and_exposes_log_exclusions(self):
        self.assertEqual(render("--site-only", str(PREP_PATH)), PREP)
        self.assertEqual(render("--log-exclude"), "exclude " + " ".join(LOGGERS) + "\n")
