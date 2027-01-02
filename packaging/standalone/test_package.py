"""Offline checks. Run in private scratch with python3 -B -m unittest."""
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

from client import probe_keyring
from launch import verify_bundle
from package import grant_contract
from provision import run


class Offline(unittest.TestCase):
    def test_signature_and_contents(self):
        root = Path(tempfile.mkdtemp())
        package = root / "payload"
        package.mkdir()
        private, public = root / "private", root / "public"
        run(["openssl", "genpkey", "-algorithm", "ED25519", "-out", private])
        run(["openssl", "pkey", "-in", private, "-pubout", "-out", public])
        manifest = package / "manifest"
        manifest.write_text("{}")
        run(["openssl", "pkeyutl", "-sign", "-rawin", "-inkey", private, "-in", manifest,
             "-out", package / "signature"])
        verify_bundle(package, public)
        (package / "extra").touch()
        with self.assertRaises(ValueError):
            verify_bundle(package, public)
        manifest.write_text('{"extra":"changed"}')
        with self.assertRaises(subprocess.CalledProcessError):
            verify_bundle(package, public)

    def test_keyring_unavailable(self):
        if os.environ.get("DBUS_SESSION_BUS_ADDRESS"):
            self.skipTest("requires no user session")
        with self.assertRaises((RuntimeError, OSError)):
            probe_keyring()

    def test_roles(self):
        grants = grant_contract()
        for name in ("edge", "api_login", "migration", "dump", "recovery"):
            self.assertIn(f':"{name}"', grants)
