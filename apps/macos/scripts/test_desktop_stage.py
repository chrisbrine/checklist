"""Regression checks for the signed universal Mac desktop build."""
import os
from pathlib import Path
import plistlib
import shutil
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import stage


class DesktopStageTests(unittest.TestCase):
    def setUp(self):
        self.cache = Path(tempfile.mkdtemp(prefix="checklist-stage-")).resolve()
        trash = Path("/workspaces/.trash") if Path("/workspaces/.trash").is_dir() else Path.home() / ".Trash"
        self.addCleanup(shutil.move, str(self.cache), str(trash / self.cache.name))
        self.products = self.cache / "incoming.test/products"
        self.products.mkdir(parents=True)
        self.desktop = self.products / "checklist-desktop"
        self.cli = self.products / "checklist"
        self.desktop.write_bytes(b"desktop")
        self.cli.write_bytes(b"cli")
        sums = "".join(f"{stage.sha(p)}  {p.name}\n" for p in (self.desktop, self.cli))
        (self.products / "SHA256SUMS").write_text(sums)
        self.args = SimpleNamespace(desktop=True, cli=self.cli, configuration="release", production=True)
        self.enterContext(patch.object(stage.web_assets, "verify_desktop"))
        self.enterContext(patch.object(stage, "ROOT", self.cache / "repo"))
        self.enterContext(patch.dict(os.environ, FLEET_CHECKLIST_MAC_LEASE_FD="9"))

    def test_uses_verified_desktop_and_rejects_replacements(self):
        self.assertEqual(stage.build_product(self.args, ()), self.desktop)
        for program in self.desktop, self.cli:
            with self.subTest(program=program):
                saved = program.read_bytes()
                program.write_bytes(b"other")
                with self.assertRaisesRegex(ValueError, "checked output"):
                    stage.build_product(self.args, ())
                program.write_bytes(saved)

    def test_refuses_symlink_and_other_locations(self):
        other = self.products / "other"
        self.cli.rename(other)
        self.cli.symlink_to(other)
        with self.assertRaisesRegex(ValueError, "product type"):
            stage.build_product(self.args, ())
        self.args.cli = other
        with self.assertRaisesRegex(ValueError, "checked upload"):
            stage.build_product(self.args, ())

    def test_no_unsigned_or_unleased_path(self):
        with patch.dict(os.environ, FLEET_CHECKLIST_MAC_LEASE_FD=""):
            with self.assertRaisesRegex(ValueError, "lease"):
                stage.build_product(self.args, ())
        self.args.production = False
        with self.assertRaisesRegex(ValueError, "production release"):
            stage.build_product(self.args, ())

    def test_desktop_checks_signed_layout_and_executable_permissions(self):
        contents = self.cache / "Checklist.app/Contents"
        (contents / "MacOS").mkdir(parents=True)
        for name in ("ChecklistApp", "checklist"):
            path = contents / "MacOS" / name
            path.write_bytes(b"executable")
            path.chmod(0o755)
        info = dict(CFBundleIdentifier=stage.PROD_ID, CFBundleExecutable="ChecklistApp",
                    ChecklistWebManifestSHA256=stage.web_assets.reviewed())
        plist = contents / "Info.plist"
        plist.write_bytes(plistlib.dumps(info))
        with patch.object(stage, "verify_arch", return_value=["arm64", "x86_64"]):
            stage.verify_desktop_layout(contents, {}, stage.verify_arch)
            (contents / "MacOS/checklist").chmod(0o754)
            with self.assertRaisesRegex(ValueError, "0755"):
                stage.verify_desktop_layout(contents, {}, stage.verify_arch)
            info["ChecklistMachineGrantPermits"] = []
            plist.write_bytes(plistlib.dumps(info))
            with self.assertRaisesRegex(ValueError, "permits"):
                stage.verify_desktop_layout(contents, {}, stage.verify_arch)
