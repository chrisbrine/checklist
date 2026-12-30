"""Check Cargo's actual binary selection and the distribution app after extraction."""
import ast
import plistlib
import subprocess
import tarfile
import unittest
from unittest.mock import patch

from bundles import APP, MAC_BINARY, MAC_HELPER, PERMIT_KEYS, PROGRAM, SERVER, binary
from fixtures import ReleaseCase
from manifest import DARWIN, filename
from package import package
from receipts import mac_evidence, verify_mac_archive
from stage import REPO, build_plan


class CargoSelection(unittest.TestCase):
    def test_real_binary_owners(self):
        transfer = "checklist-transfer-edge"
        moved = REPO / "server/crates/checklist-transfer-edge/src/bin" / (transfer + ".rs")
        owners = {
            "checklist-server": "checklist-server",
            "checklist-web-gateway": "checklist-web-gateway",
            transfer: transfer if moved.is_file() else "checklist-objects",
            "checklist-integration-edge": "checklist-integration-edge",
            "checklist": "checklist-cli",
            "checklist-relay": "checklist-relay",
            "checklist-desktop": "checklist-desktop",
        }
        selections = {}
        for component in ("server-bundle", *PROGRAM):
            names = SERVER if component == "server-bundle" else (PROGRAM[component],)
            project, args, _ = build_plan(component, names)
            for index, option in enumerate(args):
                if option == "-p":
                    package_name, flag, name = args[index + 1:index + 4]
                    self.assertEqual(flag, "--bin")
                    selections[name] = package_name
                    if component in ("desktop", "relay"):
                        self.assertEqual(project, REPO / "apps" / component)
        self.assertEqual(selections, owners)


class DistributionApp(ReleaseCase):
    def test_extracted_programs(self):
        archive = self.out / filename("desktop", DARWIN)
        with tarfile.open(archive) as packed:
            packed.extractall(self.root, filter="data")
        for name in (MAC_BINARY, MAC_HELPER):
            path = self.root / name
            self.assertEqual(path.stat().st_mode & 0o777, 0o755)
            binary(path, DARWIN)
        src = self.stage / "desktop" / DARWIN / APP / "Info.plist"
        self.assertEqual((self.root / APP / "Info.plist").read_bytes(), src.read_bytes())

    def test_unpacked_codesign_failure_stops_attestation(self):
        failure = subprocess.CalledProcessError(1, "codesign")
        with patch("receipts.subprocess.run", side_effect=failure) as codesign:
            with self.assertRaises(subprocess.CalledProcessError):
                verify_mac_archive(self.stage, self.root)
        codesign.assert_called_once_with(
            ["/usr/bin/codesign", "--verify", "--deep", "--strict", "-R=anchor apple generic",
             str(self.root / "Checklist.app")], check=True)

    def test_invalid_or_missing_helper_refused(self):
        path = self.stage / "desktop" / DARWIN / MAC_HELPER
        path.write_bytes(b"invalid"*32)
        with self.assertRaisesRegex(ValueError, "universal"):
            mac_evidence(self.stage, self.args.commit_sha)
        path.rename(self.root / "bad-helper")
        with self.assertRaisesRegex(ValueError, "incomplete"):
            mac_evidence(self.stage, self.args.commit_sha)

    def test_permit_keys_track_native_staging(self):
        tree = ast.parse((REPO / "apps/macos/scripts/stage.py").read_text())
        declared, = [node.value for node in tree.body if isinstance(node, ast.Assign)
                     and getattr(node.targets[0], "id", None) == "PERMIT_KEYS"]
        self.assertEqual(PERMIT_KEYS, ast.literal_eval(declared))

    def test_distribution_plist_policy(self):
        path = self.stage / "desktop" / DARWIN / APP / "Info.plist"
        self.args.output = self.root / "blocked"
        for key in PERMIT_KEYS:
            with self.subTest(key=key):
                info = {"CFBundleExecutable": "ChecklistApp", key: []}
                raw = plistlib.dumps(info, fmt=plistlib.FMT_BINARY)
                path.write_bytes(raw)
                with self.assertRaisesRegex(ValueError, "installation permits"):
                    package(self.args)
                self.assertFalse(self.args.output.exists())
                self.assertEqual(path.read_bytes(), raw)
        path.write_bytes(plistlib.dumps({"CFBundleExecutable": "Checklist"}))
        with self.assertRaisesRegex(ValueError, "wrong Mac bundle executable"):
            package(self.args)
