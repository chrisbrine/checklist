"""Synthetic staged binaries, public pins and ephemeral in-memory signing keys."""
import argparse
import base64
import hashlib
import os
import plistlib
import struct
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from bundles import APP, MAC_BINARY, MAC_HELPER, PROGRAM, SERVER
from manifest import DARWIN, LINUX, TARGETS, WINDOWS, canonical, now, tag
from package import package
from receipts import attest, mac_evidence, qualification
from signatures import sign_bytes


def keypair(name):
    pem = subprocess.check_output(["openssl", "genpkey", "-algorithm", "ED25519"])
    public, _ = sign_bytes(pem, b"fixture")
    return pem, {name: public.hex()}


def sample(platform):
    data = bytearray(256)
    if platform == WINDOWS:
        data[:2] = b"MZ"
        struct.pack_into("<I", data, 60, 64)
        data[64:70] = b"PE\0\0\x64\x86"
        data[88:90] = b"\x0b\x02"
    elif platform == DARWIN:
        struct.pack_into(">II", data, 0, 0xcafebabe, 2)
        for index, cpu in enumerate([0x1000007, 0x100000c]):
            offset = 64 + index * 64
            struct.pack_into(">5I", data, 8 + index * 20, cpu, 0, offset, 64, 0)
            struct.pack_into("<4I", data, offset, 0xfeedfacf, cpu, 0, 2)
    else:
        data[:6] = b"\x7fELF\x02\x01"
        struct.pack_into("<HH", data, 16, 3, 62)
        struct.pack_into("<Q", data, 32, 64)
        struct.pack_into("<HH", data, 54, 56, 1)
        struct.pack_into("<I", data, 64, 1)
    return data


def stage_web(folder):
    rows = []
    for name in ("index.html", "main.js", "checklist_web_core.js", "checklist_web_core_bg.wasm"):
        data = b"\0asm\1\0\0\0" if name.endswith("wasm") else name.encode()
        (folder / name).write_bytes(data)
        rows.append(dict(path=name, bytes=len(data), sha256=hashlib.sha256(data).hexdigest()))
    (folder / "asset-manifest.json").write_bytes(canonical(dict(schema_version=1, files=rows)))


def stage_tree(root):
    for component, targets in TARGETS.items():
        for platform in targets:
            folder = root / component / platform
            folder.mkdir(parents=True)
            if platform == "any":
                stage_web(folder)
            elif component == "desktop" and platform == DARWIN:
                for name in [MAC_BINARY, MAC_HELPER, APP + "_CodeSignature/CodeResources"]:
                    (folder / name).parent.mkdir(parents=True, exist_ok=True)
                    (folder / name).write_bytes(sample(platform))
                info = plistlib.dumps({"CFBundleExecutable": "ChecklistApp"})
                (folder / APP / "Info.plist").write_bytes(info)
            elif platform == LINUX and component == "server-bundle":
                for name in SERVER:
                    (folder / name).write_bytes(sample(platform))
            else:
                exe = PROGRAM[component] + (".exe" if platform == WINDOWS else "")
                (folder / exe).write_bytes(sample(platform))


class ReleaseCase(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.pem, cls.pins = keypair("release")
        cls.mac, cls.mac_pins = keypair("mac")
        cls.qualifier, cls.qa_pins = keypair("qa")

    def setUp(self):
        self.root = Path(tempfile.mkdtemp())
        self.stage = self.root / "stage"
        self.out = self.root / "nightly"
        self.time = now()
        self.args = argparse.Namespace(
            current_sequence=5, base_version="0.1.0", migration="070269", commit_sha="a" * 40,
            staging_dir=self.stage, output=self.out, published_at=self.time,
            signing_key_id="release", signing_key_file=None, pins=self.root / "pins",
            mac_pins=self.root / "mac-pins", qualification_pins=self.root / "qa-pins",
            directory=self.out, receipt=self.root / "qualified.json")
        for path, pins in [(self.args.pins, self.pins), (self.args.mac_pins, self.mac_pins),
                           (self.args.qualification_pins, self.qa_pins)]:
            path.write_bytes(canonical(pins))
        self.enterContext(patch.dict(os.environ, CHECKLIST_RELEASE_SIGNING_KEY_B64=
                                    base64.b64encode(self.pem).decode()))
        stage_tree(self.stage)
        evidence = mac_evidence(self.stage, self.args.commit_sha)
        attest(self.stage / "mac.json", evidence, "mac", self.mac)
        self.doc = package(self.args)

    def qualify(self):
        attest(self.args.receipt, qualification(self.doc), "qa", self.qualifier)
        self.args.nightly_tag = tag(self.doc)
        self.args.current_sequence = 31
        self.args.output = self.root / "testing"
