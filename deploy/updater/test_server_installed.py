"""Signed, isolated channel updates with installed processes, a real store and HTTP probes."""
import hashlib
import json
import os
import shutil
import socket
import sqlite3
import subprocess
import sys
import unittest
from contextlib import closing
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

from channel_client import REPO, manifest
from bundles import SERVER, web_files, write_tar
from installed_fixture import Supervisor, build_server, closed, install_readers, sha
from server_adapter import ServerAdapter, fetch, read_pages, web_identity
from test_support import SignedCase


def port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


@unittest.skipUnless(sys.platform == "linux", "requires Linux /proc and ELF")
class Installed(SignedCase):
    def bind_services(self):
        self.enterContext(patch.dict(os.environ, CREDENTIALS_DIRECTORY=""))
        self.host(manifest.LINUX)
        self.prior = self.layout.previous()
        self.slot = self.root / "slots" / self.doc["commit_sha"]
        self.slot.mkdir(parents=True)
        self.fixture = Path(__file__).with_name("installed_fixture.py")
        self.package()
        self.prepare_slot()
        self.install()

    def package(self):
        build = self.root / "build"
        build.mkdir()
        self.web_stage = self.stage / "web-bundle/any"
        decoder = self.web_stage / "checklist_web_core.js"
        decoder.write_text("""
export function initSync({module}) { new WebAssembly.Module(module); }
export function ticket(value) {
    const {id, title} = JSON.parse(value).data;
    if (!id || !title) throw Error("missing fields");
}
""")
        self.refresh(self.web_stage, decoder)
        shutil.copytree(self.web_stage, self.prior / "web-bundle")
        old = self.prior / "web-bundle/index.html"
        old.write_bytes(b"prior")
        self.refresh(old.parent, old)
        for name in SERVER:
            shutil.copy(sys.executable, self.prior / name)
            if name != "checklist-server":
                shutil.copy(sys.executable, build / name)
        build_server(build)
        self.pack("synthetic")
        standalone = self.out / "web-bundle-any.tar.gz"
        standalone.rename(self.out / "synthetic-web.tar.gz")
        with standalone.open("xb") as output:
            write_tar(output, web_files(self.web_stage), set())
        self.doc["artifacts"]["web-bundle"]["any"] = manifest.describe(standalone)
        self.publish()

    def refresh(self, web, asset):
        inventory = web / "asset-manifest.json"
        data = json.loads(inventory.read_bytes())
        row = next(row for row in data["files"] if row["path"] == asset.name)
        row.update(bytes=asset.stat().st_size, sha256=sha(asset))
        inventory.write_text(json.dumps(data))

    def pack(self, previous):
        archive = self.out / "server-bundle-linux-amd64.tar.gz"
        archive.rename(self.out / (previous + ".tar.gz"))
        files = {name: self.root / "build" / name for name in SERVER}
        files.update({"web-bundle/" + name: path for name, path in web_files(self.web_stage).items()})
        with archive.open("xb") as output:
            write_tar(output, files, set(SERVER))
        self.doc["artifacts"]["server-bundle"][manifest.LINUX] = manifest.describe(archive)

    def prepare_slot(self):
        (self.prior / "slot").mkdir()
        store = self.prior / "slot/store"
        with closing(sqlite3.connect(store)) as db:
            db.executescript("CREATE TABLE slots(name TEXT); INSERT INTO slots VALUES('blue');")
        self.backup = self.root / "protected-backup"
        shutil.copy(store, self.backup)
        shutil.copy(self.backup, self.slot / "store")
        forward = sha(self.root / "build/checklist-server")
        proof = dict(forward=forward, prior=sha(self.prior / "checklist-server"), slot="blue",
                     commit=self.doc["commit_sha"], backup=str(self.backup), backup_sha256=sha(self.backup))
        (self.slot / "qualification.json").write_text(json.dumps(proof))
        ledger = hashlib.sha256(b"70269:abcd:true\n").hexdigest()
        plan = dict(before_sha="0" * 64, target_sha=ledger, upcoming_rows=["70269:abcd:true"])
        (self.slot / "migration-plan.json").write_text(json.dumps(plan))
        (self.slot / "server.toml").write_text("CREATE TABLE IF NOT EXISTS ledger(version); INSERT INTO ledger VALUES(70269);")
        install_readers(self.root, self.web_stage, self.slot)
        names = json.loads((REPO / "apps/macos/Tests/Shared/page-names.json").read_bytes())
        suites = {r["suite"] for page in names["pages"].values() for r in page["reads"]}
        plan = self.slot / "page-probes.json"
        probe = json.loads(plan.read_bytes())[0]
        plan.write_text(json.dumps([dict(probe, suite=name) for name in sorted(suites)]))

    def install(self):
        shutil.copy(self.fixture, self.root / "deploy_migrate.py")
        mac = SimpleNamespace(KEPT="mac-apps", in_use=lambda _: ({"fingerprint": "installed"}, None),
                              readable=lambda _: None)
        self.enterContext(patch.dict(sys.modules, mac_app=mac, page_check=SimpleNamespace(closed=closed)))
        (self.root / "manage.sh").write_text('test "$1" = check-backup && test -s "$(dirname "$0")/protected-backup"')
        ports = {}
        for name in ("checklist-server", "checklist-web-gateway", "probe"):
            while (number := port()) in ports.values():
                continue
            ports[name] = number
        units = {name: name + ".service" for name in SERVER}
        self.web = f"http://127.0.0.1:{ports['checklist-web-gateway']}"
        self.config.pop("hook")
        self.config["server"] = dict(
            units=units, ingress="admission.service", deploy=str(self.root), state=str(self.root),
            probe_unit="probe@.service", probe_url=f"http://127.0.0.1:{ports['probe']}",
            slots=str(self.slot.parent), migration_prefix=[sys.executable, "-IB", str(self.fixture)],
            ready_url=f"http://127.0.0.1:{ports['checklist-server']}/readyz", web_url=self.web)
        self.supervisor = Supervisor(self.layout.root, ports)
        self.addCleanup(self.supervisor.close)
        self.enterContext(patch.object(ServerAdapter, "control", self.supervisor.control))
        self.supervisor.start(units.values())
        self.confirm(self.prior)

    def confirm(self, active):
        self.assertTrue(self.supervisor.open)
        ServerAdapter(self.config, None).health(active)
        self.assertEqual(fetch(self.web + "/index.html"), (active / "web-bundle/index.html").read_bytes())

    def test_installed_switch_and_refusals(self):
        proof = self.backup.read_bytes()
        self.backup.write_bytes(b"damaged")
        with self.assertRaisesRegex(ValueError, "backup readback"):
            self.tick()
        self.backup.write_bytes(proof)
        pages = self.slot / "answer.json"
        pages.write_text('{"id":"one"}')
        with self.assertRaisesRegex(ValueError, "incompatible page"):
            self.tick()
        pages.write_text('{"id":"one","title":"Corrected"}')
        migrate = self.slot / "server.toml"
        script = migrate.read_text()
        migrate.write_text("INVALID MIGRATION")
        with self.assertRaises(subprocess.CalledProcessError):
            self.tick()
        migrate.write_text(script)
        self.unchanged()
        self.confirm(self.prior)
        self.assertEqual(self.tick()["status"], "updated")
        self.assertEqual(self.floor(), 6)
        self.confirm(self.layout.previous())
        self.assertEqual(fetch(self.web + "/index.html"), b"index.html")

    def test_signed_pair_mismatch_before_service_changes(self):
        with (self.root / "build/checklist-transfer-edge").open("ab") as edge:
            edge.write(b"different executable")
        self.pack("coherent")
        self.publish()
        self.supervisor.actions.clear()
        with self.assertRaisesRegex(ValueError, "transfer edge digest"):
            self.tick()
        self.assertFalse(self.supervisor.actions)
        self.unchanged()
        self.confirm(self.prior)

    def test_installed_reader_requires_positive_full_identity(self):
        installed = web_identity(self.prior / "web-bundle")
        candidate = web_identity(self.web_stage)
        self.assertNotEqual(installed, candidate)

        def altered(*args):
            pages = read_pages(*args)
            web = pages["apps"]["web"]
            self.assertEqual(web.pop("release"), installed)
            self.assertEqual(pages["apps"]["candidate"]["release"], candidate)
            web.update(evidence)
            return pages

        for evidence in ({}, {"release": "not checked: unreadable"}, {"release": candidate},
                         {"release": installed[:12]}, {"release": installed, "read": 0}):
            with self.subTest(evidence=evidence), patch("server_adapter.read_pages", altered):
                with self.assertRaisesRegex(ValueError, "web identity|missing reader"):
                    self.tick()
                self.unchanged()
                self.confirm(self.prior)
        self.assertEqual(self.tick()["status"], "updated")
        self.confirm(self.layout.previous())

    def test_probe_cannot_read_from_prior_server(self):
        settings = self.config["server"]
        settings["probe_url"] = settings["ready_url"].removesuffix("/readyz")
        with self.assertRaisesRegex(ValueError, "does not belong to candidate"):
            self.tick()
        self.unchanged()
        self.confirm(self.prior)

    def test_unreadable_installed_decoder_stops_preparation(self):
        (self.prior / "web-bundle/checklist_web_core.js").write_bytes(b"damaged")
        self.supervisor.actions.clear()
        with self.assertRaisesRegex(ValueError, "web inventory"):
            self.tick()
        self.assertFalse(self.supervisor.actions)
        self.unchanged()

    def test_rollback_when_gateway_serves_wrong_inventory(self):
        (self.slot / "stale-web").touch()
        with self.assertRaisesRegex(ValueError, "served web bundle"):
            self.tick()
        self.unchanged()
        self.confirm(self.prior)
        self.assertEqual(fetch(self.web + "/index.html"), b"prior")
        self.assertEqual(sha(self.prior / "slot/store"), sha(self.backup))
