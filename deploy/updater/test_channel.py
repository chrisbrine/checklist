import json
import unittest
from unittest.mock import patch

from channel_client import Feed, REPO, manifest
from signatures import canonical
from test_support import SignedCase


class Contract(unittest.TestCase):
    def test_pipeline_vectors(self):
        fixture = json.loads((REPO / "scripts/release/test_vectors.json").read_bytes())
        for case in fixture["cases"]:
            args = (case["payload"].encode(), case["detached"].encode(), fixture["pins"], case["stream"])
            at = manifest.timestamp(fixture["at"])
            self.assertEqual(manifest.verify(*args, 0, at)["sequence"], case["sequence"])
            with self.assertRaises(ValueError):
                manifest.verify(*args, case["sequence"], at)

    def test_no_arbitrary_feeds(self):
        for url in ("http://localhost:80", "file:///etc", "http://user@127.0.0.1:99",
                    "http://remote.example:123", "https://mirror.example:443"):
            with self.assertRaises(ValueError):
                Feed(manifest.PROVIDERS[0], url)
        with self.assertRaises(ValueError):
            Feed(dict(id="gitea", base_url="http://example.invalid"))


class Channels(SignedCase):
    def refused(self):
        with self.assertRaises(ValueError):
            self.tick()
        self.unchanged()
        self.assertFalse(self.commands)

    def test_signed_channels_switch_and_replay(self):
        for stream, seq in (("nightly", 6), ("testing", 2), ("nightly", 7)):
            self.config["stream"] = stream
            self.publish(stream, seq)
            self.assertEqual(self.tick()["status"], "updated")
            self.assertEqual(self.floor(stream), seq)
            before = len(self.commands)
            self.assertEqual(self.tick()["status"], "unchanged")
            self.assertEqual(len(self.commands), before)
        self.assertEqual(self.floor("testing"), 2)
        self.config["stream"] = "testing"
        with self.assertRaises(ValueError):
            self.tick()
        self.config["stream"] = "nightly"
        self.publish(seq=7, base="0.1.1")
        with self.assertRaises(ValueError):
            self.tick()
        self.publish(seq=5)
        with self.assertRaises(ValueError):
            self.tick()
        self.publish(seq=8, base="0.0.9")
        with self.assertRaises(ValueError):
            self.tick()
        self.assertEqual(self.floor(), 7)

    def test_invalid_stream_and_cross_stream(self):
        for stream in ("stable", "other", "../nightly"):
            self.config["stream"] = stream
            self.refused()
        self.assertEqual(self.http.requests, [])
        self.config["stream"] = "testing"
        for ext in ("", ".sig"):
            self.files["/gitea/channel-testing/channel-testing.json" + ext] = self.files[self.channel + ext]
        self.refused()

    def test_invalid_lifetimes_and_tampered_signature(self):
        for days, age in ((1, 2), (31, 0), (2, -1)):
            self.publish(days=days, age=age)
            self.refused()
        self.publish()
        path = self.channel + ".sig"
        signature = json.loads(self.files[path])
        signature["signature"] = "0" * 128
        self.files[path] = canonical(signature)
        self.refused()

    def test_untrusted_pin_noncanonical_and_oversize(self):
        self.files[self.channel] += b" "
        self.refused()
        self.files[self.channel] = b" " * 65537
        self.refused()
        self.publish()
        self.args.pins.write_bytes(canonical({"release": "0" * 64}))
        self.refused()

    def test_digest_size_and_checksums(self):
        path = self.assets + "relay-linux-amd64-musl.tar.gz"
        raw = self.files[path]
        for bad in (raw + b"x", raw[:-1], b"x" + raw[1:]):
            self.files[path] = bad
            self.refused()
        self.files[path] = raw
        self.files[self.assets + "SHA256SUMS"] += b"x"
        self.refused()

    def test_primary_outage_and_same_floor_on_fallback(self):
        self.files.clear()
        self.publish(provider="github")
        with patch.dict("os.environ", GITEA_TOKEN="fixture"):
            self.assertEqual(self.tick()["provider"], "github")
        self.assertTrue(self.http.requests[0][0].startswith("/gitea/"))
        self.assertTrue(all(auth is None for _, auth in self.http.requests))
        self.publish(provider="github", seq=5)
        with self.assertRaises(ValueError):
            self.tick()

    def test_partial_primary_never_mixes_assets_with_mirror(self):
        self.files.pop(self.assets + "relay-linux-amd64-musl.tar.gz")
        self.publish(provider="github")
        self.files.pop(self.assets + "cli-linux-amd64-musl.tar.gz")
        self.refused()
