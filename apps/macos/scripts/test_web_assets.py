import hashlib
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
import uuid

import web_assets


class WebReleaseTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(tempfile.mkdtemp(prefix="checklist-web-"))
        self.addCleanup(self.retire)
        self.source = self.root / "release"
        self.source.mkdir()
        self.file = self.source / "index.html"
        self.file.write_bytes(b"abc")
        digest = hashlib.sha256(b"abc").hexdigest()
        self.manifest = self.source / web_assets.MANIFEST
        self.manifest.write_text(json.dumps({"files": [{"path": "index.html", "sha256": digest, "bytes": 3}]}))
        self.pin = hashlib.sha256(self.manifest.read_bytes()).hexdigest()
        pin = patch.object(web_assets, "reviewed", return_value=self.pin)
        pin.start()
        self.addCleanup(pin.stop)

    def retire(self):
        trash = Path.home() / ".Trash" if Path("/System/Library").is_dir() else Path("/workspaces/.trash")
        self.root.rename(trash / f"checklist-web-{uuid.uuid4()}")

    def test_stage_and_install_pin_every_file(self):
        target = self.root / "WebApp"
        self.assertEqual(web_assets.copy_release(self.source, target), self.pin)
        self.assertEqual(web_assets.verify(target), 1)
        (target / "index.html").write_bytes(b"abd")
        with self.assertRaises(ValueError):
            web_assets.verify(target)
        self.manifest.write_text('{"files":[]}')
        with self.assertRaises(ValueError):
            web_assets.copy_release(self.source, self.root / "other")

    def test_desktop_requires_adapter_and_wasm(self):
        with self.assertRaisesRegex(ValueError, "Missing desktop"):
            web_assets.verify_desktop(self.source)
        for name in ["desktop-adapter.js", "host.js", "main.js", "checklist_web_core.js", "checklist_web_core_bg.wasm"]:
            (self.source / name).write_bytes(b"stub")
        with patch.object(web_assets, "verify", return_value=6):
            with self.assertRaisesRegex(ValueError, "Invalid shared Wasm"):
                web_assets.verify_desktop(self.source)
            (self.source / "checklist_web_core_bg.wasm").write_bytes(b"\0asm\x01\0\0\0")
            self.assertEqual(web_assets.verify_desktop(self.source), 6)

    def test_missing_extra_and_symlink(self):
        missing = self.root / "missing"
        self.file.rename(missing)
        with self.assertRaises(FileNotFoundError):
            web_assets.verify(self.source)
        self.file.symlink_to(missing)
        with self.assertRaises(ValueError):
            web_assets.verify(self.source)
        self.file.rename(self.root / "link")
        missing.rename(self.file)
        (self.source / "extra.js").touch()
        with self.assertRaises(ValueError):
            web_assets.verify(self.source)
