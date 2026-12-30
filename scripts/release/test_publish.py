import argparse
import json
import os
import threading
from email.parser import BytesParser
from http.server import BaseHTTPRequestHandler, HTTPServer
from unittest.mock import patch
from urllib.parse import parse_qs, urlsplit

from fixtures import ReleaseCase
from forge import Forge, providers
from manifest import canonical, channel, tag
from package import package
from pipeline import route, run
from promote import promote
from publish import fetch_nightly, publish


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def send(self, status, data):
        body = data if isinstance(data, bytes) else canonical(data)
        self.send_response(status)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def handle_api(self):
        url = urlsplit(self.path)
        provider, route, *parts = url.path.lstrip("/").split("/")
        db = self.server.state[provider]
        if self.headers.get("Authorization") != self.server.auth[provider]:
            return self.send(403, {})
        if self.command == "GET":
            return self.get(db, route, parts)
        body = self.rfile.read(int(self.headers.get("Content-Length", "0")))
        if self.command == "DELETE":
            return self.replace_asset(db, parts)
        if self.command == "PATCH":
            release = list(db.values())[int(parts[0]) - 1]
            release.update(json.loads(body))
            return self.send(200, release)
        if not parts:
            row = json.loads(body)
            if row["tag_name"] in db:
                return self.send(409, {})
            row.update(id=len(db)+1, assets=[])
            db[row["tag_name"]] = row
            return self.send(201, row)
        name = parse_qs(url.query)["name"][0]
        self.store(db, provider, route, parts, body, name)

    do_GET = do_POST = do_DELETE = do_PATCH = handle_api

    def get(self, db, route, parts):
        if parts[0] == "tags":
            return self.send(200, db[parts[1]]) if parts[1] in db else self.send(404, {})
        if route == "download":
            release = db[parts[0]]
            asset = next(a for a in release["assets"] if a["name"] == parts[1])
            return self.send(200, self.server.blobs[asset["id"]])
        if parts[0] != "assets" or self.headers.get("Accept") != "application/octet-stream":
            return self.send(400, {})
        self.send(200, self.server.blobs[int(parts[1])])

    def replace_asset(self, db, parts):
        item = int(parts[-1])
        for release in db.values():
            if any(a["id"] == item for a in release["assets"]):
                if not release["tag_name"].startswith("channel-"):
                    return self.send(403, {})
                release["assets"] = [a for a in release["assets"] if a["id"] != item]
                return self.send(200, {})
        self.send(404, {})

    def store(self, db, provider, route, parts, body, name):
        if provider == "gitea":
            mime = ("Content-Type: " + self.headers["Content-Type"] + "\r\n\r\n").encode()
            part, = BytesParser().parsebytes(mime + body).get_payload()
            if part.get_param("name", header="content-disposition") != "attachment":
                return self.send(400, {})
            body = part.get_payload(decode=True)
        elif route != "uploads" or self.headers["Content-Type"] != "application/octet-stream":
            return self.send(400, {})
        release = list(db.values())[int(parts[0]) - 1]
        if name in [a["name"] for a in release["assets"]]:
            return self.send(422, {})
        index = len(self.server.blobs) + 1
        self.server.blobs[index] = body
        asset = dict(id=index, size=len(body), name=name)
        release["assets"].append(asset)
        if provider in self.server.fail:
            self.server.fail.remove(provider)
            return self.send(503, {})
        self.send(201, asset)


class PublishTests(ReleaseCase):
    def setUp(self):
        super().setUp()
        server = self.enterContext(HTTPServer(("127.0.0.1", 0), Handler))
        self.server = server
        server.blobs, server.state = {}, {"gitea": {}, "github": {}}
        server.fail = set(server.state)
        server.auth = {name: os.urandom(12).hex() for name in server.state}
        thread = threading.Thread(target=server.serve_forever, args=(0.01,))
        thread.start()
        self.addCleanup(thread.join)
        self.addCleanup(server.shutdown)
        self.forges = []
        for name in server.state:
            url = f"http://127.0.0.1:{server.server_port}/{name}/"
            api = url + "releases"
            uploads = api if name == "gitea" else url + "uploads"
            self.forges.append(Forge(name, api, uploads, url+"download", server.auth[name]))

    def upload(self, doc, folder):
        return publish(folder, self.pins, doc["stream"], doc["sequence"] - 1, self.forges)

    def check_releases(self, folder, doc):
        for db in self.server.state.values():
            for name in [tag(doc), "channel-" + doc["stream"]]:
                row = db[name]
                self.assertTrue(row["prerelease"])
                self.assertEqual(row["assets"][-1]["name"], channel(doc["stream"]))
                self.assertEqual(len(row["assets"]), 14)
                for asset in row["assets"]:
                    self.assertEqual(self.server.blobs[asset["id"]], (folder / asset["name"]).read_bytes())

    def test_publish_retry_download_promote(self):
        self.upload(self.doc, self.out)
        self.assertFalse(self.server.fail)
        self.assertEqual(len(self.server.blobs), 56)
        self.check_releases(self.out, self.doc)
        self.upload(self.doc, self.out)
        self.assertEqual(len(self.server.blobs), 56)
        for forge in self.forges:
            source = self.root / forge.name
            self.assertEqual(fetch_nightly(forge, tag(self.doc), source, self.pins), self.doc)
        self.qualify()
        self.args.directory = source
        promoted = promote(self.args)
        self.upload(promoted, self.args.output)
        self.check_releases(self.args.output, promoted)

    def test_advancement_and_rollback_guard(self):
        self.upload(self.doc, self.out)
        self.args.current_sequence += 1
        self.args.output = self.root / "next"
        newer = package(self.args)
        self.upload(newer, self.args.output)
        self.check_releases(self.args.output, newer)
        with self.assertRaises(ValueError):
            self.upload(self.doc, self.out)
        self.check_releases(self.args.output, newer)

    def test_tampered_remote(self):
        self.upload(self.doc, self.out)
        first = self.server.state["gitea"][tag(self.doc)]["assets"][0]
        self.server.blobs[first["id"]] = b"x" * first["size"]
        with self.assertRaises(ValueError):
            fetch_nightly(self.forges[0], tag(self.doc), self.root / "bad", self.pins)
        with self.assertRaises(ValueError):
            self.upload(self.doc, self.out)

    def test_offline_dry_run(self):
        with patch.dict(os.environ, {}, clear=True):
            self.assertEqual(publish(self.out, self.pins, "nightly", 0, dry_run=True), tag(self.doc))
            (self.out / "SHA256SUMS").write_bytes(b"")
            with self.assertRaises(ValueError):
                publish(self.out, self.pins, "nightly", 0, dry_run=True)
        self.assertFalse(self.server.blobs)

    def pipeline_run(self, stream, nightly_tag="", fail=False):
        args = argparse.Namespace(stream=stream, nightly_tag=nightly_tag, commit_sha=self.doc["commit_sha"])
        route(stream, nightly_tag)
        scratch = self.root / ("failed" if fail else stream + "-job")
        scratch.mkdir()
        for key, value in [("release", self.pins), ("mac", self.mac_pins),
                           ("qualification", self.qa_pins)]:
            (self.root / (key + "-keys.json")).write_bytes(canonical(value))
        (self.root / "active-key-id").write_text("release")
        def get_secret(name):
            if name.startswith("CHECKLIST"):
                os.environ[name] = self.env_key
        with (patch("builtins.print"), patch("pipeline.secret", get_secret), patch("pipeline.primary", return_value=self.forges[0]),
              patch("publish.providers", return_value=self.forges), patch("pipeline.stage_linux"),
              patch("pipeline.import_native", side_effect=lambda src, dest: self.stage.rename(dest))):
            if fail:
                with patch("pipeline.publish", side_effect=ConnectionError), self.assertRaises(ConnectionError):
                    run(args, self.root, scratch)
            else:
                run(args, self.root, scratch)
        return scratch

    def test_pipeline_resume_and_testing(self):
        self.env_key = os.environ["CHECKLIST_RELEASE_SIGNING_KEY_B64"]
        self.pipeline_run("nightly", fail=True)
        pending = self.root / "pending-nightly"
        payload = (pending / channel("nightly")).read_bytes()
        scratch = self.pipeline_run("nightly")
        self.assertFalse(pending.exists())
        self.assertEqual(payload, (scratch / "published" / channel("nightly")).read_bytes())
        self.doc = json.loads(payload)
        self.qualify()
        directory = self.root / "qualified"
        directory.mkdir()
        for suffix in (".json", ".json.sig"):
            (self.root / ("qualified" + suffix)).rename(directory / (tag(self.doc) + suffix))
        job = self.pipeline_run("testing", tag(self.doc))
        doc = json.loads((job / "published" / channel("testing")).read_bytes())
        self.assertEqual(doc["artifacts"], self.doc["artifacts"])
        self.assertEqual(doc["sequence"], 1)
        self.check_releases(job / "published", doc)

    def test_bad_workflow_inputs(self):
        for stream, name in [("stable", ""), ("test", ""), ("nightly", "arbitrary"),
                             ("testing", ""), ("testing", "../nightly"), ("testing", "channel-nightly")]:
            with self.assertRaises(ValueError):
                route(stream, name)

    def test_https_endpoints(self):
        with patch.dict(os.environ, self.server.auth, clear=True):
            os.environ.update(GITEA_TOKEN=os.environ["gitea"], GITHUB_TOKEN=os.environ["github"])
            main, mirror = providers()
            self.assertEqual(main.api, "https://git.nalgrove.home.arpa/api/v1/repos/chris/checklist/releases")
            self.assertEqual(mirror.api, "https://api.github.com/repos/chrisbrine/checklist/releases")
            self.assertEqual(urlsplit(mirror.uploads).hostname, "uploads.github.com")

    def test_testing_refuses_older_nightly_even_with_newer_testing_number(self):
        self.qualify()
        self.args.current_sequence = 32
        older = promote(self.args)
        old_path = self.args.output
        self.args.output = self.root / "new-nightly"
        self.args.current_sequence = 6
        self.doc = package(self.args)
        self.args.directory = self.args.output
        self.args.receipt = self.root / "new-qualification.json"
        self.qualify()
        self.args.output = self.root / "new-testing"
        newer = promote(self.args)
        self.upload(newer, self.args.output)
        self.upload(newer, self.args.output)
        self.assertGreater(older["sequence"], newer["sequence"])
        with self.assertRaisesRegex(ValueError, "nightly source rollback"):
            self.upload(older, old_path)
        self.check_releases(self.args.output, newer)
        self.assertEqual(len(self.server.blobs), 56)

    def test_promotion_proof_is_bound_to_manifest(self):
        self.qualify()
        doc = promote(self.args)
        self.args.current_sequence += 1
        first = self.args.output
        self.args.output = self.root / "replacement"
        promote(self.args)
        for name in ("promotion.json", "promotion.json.sig"):
            (first / name).write_bytes((self.args.output / name).read_bytes())
        with self.assertRaisesRegex(ValueError, "wrong promotion proof"):
            self.upload(doc, first)
        self.assertFalse(self.server.blobs)
