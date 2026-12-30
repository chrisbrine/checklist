"""Check Cargo's actual binary selection and the distribution app after extraction."""
import ast
import hashlib
import os
import plistlib
import subprocess
import tarfile
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from bundles import APP, MAC_BINARY, MAC_HELPER, PERMIT_KEYS, PROGRAM, SERVER, binary
from fixtures import ReleaseCase
from manifest import DARWIN, LINUX, filename
from package import package
from pipeline import main as pipeline_main
from receipts import mac_evidence, verify_mac_archive
from stage import MAC_TARGETS, REPO, build_plan, cargo, stage_server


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

    def test_mac_build_settings(self):
        with patch("stage.subprocess.run") as run, patch("stage.build_plan", return_value=(REPO, [], REPO)):
            cargo("cli", ("checklist",), MAC_TARGETS[0])
        env = run.call_args.kwargs["env"]
        self.assertEqual(env["CARGO_PROFILE_RELEASE_STRIP"], "none")
        self.assertEqual(env["MACOSX_DEPLOYMENT_TARGET"], "14.0")


class ServerStaging(unittest.TestCase):
    def test_pipeline_build_uses_verified_checkout(self):
        commit = "a" * 40
        argv = ["pipeline.py", "--stream", "nightly", "--commit-sha", commit]
        with (patch("sys.argv", argv), patch("pipeline.run") as run,
              patch.dict(os.environ, CHECKLIST_RELEASE_HOME=tempfile.mkdtemp(), CHECKLIST_BUILD_COMMIT="stale"),
              patch("pipeline.subprocess.check_output", return_value="b" * 40) as head):
            with self.assertRaisesRegex(ValueError, "checkout differs"):
                pipeline_main()
            run.assert_not_called()
            self.assertEqual(os.environ["CHECKLIST_BUILD_COMMIT"], "stale")
            head.return_value = commit + "\n"
            pipeline_main()
            run.assert_called_once()
            self.assertEqual(os.environ["CHECKLIST_BUILD_COMMIT"], commit)

    def test_staged_edge_is_bound_before_server_build(self):
        root = Path(tempfile.mkdtemp())
        edge = "checklist-transfer-edge"
        for name in SERVER:
            (root / name).write_bytes(name.encode())
        digest = hashlib.sha256(edge.encode()).hexdigest()
        key = "CHECKLIST_TRANSFER_EDGE_SHA256"
        with (patch("stage.cargo", return_value=root) as build,
              patch("stage.subprocess.check_output", return_value=digest + "\n") as read,
              patch.dict(os.environ, {key: "stale"})):
            stage_server(root)
            first, second = build.call_args_list
            self.assertEqual(first.args, ("server-bundle", (edge,)))
            self.assertEqual(second.args[1], tuple(name for name in SERVER if name != edge))
            self.assertEqual(second.kwargs, {key: digest})
            self.assertEqual(os.environ[key], "stale")
            dest = root / "server-bundle" / LINUX
            self.assertEqual((dest / edge).read_bytes(), edge.encode())
            read.assert_called_once_with([dest / "checklist-server", "--transfer-edge-sha256"], text=True)
            read.return_value = "stale"
            with self.assertRaisesRegex(ValueError, "digest mismatch"):
                stage_server(root / "retry")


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
        tree = ast.parse((REPO / "apps/macos/scripts/desktop_product.py").read_text())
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
