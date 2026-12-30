"""Offline signed releases over loopback, with no installed service access."""
import json
import os
import sys
import tempfile
import threading
import unittest
from datetime import timedelta
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from unittest.mock import patch

from channel_client import Feed, manifest
from fixtures import ReleaseCase
from host import run
from signatures import canonical, sign_document
from storage import Layout, save
from update import poll


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        self.server.requests.append((self.path, self.headers.get("Authorization")))
        body = self.server.files.get(self.path)
        if body is None:
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


# Run real hook child processes for gate order, failure and recovery tests.
HOOK = """
import pathlib,sys
root = pathlib.Path(__file__).parent
action = sys.argv[1]
with (root / 'log').open('a') as log:
    print(action, file=log)
if (root / 'fail').is_file() and action in (root / 'fail').read_text().split():
    sys.exit(75 if action == 'fence' else 1)
if action == 'schema':
    print((root / 'schema').read_text())
"""


class SignedCase(ReleaseCase):
    def setUp(self):
        super().setUp()
        self.http = HTTPServer(("127.0.0.1", 0), Handler)
        self.http.files = {}
        self.http.requests = []
        self.addCleanup(self.http.server_close)
        thread = threading.Thread(target=self.http.serve_forever, args=(0.01,))
        thread.start()
        self.addCleanup(thread.join)
        self.addCleanup(self.http.shutdown)
        self.feeds = [Feed(provider, f"http://127.0.0.1:{self.http.server_port}/{provider['id']}")
                      for provider in manifest.PROVIDERS]
        self.files = self.http.files
        self.hook = self.root / "gate.py"
        self.hook.write_text(HOOK)
        self.fail = self.root / "fail"
        self.log = self.root / "log"
        self.schema = self.root / "schema"
        self.schema.write_text("070270")
        self.host(manifest.STATIC)
        self.publish()
        self.bind_services()

    def bind_services(self):
        self.commands = []
        self.enterContext(patch("host.run", self.command))
        self.sockets = self.enterContext(patch("sockets_ready.wait_ready"))

    def command(self, args, **kwargs):
        self.commands.append([str(arg) for arg in args])
        if args[0] == sys.executable and args[1] == str(self.hook):
            return run(args, **kwargs)
        return b""

    def host(self, target):
        root = Path(tempfile.mkdtemp(dir=os.environ["TMPDIR"]))
        trash = root / "Trash"
        trash.mkdir()
        self.config = dict(target=target, root=str(root), trash=str(trash), pins=str(self.args.pins),
                           stream="nightly", hook=[sys.executable, str(self.hook)],
                           sockets=[str(root / "mcp.sock")], stack=str(self.root))
        self.layout = Layout(self.config)
        floors = {s: dict(sequence=0, version=f"0.0.0-{s}.00000000.0") for s in manifest.STREAMS}
        save(self.layout.state, dict(target=target, floors=floors))
        if self.layout.flat:
            suffix = ".exe" if target == manifest.WINDOWS else ""
            for name in ("checklist", "checklist-relay"):
                (root / (name + suffix)).write_bytes(b"previous")
        else:
            (root / "release-old").mkdir()
            (root / "current").symlink_to("release-old")
            (root / "current/checklist").write_bytes(b"previous")

    def publish(self, stream="nightly", seq=6, provider="gitea", days=15, age=0, base="0.1.0"):
        instant = self.time - timedelta(days=age)
        doc = dict(self.doc, stream=stream, sequence=seq,
                   published_at=instant.strftime(manifest.TIME_FORMAT),
                   expires_at=(instant + timedelta(days=days)).strftime(manifest.TIME_FORMAT),
                   version=f"{base}-{stream}.{instant:%Y%m%d}.{seq}")
        self.channel = f"/{provider}/channel-{stream}/channel-{stream}.json"
        self.assets = f"/{provider}/{manifest.tag(doc)}/"
        self.files[self.channel] = canonical(doc)
        self.files[self.channel + ".sig"] = sign_document(doc, self.pem)
        for row in manifest.records(doc):
            name = row["filename"]
            self.files[self.assets + name] = (self.out / name).read_bytes()
        self.files[self.assets + "SHA256SUMS"] = manifest.sums(doc)
        return doc

    def tick(self):
        return poll(self.config, self.feeds)

    def state(self):
        return json.loads(self.layout.state.read_bytes())

    def floor(self, stream="nightly"):
        return self.state()["floors"][stream]["sequence"]

    def unchanged(self):
        self.assertEqual(self.floor(), 0)
        self.assertNotIn("pending", self.state())
        self.assertFalse(list(self.layout.root.glob(".work-*")))
        if self.layout.flat:
            for name in self.layout.root.glob("checklist*"):
                self.assertEqual(name.read_bytes(), b"previous")
        else:
            self.assertEqual(self.layout.previous().name, "release-old")
