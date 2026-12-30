"""Signed, isolated channel updates with installed processes, a real store and HTTP probes."""
import hashlib
import json
import shutil
import socket
import sqlite3
import subprocess
import sys
import tarfile
import unittest
from contextlib import closing
from pathlib import Path
from unittest.mock import patch

from channel_client import manifest
from bundles import SERVER, web_files
from installed_fixture import Supervisor, sha
from server_adapter import ServerAdapter, fetch
from test_support import SignedCase


def port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


@unittest.skipUnless(sys.platform == "linux", "requires Linux /proc and ELF")
class Installed(SignedCase):
    def bind_services(self):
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
        web = self.stage / "web-bundle/any"
        shutil.copytree(web, self.prior / "web-bundle")
        old = self.prior / "web-bundle/index.html"
        old.write_bytes(b"prior")
        inventory = self.prior / "web-bundle/asset-manifest.json"
        data = json.loads(inventory.read_bytes())
        next(row for row in data["files"] if row["path"] == old.name).update(bytes=5, sha256=sha(old))
        inventory.write_text(json.dumps(data))
        archive = self.out / "server-bundle-linux-amd64.tar.gz"
        archive.rename(self.out / "synthetic.tar.gz")
        with tarfile.open(archive, "w:gz", compresslevel=1) as output:
            for name in SERVER:
                shutil.copy(sys.executable, build / name)
                shutil.copy(sys.executable, self.prior / name)
                output.add(build / name, arcname=name)
            for name, path in web_files(web).items():
                output.add(path, arcname="web-bundle/" + name)
        self.doc["artifacts"]["server-bundle"][manifest.LINUX] = manifest.describe(archive)
        self.publish()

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
        (self.slot / "server.toml").write_text("CREATE TABLE ledger(version); INSERT INTO ledger VALUES(70269);")
        (self.root / "answer.json").write_text('{"id":"one","title":"A ticket"}')

    def install(self):
        for script in ("deploy_runner.py", "deploy_migrate.py"):
            shutil.copy(self.fixture, self.root / script)
        (self.root / "manage.sh").write_text('test "$1" = check-backup && test -s "$(dirname "$0")/protected-backup"')
        ports = {"checklist-server": port(), "checklist-web-gateway": port()}
        units = {name: name + ".service" for name in SERVER}
        self.web = f"http://127.0.0.1:{ports['checklist-web-gateway']}"
        while ports["checklist-web-gateway"] == ports["checklist-server"]:
            ports["checklist-web-gateway"] = port()
        self.config.pop("hook")
        self.config["server"] = dict(
            units=units, ingress="admission.service", deploy=str(self.root), state=str(self.root),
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
        pages = self.root / "answer.json"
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

    def test_rollback_when_gateway_serves_wrong_inventory(self):
        (self.slot / "stale-web").touch()
        with self.assertRaisesRegex(ValueError, "served web bundle"):
            self.tick()
        self.unchanged()
        self.confirm(self.prior)
        self.assertEqual(fetch(self.web + "/index.html"), b"prior")
        self.assertEqual(sha(self.prior / "slot/store"), sha(self.backup))
