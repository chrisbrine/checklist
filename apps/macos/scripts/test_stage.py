import contextlib
import hashlib
import io
import os
from pathlib import Path
import plistlib
import shutil
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import stage


class StageTests(unittest.TestCase):
    def setUp(self):
        self.enterContext(patch.object(stage.web_assets, "stage", return_value="a" * 64))
        self.enterContext(patch.object(stage.web_assets, "verify"))
        self.enterContext(patch.object(stage.web_assets, "verify_desktop"))
        self.enterContext(patch.object(stage, "verify_desktop_layout"))

    def test_production_stages_cli_without_profile_or_entitlements(self):
        fixture = Path(tempfile.mkdtemp(prefix="stage-test-", dir=stage.LANE))
        self.addCleanup(self.retire, fixture)
        (fixture / "checklist").write_bytes(b"cli")
        products = fixture / "release"
        products.mkdir()
        (products / "ChecklistApp").write_bytes(b"app")

        def fake_tool(*args, lock_fds=()):
            output = str(products).encode() if args[-1] == "--show-bin-path" else b""
            return SimpleNamespace(stdout=output, stderr=b"CodeDirectory flags=0x10000(runtime)")

        permits = fixture / "permits.plist"
        permit_rows = {"ChecklistMachineApprovalPermits": [self.permit()]}
        permits.write_bytes(plistlib.dumps(permit_rows))
        permits.chmod(0o600)
        args = SimpleNamespace(production=True, window_smoke=False, universal=False,
                               cli=fixture / "checklist", configuration="release", permits=permits)
        with (patch.object(stage, "LANE", fixture), patch.object(stage, "checked_desktop", return_value=products / "ChecklistApp"), patch.object(stage, "INSTALLED", fixture / "absent"),
              patch.object(stage, "signing_identity", return_value="test"),
              patch.object(stage, "team", return_value=stage.PROD_TEAM),
              patch.object(stage, "verify_arch", return_value=["arm64", "x86_64"]),
              patch.object(stage, "run", side_effect=fake_tool) as run,
              patch.object(stage, "run_bounded", return_value=0),
              patch.object(stage, "sign") as sign, contextlib.redirect_stdout(io.StringIO())):
            stage.stage(args)

        contents, = fixture.glob("stage-*/*.app/Contents")
        info = plistlib.loads((contents / "Info.plist").read_bytes())
        self.assertEqual(info["CFBundleIdentifier"], stage.PROD_ID)
        self.assertEqual(info["CFBundleVersion"], "1")
        self.assertIn("local network", info["NSLocalNetworkUsageDescription"])
        self.assertEqual(info["CFBundleIconFile"], "AppIcon")
        self.assertEqual((contents / "Resources/AppIcon.icns").read_bytes(), (stage.ROOT / "Resources/AppIcon.icns").read_bytes())
        self.assertEqual({item.name for item in contents.iterdir()}, {"Info.plist", "MacOS", "Resources"})
        self.assertEqual((contents / "MacOS/checklist").read_bytes(), b"cli")
        self.assertEqual(sign.call_args.args, (contents.parent, "test", stage.PROD_ID))
        self.assertEqual(sign.call_args.kwargs, {"hardened_runtime": True,
                                                 "requirement": stage.production_requirement(stage.PROD_ID)})
        nested = sign.call_args_list[1]
        self.assertEqual(nested.kwargs, {"hardened_runtime": True,
                                         "requirement": stage.production_requirement(stage.PROD_ID + ".cli")})
        self.assertEqual(info["ChecklistMachineApprovalPermits"], permit_rows["ChecklistMachineApprovalPermits"])
        runtime_displays = [call.args for call in run.call_args_list if "--verbose=4" in call.args]
        self.assertEqual([call[3] for call in runtime_displays], ["arm64", "x86_64", "arm64", "x86_64"])

    def test_upgrade_advances_production_build_without_changing_test_identity(self):
        fixture = Path(tempfile.mkdtemp(prefix="stage-test-", dir=stage.LANE))
        self.addCleanup(self.retire, fixture)
        contents = fixture / "Contents"
        contents.mkdir()
        with patch.object(stage, "INSTALLED", fixture):
            for before, after in [("1", "2"), ("9", "10"), ("23.4.1", "24")]:
                (contents / "Info.plist").write_bytes(plistlib.dumps({"CFBundleVersion": before}))
                self.assertEqual(stage.bundle_version(stage.PROD_ID), after)
                self.assertEqual(stage.bundle_version(stage.SMOKE_ID), "1")
                self.assertEqual(stage.bundle_version(stage.DEV_ID), "1")
            (contents / "Info.plist").write_bytes(plistlib.dumps({"CFBundleVersion": "unknown"}))
            with self.assertRaisesRegex(ValueError, "build number"):
                stage.bundle_version(stage.PROD_ID)

    def test_runtime_and_entitlements_checked_for_each_executable_slice(self):
        requirement = stage.production_requirement(stage.PROD_ID)
        results = [SimpleNamespace(stderr=b"flags=0x10000(runtime)", stdout=b""),
                   SimpleNamespace(stderr=b"flags=0x0(none)", stdout=b"")]
        test = SimpleNamespace(stderr=b"flags=0x10000(runtime)", stdout=b"")
        with patch.object(stage, "run", side_effect=[test, results[0], test, results[1]]):
            with self.assertRaisesRegex(ValueError, "lacks Hardened Runtime"):
                stage.verify_signed(Path("app"), ["arm64", "x86_64"], requirement)
        injected = SimpleNamespace(stdout=plistlib.dumps({"com.apple.security.get-task-allow": False}))
        with patch.object(stage, "run", side_effect=[test, test, injected]):
            with self.assertRaisesRegex(ValueError, "unexpected entitlements"):
                stage.verify_signed(Path("app"), ["arm64"], requirement)

    def test_machine_permit_input_refuses_cross_route_reuse_and_unexpected_fields(self):
        fixture = Path(tempfile.mkdtemp(prefix="stage-test-", dir=stage.LANE))
        self.addCleanup(self.retire, fixture)
        path = fixture / "permit.plist"
        shared = self.permit()
        for data in ({"ChecklistMachineApprovalPermits": [shared], "ChecklistMachineRevocationPermits": [shared]},
                     {"ChecklistMachineApprovalPermits": [{**shared, "unexpected": "unpermitted"}]},
                     {"ChecklistMachineGrantPermits": [{**shared, "authority_epoch": "01"}]}):
            path.write_bytes(plistlib.dumps(data))
            with self.assertRaises(ValueError):
                stage.approval_permits(path)

    def permit(self):
        return {"id": "00000000-0000-4000-8000-000000000001", "intent_sha256": "0" * 64,
                "owner_issuer": "00000000-0000-4000-8000-000000000002", "authority_epoch": "1"}

    def test_production_requires_cli_and_window_smoke_refuses_it(self):
        for production, cli, error in [(True, None, "universal CLI"), (False, Path("cli"), "only the app")]:
            with (self.subTest(production=production),
                  patch.object(stage, "INSTALLED", stage.LANE / "stage-test-no-install"),
                  patch.object(stage, "signing_identity", return_value="test"),
                  patch.object(stage, "run_bounded") as build):
                args = SimpleNamespace(production=production, window_smoke=not production, cli=cli)
                with self.assertRaisesRegex(ValueError, error):
                    stage.stage(args)
                build.assert_not_called()

    def test_symbol_check_rejects_keychain_and_accepts_secure_enclave_access_control(self):
        for symbol in (b"_SecItemCopyMatching", b"_SecKeychainOpen", b"_SecAccessCreate"):
            with patch.object(stage, "run", return_value=SimpleNamespace(stdout=b"                 U " + symbol)):
                with self.assertRaisesRegex(ValueError, "imports a Keychain API"):
                    stage.verify_no_keychain_imports(Path("ChecklistApp"))
        with patch.object(stage, "run", return_value=SimpleNamespace(stdout=b"U _SecAccessControlCreateWithFlags")) as symbols:
            stage.verify_no_keychain_imports(Path("ChecklistApp"))
            symbols.assert_called_once_with("/usr/bin/nm", "-arch", "all", "-u", "ChecklistApp")

    def retire(self, fixture):
        trash = (Path("/workspaces/.trash") if Path("/workspaces/.trash").is_dir() else Path.home() / ".Trash") / fixture.name
        fixture.rename(trash)
        self.assertFalse(fixture.exists())
        self.assertTrue(trash.is_dir())

    def test_refuses_a_caller_selected_swift_executable_before_staging(self):
        argv = ["stage.py", "--window-smoke", "--binary", ".build/debug/OtherApp"]
        with patch.object(sys, "argv", argv), patch.object(stage, "stage") as assemble:
            with contextlib.redirect_stderr(io.StringIO()):
                with self.assertRaises(SystemExit) as error:
                    stage.main()
            self.assertEqual(error.exception.code, 2)
            assemble.assert_not_called()

    def competing_runner(self, fixture):
        runner = fixture / "scripts" / "bounded.py"
        runner.parent.mkdir()
        shutil.copy2(Path(stage.__file__).with_name("bounded.py"), runner)
        writer = fixture / "swift"
        writer.write_text('#!/bin/sh\nprintf "competing build" > "$2"\n')
        writer.chmod(0o700)

        fixture_env = os.environ.copy()
        fixture_env.pop("FLEET_CHECKLIST_MAC_LEASE_FD", None)

        def bounded(*command):
            return subprocess.run(
                [sys.executable, "-B", runner, "5", *command], capture_output=True, timeout=10,
                env=fixture_env,
            )
        return runner, writer, bounded

    def test_competing_swift_writer_cannot_replace_product_during_capture(self):
        stage.LANE.mkdir(exist_ok=True)
        fixture = Path(tempfile.mkdtemp(prefix="stage-test-", dir=stage.LANE))
        self.addCleanup(self.retire, fixture)
        lane = fixture / ".build"
        products = lane / "debug"
        products.mkdir(parents=True)
        product = products / "ChecklistApp"
        built = b"stage build"
        product.write_bytes(built)
        runner, writer, bounded = self.competing_runner(fixture)

        prefixes = [(), ("/usr/bin/nice", "-n", "15"), ("/usr/bin/nice", "-15"), ("/usr/bin/env",)]

        def compete():
            return [bounded(*prefix, writer, "build", product) for prefix in prefixes]

        def fake_tool(*args, **kwargs):
            output = str(products).encode() if args[-1] == "--show-bin-path" else b""
            return SimpleNamespace(stdout=output)

        attempts = []
        hash_file = stage.sha
        copy_file = shutil.copy2
        source_snapshot = {"fixture.swift": hashlib.sha256(b"fixed test source").hexdigest()}

        def hash_with_competitor(path):
            if path == product:
                attempts.append(compete())
            return hash_file(path)

        def copy_with_competitor(source, destination):
            if source == product:
                attempts.append(compete())
            return copy_file(source, destination)

        args = SimpleNamespace(production=False, window_smoke=True, universal=False,
                               cli=None, configuration="debug", permits=None)
        with (patch.object(stage, "LANE", lane), patch.object(stage, "checked_desktop", return_value=product), patch.object(stage, "INSTALLED", fixture / "absent"),
              patch.object(stage, "signing_identity", return_value="test"),
              patch.object(stage, "team", return_value="TEST123456"),
              patch.object(stage, "verify_arch", return_value=["arm64"]),
              patch.object(stage, "run", side_effect=fake_tool),
              patch.object(stage, "run_bounded", return_value=0, create=True),
              patch.object(stage, "sources", return_value=source_snapshot),
              patch.object(stage, "sign"), patch.object(stage, "sha", side_effect=hash_with_competitor),
              patch.object(shutil, "copy2", side_effect=copy_with_competitor),
              contextlib.redirect_stdout(io.StringIO())):
            stage.stage(args)

        contents, = lane.glob("stage-*/*.app/Contents")
        diagnostic = b"Another Swift command owns the build lane"
        self.assertEqual([[result.returncode for result in row] for row in attempts], [[1] * 4] * 2)
        for row in attempts:
            for result in row:
                self.assertIn(diagnostic, result.stderr)
        self.assertEqual((contents / "MacOS/ChecklistApp").read_bytes(), built)
        # Hold the capture lane in a parent runner, then try the same writer
        # through a second runner descended from that lock holder.
        nested = bounded(sys.executable, "-B", "-c", """
import subprocess
import sys
sys.exit(subprocess.run(sys.argv[1:], close_fds=False, timeout=4).returncode)
""", sys.executable, "-B", runner, "3", writer, "build", product)
        self.assertEqual(nested.returncode, 1, nested.stderr.decode())
        self.assertIn(diagnostic, nested.stderr)
        self.assertEqual(product.read_bytes(), built)
        self.assertEqual([result.returncode for result in compete()], [0] * 4)
        self.assertEqual(product.read_bytes(), b"competing build")
        manifest = plistlib.loads((contents / "Resources/BuildManifest.plist").read_bytes())
        info = plistlib.loads((contents / "Info.plist").read_bytes())
        self.assertEqual(info["CFBundleIdentifier"], stage.SMOKE_ID)
        self.assertEqual(manifest["app_input_sha256"], hashlib.sha256(built).hexdigest())
        self.assertEqual(manifest["inputs"], source_snapshot)
        self.assertEqual(manifest["source_sha256"],
                         hashlib.sha256(plistlib.dumps(manifest["inputs"], sort_keys=True)).hexdigest())


if __name__ == "__main__":
    unittest.main()
