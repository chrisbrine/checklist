import itertools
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
        for profile in ("application", "recovery"):
            with self.subTest(profile=profile):
                self.assertEqual(render("--profile", profile, "--site-only", str(PREP_PATH)), PREP)
        self.assertEqual(render("--log-exclude"), "exclude " + " ".join(LOGGERS) + "\n")

    def test_both_profiles_and_output_modes_refuse_noncanonical_routing(self):
        variants = {
            "upstream": PREP.replace("respond @waiting 503", "reverse_proxy 127.0.0.1:9"),
            "extra handler": PREP.replace("respond @waiting 503", "respond @waiting 200"),
            "import": PREP + "\nimport extra-site.caddy\n",
            "matcher": PREP.replace("method GET", "method POST"),
            "extra site": PREP + "\nexample.invalid {\n\trespond 200\n}\n",
        }
        for (variant, body), profile, mode in itertools.product(
            variants.items(), ("application", "recovery"), ((), ("--site-only",))
        ):
            with self.subTest(variant=variant, profile=profile, site_only=bool(mode)):
                result = subprocess.run(
                    [sys.executable, str(HERE / "render-api-site.py"),
                     "--profile", profile, *mode, "/dev/stdin"],
                    input=body, capture_output=True, text=True, check=False,
                )
                self.assertEqual(result.returncode, 1)
                self.assertEqual(result.stdout, "")
