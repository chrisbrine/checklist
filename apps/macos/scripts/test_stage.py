import contextlib
import hashlib
import io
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
    def test_refuses_a_caller_selected_swift_executable_before_staging(self):
        argv = ["stage.py", "--window-smoke", "--binary", ".build/debug/OtherApp"]
        with patch.object(sys, "argv", argv), patch.object(stage, "stage") as assemble:
            with contextlib.redirect_stderr(io.StringIO()):
                with self.assertRaises(SystemExit) as error:
                    stage.main()
            self.assertEqual(error.exception.code, 2)
            assemble.assert_not_called()

    def test_competing_swift_writer_cannot_replace_product_during_capture(self):
        stage.LANE.mkdir(exist_ok=True)
        fixture = Path(tempfile.mkdtemp(prefix="stage-test-", dir=stage.LANE))
        self.addCleanup(fixture.rename, Path.home() / ".Trash" / fixture.name)
        lane = fixture / ".build"
        products = lane / "debug"
        products.mkdir(parents=True)
        product = products / "ChecklistApp"
        built = b"stage build"
        product.write_bytes(built)

        runner = fixture / "scripts" / "bounded.py"
        runner.parent.mkdir()
        shutil.copy2(Path(stage.__file__).with_name("bounded.py"), runner)
        writer = fixture / "swift"
        writer.write_text('#!/bin/sh\nprintf "competing build" > "$2"\n')
        writer.chmod(0o700)

        def bounded(*command):
            return subprocess.run(
                [sys.executable, "-B", runner, "5", *command], capture_output=True, timeout=10,
            )

        prefixes = [(), ("/usr/bin/nice", "-n", "15"), ("/usr/bin/nice", "-15"), ("/usr/bin/env",)]

        def compete():
            return [bounded(*prefix, writer, "build", product) for prefix in prefixes]

        def fake_tool(*args, **kwargs):
            output = str(products).encode() if args[-1] == "--show-bin-path" else b""
            return SimpleNamespace(stdout=output)

        attempts = []
        hash_file = stage.sha
        copy_file = shutil.copy2

        def hash_with_competitor(path):
            if path == product:
                attempts.append(compete())
            return hash_file(path)

        def copy_with_competitor(source, destination):
            if source == product:
                attempts.append(compete())
            return copy_file(source, destination)

        args = SimpleNamespace(production=False, window_smoke=True, universal=False,
                               profile=None, cli=None, configuration="debug")
        with (patch.object(stage, "LANE", lane), patch.object(stage, "INSTALLED", fixture / "absent"),
              patch.object(stage, "signing_identity", return_value="test"),
              patch.object(stage, "team", return_value="TEST123456"),
              patch.object(stage, "verify_arch", return_value=["arm64"]),
              patch.object(stage, "run", side_effect=fake_tool),
              patch.object(stage, "run_bounded", return_value=0, create=True),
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
        self.assertEqual(manifest["app_input_sha256"], hashlib.sha256(built).hexdigest())
        self.assertEqual(manifest["inputs"], stage.sources())
        self.assertEqual(manifest["source_sha256"],
                         hashlib.sha256(plistlib.dumps(manifest["inputs"], sort_keys=True)).hexdigest())


if __name__ == "__main__":
    unittest.main()
