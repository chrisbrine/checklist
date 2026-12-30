import copy
import json
import os
import subprocess
import sys
import tarfile
import zipfile
from pathlib import Path

from bundles import MAC_BINARY
from fixtures import ReleaseCase, keypair
from manifest import (DARWIN, LIFETIME, STATIC, canonical, channel, records, sign, timestamp, validate,
                      verify, verify_directory)
from package import package
from promote import promote
from signatures import decode, sign_document


class ReleaseTests(ReleaseCase):
    def test_wire_vectors(self):
        vectors = decode(Path(__file__).with_name("test_vectors.json").read_bytes())
        for item in vectors["cases"]:
            doc = verify(item["payload"].encode(), item["detached"].encode(), vectors["pins"],
                         item["stream"], 0, timestamp(vectors["at"]))
            self.assertEqual(doc["sequence"], item["sequence"])
            self.assertEqual(canonical(doc).decode(), item["payload"])

    def test_rotation(self):
        key, other = keypair("next")
        pins = self.pins | other
        self.assertEqual(verify_directory(self.out, pins, "nightly", 5), self.doc)
        newer = dict(self.doc, signing_key_id="next")
        self.assertEqual(verify(canonical(newer), sign(newer, key), pins, "nightly", 5), newer)
        for wrong in (other, {"release": other["next"]}, {}):
            with self.assertRaises(ValueError):
                verify_directory(self.out, wrong, "nightly", 0)

    def test_unsupported_and_replay(self):
        for stream in ("stable", "edge", "", "Nightly", "testing"):
            with self.subTest(stream=stream), self.assertRaises(ValueError):
                verify(canonical(self.doc), sign(self.doc, self.pem), self.pins, stream, 0)
        for current in (6, 7, -1, True):
            with self.assertRaises(ValueError):
                verify_directory(self.out, self.pins, "nightly", current)

    def test_closed_schema_including_signed_invalid_data(self):
        for name, value in [
            ("stream", "stable"), ("stream", "alpha"), ("version", "1.2.3"),
            ("version", "0.1.0-testing.20261229.6"), ("sequence", 0), ("sequence", True),
            ("published_at", "2026-12-29"), ("expires_at", self.doc["published_at"]),
            ("commit_sha", "F" * 40), ("schema_version", True), ("min_server_schema_migration", "1"),
            ("unknown", 5), ("providers", self.doc["providers"][::-1]), ("artifacts", {})]:
            doc = dict(self.doc, **{name: value})
            with self.subTest(field=name), self.assertRaises(ValueError):
                sign(doc, self.pem)
            with self.assertRaises(ValueError):
                verify(canonical(doc), sign_document(doc, self.pem), self.pins, "nightly", 0)

    def test_bad_artifact_fields(self):
        for change in [dict(extra=1), dict(filename="../cli"), dict(size_bytes=False),
                       dict(sha256="a"*63)]:
            doc = copy.deepcopy(self.doc)
            next(records(doc)).update(change)
            with self.assertRaises(ValueError):
                validate(doc, "nightly", 0)

    def test_expiry_and_future(self):
        for at in (self.time + LIFETIME, self.time - LIFETIME):
            with self.assertRaises(ValueError):
                verify_directory(self.out, self.pins, "nightly", 0, at)

    def test_noncanonical_or_tampered(self):
        payload = canonical(self.doc)
        signature = sign(self.doc, self.pem)
        for bad in (payload[:-1], payload + b" ", b'{"sequence":6,' + payload[1:],
                    canonical(dict(self.doc, commit_sha="b"*40)), json.dumps(self.doc).encode()):
            with self.assertRaises(ValueError):
                verify(bad, signature, self.pins, "nightly", 0)
        for edit in [dict(signature="0"*128), dict(fingerprint="f"*64), dict(key_id="other"),
                     dict(ignored=True)]:
            with self.assertRaises(ValueError):
                verify(payload, canonical(dict(decode(signature), **edit)), self.pins, "nightly", 0)

    def test_all_assets_and_sums(self):
        for name in [r["filename"] for r in records(self.doc)] + ["SHA256SUMS"]:
            path = self.out / name
            original = path.read_bytes()
            for bad in [original[:-1], bytes([original[0] ^ 1]) + original[1:]]:
                path.write_bytes(bad)
                with self.assertRaises(ValueError):
                    verify_directory(self.out, self.pins, "nightly", 0)
            path.write_bytes(original)

    def test_reproducible_and_modes(self):
        for path in self.stage.rglob("*"):
            if path.is_file():
                os.utime(path, (1234567890, 1234567890))
                path.chmod(0o700)
        self.args.output = self.root / "again"
        self.assertEqual(package(self.args), self.doc)
        self.assertEqual(len(list(self.out.iterdir())), 14)
        for file in self.out.iterdir():
            self.assertEqual(file.read_bytes(), (self.args.output / file.name).read_bytes())
        with tarfile.open(self.out / "server-bundle-linux-amd64.tar.gz") as archive:
            self.assertIn("web-bundle/manifest.json", archive.getnames())
            self.assertEqual(archive.getnames(), sorted(archive.getnames()))
            for entry in archive:
                self.assertEqual((entry.mtime, entry.uid, entry.gid), (0, 0, 0))
                self.assertEqual(entry.mode, 0o644 if "/" in entry.name else 0o755)
        with zipfile.ZipFile(self.out / "desktop-windows-amd64.zip") as archive:
            self.assertEqual(archive.namelist(), ["checklist-desktop.exe"])
            self.assertEqual(archive.infolist()[0].date_time[:3], (1980, 1, 1))

    def test_bad_staging(self):
        for i, path in enumerate([self.stage / "desktop" / DARWIN / MAC_BINARY,
                                  self.stage / "web-bundle/any/main.js",
                                  self.stage / "cli" / STATIC / "checklist"]):
            data = path.read_bytes()
            path.write_bytes(b"garbage")
            self.args.output = self.root / str(i)
            with self.assertRaises(ValueError):
                package(self.args)
            path.write_bytes(data)

    def test_symlink_refused(self):
        (self.stage / "cli" / STATIC / "invalid").symlink_to(self.args.pins)
        self.args.output = self.root / "again"
        with self.assertRaises(ValueError):
            package(self.args)

    def test_promotion(self):
        self.qualify()
        testing = promote(self.args)
        self.assertEqual(testing["sequence"], 32)
        self.assertEqual(testing["artifacts"], self.doc["artifacts"])
        self.assertEqual(testing["commit_sha"], self.doc["commit_sha"])
        self.assertEqual(verify_directory(self.args.output, self.pins, "testing", 31), testing)
        with self.assertRaises(ValueError):
            validate(testing, "nightly", 0)

    def test_wrong_qualification(self):
        self.qualify()
        self.args.qualification_pins = self.args.mac_pins
        with self.assertRaises(ValueError):
            promote(self.args)
        self.args.qualification_pins = self.root / "qa-pins"
        self.args.receipt = self.stage / "mac.json"
        with self.assertRaises(ValueError):
            promote(self.args)

    def test_bad_source(self):
        self.qualify()
        self.args.nightly_tag = "stable"
        with self.assertRaises(ValueError):
            promote(self.args)
        self.args.nightly_tag = "nightly-" + self.doc["version"]
        (self.out / (channel("nightly") + ".sig")).write_bytes(b"{}\n")
        with self.assertRaises(ValueError):
            promote(self.args)

    def test_qualified_different_nightly_is_refused(self):
        self.doc = dict(self.doc, commit_sha="b"*40)
        self.qualify()
        with self.assertRaisesRegex(ValueError, "receipt does not cover"):
            promote(self.args)

    def test_signed_stable_cannot_be_promoted(self):
        self.qualify()
        invalid = dict(self.doc, stream="stable")
        name = channel("nightly")
        (self.out / name).write_bytes(canonical(invalid))
        (self.out / (name + ".sig")).write_bytes(sign_document(invalid, self.pem))
        with self.assertRaises(ValueError):
            promote(self.args)

    def test_signed_wrong_length(self):
        doc = copy.deepcopy(self.doc)
        next(records(doc))["size_bytes"] += 1
        name = channel("nightly")
        (self.out / name).write_bytes(canonical(doc))
        (self.out / (name + ".sig")).write_bytes(sign(doc, self.pem))
        with self.assertRaisesRegex(ValueError, "digest or length"):
            verify_directory(self.out, self.pins, "nightly", 0)

    def test_command_line_end_to_end(self):
        output = self.root / "command-line"
        scripts = Path(__file__).parent.resolve()
        def invoke(script, *options):
            return subprocess.run([sys.executable, "-B", scripts / script, *options],
                                  check=True, text=True, stdout=subprocess.PIPE).stdout.strip()
        signing = ["--signing-key-id", "release", "--pins", self.args.pins]
        invoke("package.py", *signing, "--staging-dir", self.stage, "--output", output,
               "--migration", self.args.migration, "--commit-sha", self.args.commit_sha,
               "--base-version", self.args.base_version, "--mac-pins", self.args.mac_pins,
               "--current-sequence", "0")
        verify_args = ["--directory", output, "--pins", self.args.pins, "--stream", "nightly",
                       "--current-sequence", "0"]
        nightly_tag = invoke("manifest.py", *verify_args)
        self.assertEqual(invoke("publish.py", *verify_args, "--dry-run"), nightly_tag)
        doc = verify_directory(output, self.pins, "nightly", 0)
        self.doc = doc
        self.qualify()
        invoke("promote.py", *signing, "--directory", output, "--nightly-tag", nightly_tag,
               "--qualification-pins", self.args.qualification_pins, "--receipt", self.args.receipt,
               "--output", self.args.output, "--current-sequence", "31")
        checked = verify_directory(self.args.output, self.pins, "testing", 31)
        self.assertEqual(doc["artifacts"], checked["artifacts"])

    def test_nightly_source_must_advance(self):
        self.qualify()
        for floor in (self.doc["sequence"], self.doc["sequence"] + 1):
            self.args.current_source_sequence = floor
            with self.assertRaisesRegex(ValueError, "sequence did not advance"):
                promote(self.args)
            self.assertFalse(self.args.output.exists())
