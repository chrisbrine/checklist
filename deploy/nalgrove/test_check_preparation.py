from collections import namedtuple
from pathlib import Path
import runpy
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, patch


PREPARATION = runpy.run_path(str(Path(__file__).with_name("check-preparation.py")))
Mount = namedtuple("Mount", "device root target options kind source")


class RelayPreparationTests(unittest.TestCase):
    compose = (
        "services:\n  garage-tls:\n"
        f"    image: caddy:2.11.9-alpine@sha256:{'a' * 64}\n"
        "    profiles: [objects]\n    networks: [data]\n"
        "  server:\n    ports: [8443:8443]\n"
        "networks:\n  data: {internal: true}\n"
    )

    def test_accepts_private_relay_and_existing_server_publication(self):
        self.assertEqual(PREPARATION["check_relay_compose"](self.compose), 1)

    def test_refuses_relay_outside_its_profile_and_network(self):
        replacements = (
            ("profiles: [objects]", "profiles: [application]", "objects profile"),
            ("networks: [data]", "networks: [data, api]", "internal data network"),
            ("internal: true", "internal: false", "internal data network"),
            ("networks: [data]", "networks: [data]\n    ports: [9443:9443]", "host publication"),
            ("networks: [data]", "networks: [data]\n    network_mode: host", "host publication"),
            (f"@sha256:{'a' * 64}", "", "unpinned stock Caddy"),
        )
        for old, new, message in replacements:
            with self.subTest(new=new), self.assertRaisesRegex(AssertionError, message):
                PREPARATION["check_relay_compose"](self.compose.replace(old, new))


class BackupViewPreparationTests(unittest.TestCase):
    def test_supplies_source_for_every_mount(self):
        guard = {
            "Mount": Mock(side_effect=Mount),
            "coordinates": Mock(return_value=("0:47", "/backups/checklist")),
            "views": Mock(return_value=[
                "/pool/backups/checklist", "/alias/checklist", "/renamed", "/child",
            ]),
            "empty_mask": Mock(return_value=False),
        }
        with patch("runpy.run_path", return_value=guard):
            self.assertEqual(PREPARATION["check_backup_views"](Path("/fixture-stack")), 3)
        mounts = [Mount(*call.args, **call.kwargs) for call in guard["Mount"].call_args_list]
        self.assertEqual([mount.target for mount in mounts], [
            "/mnt/pool", "/pool", "/alias", "/renamed", "/child", "/sibling", "/other-filesystem",
        ])
        self.assertTrue(all(mount.source == mounts[0].source for mount in mounts[:-1]))
        self.assertTrue(mounts[0].source)
        self.assertTrue(mounts[-1].source)
        self.assertNotEqual(mounts[-1].source, mounts[0].source)


class WebClosePreparationTests(unittest.TestCase):
    functions = r"""
    set -euo pipefail
    rollback() {
        local web_seen=0
        while read -r kind setting; do
            [[ "$kind" == web ]] || continue
            [[ "$web_seen" == 0 && "$setting" =~ ^(enabled|disabled)$ ]] ||
                die 'bad web selection'
            web_seen=1
        done < "$state/ingress.conf"
        web_close
        stop_services postgres garage
        stop_services server recovery garage-tls
        stop_edge
    }
    """

    def test_web_fence_passes_disabled_enabled_and_legacy_inventory(self):
        with TemporaryDirectory() as scope:
            self.assertEqual(PREPARATION["check_web_close"](self.functions, Path(scope) / "web"), 7)

    def test_refuses_fence_that_stops_writers_before_closing_web(self):
        reordered = self.functions.replace(
            "        web_close\n        stop_services postgres garage",
            "        stop_services postgres garage\n        web_close",
        )
        with TemporaryDirectory() as scope, self.assertRaises(AssertionError):
            PREPARATION["check_web_close"](reordered, Path(scope) / "web")

    def test_refuses_fence_that_ignores_web_close_failure(self):
        ignores_failure = self.functions.replace("        web_close\n", "        (web_close) || :\n")
        with TemporaryDirectory() as scope, self.assertRaises(AssertionError):
            PREPARATION["check_web_close"](ignores_failure, Path(scope) / "web")
