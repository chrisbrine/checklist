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
                self.assertEqual(sites, PREP + "\n" + render("--web-only", str(PREP_PATH)))
                self.assertIn("exclude " + " ".join(LOGGERS), options)
                self.assertEqual(sites.count("output discard"), 4)
                self.assertNotIn("reverse_proxy", sites)

    def test_fleet_import_preserves_sites_and_exposes_log_exclusions(self):
        for profile in ("application", "recovery"):
            with self.subTest(profile=profile):
                self.assertEqual(render("--profile", profile, "--site-only", str(PREP_PATH)), PREP)
        self.assertEqual(render("--log-exclude"), "exclude " + " ".join(LOGGERS) + "\n")

    def test_web_site_is_separate_and_closed_for_both_schemes(self):
        site = render("--web-only", str(PREP_PATH))
        http, https = site.split("\n\n")
        self.assertEqual(http.splitlines()[0], "http://checklist-web.{$DOMAIN} {")
        self.assertEqual(https.splitlines()[0], "checklist-web.{$DOMAIN} {")
        self.assertIn("\trespond 404\n", http)
        self.assertIn("\ttls internal\n", https)
        self.assertIn("\theader X-Checklist-Maintenance closed-v1\n", https)
        self.assertIn("@outside not remote_ip 192.168.86.0/24 100.64.0.0/10", https)
        self.assertIn("respond @outside 403\n\t\trespond 404", https)
        self.assertEqual(site.count("output discard"), 2)
        for directive in ("reverse_proxy", "forward_auth", "redir", "file_server"):
            with self.subTest(directive=directive):
                self.assertNotIn(directive, site)

    def test_both_profiles_and_output_modes_refuse_noncanonical_routing(self):
        variants = {
            "old comment": PREP.replace("8A-prep", "Checklist"),
            "extra whitespace": PREP + "\n",
            "alternate line ends": PREP.replace("\n", "\r\n"),
            "upstream": PREP.replace("respond @waiting 503", "reverse_proxy 127.0.0.1:9"),
            "extra handler": PREP.replace("respond @waiting 503", "respond @waiting 200"),
            "import": PREP + "\nimport extra-site.caddy\n",
            "matcher": PREP.replace("method GET", "method POST"),
            "extra site": PREP + "\nexample.invalid {\n\trespond 200\n}\n",
        }
        for (variant, body), profile, mode in itertools.product(
            variants.items(), ("application", "recovery"), ((), ("--site-only",), ("--web-only",))
        ):
            with self.subTest(variant=variant, profile=profile, site_only=bool(mode)):
                result = subprocess.run(
                    [sys.executable, str(HERE / "render-api-site.py"),
                     "--profile", profile, *mode, "/dev/stdin"],
                    input=body, capture_output=True, text=True, check=False,
                )
                self.assertEqual(result.returncode, 1)
                self.assertEqual(result.stdout, "")
