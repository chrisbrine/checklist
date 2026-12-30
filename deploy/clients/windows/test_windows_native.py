"""Exercise NTFS sharing violations and rollback with real Windows handles."""
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "updater"))
from storage import Busy, Layout, lease, manifest, save
from session import launch


@unittest.skipUnless(sys.platform == "win32", "requires NTFS")
class Native(unittest.TestCase):
    def setUp(self):
        workspace = Path.home() / "Workspaces"
        retired = workspace / ".trash"
        self.assertTrue(retired.is_dir())
        self.root = Path(tempfile.mkdtemp(prefix="cl1039-", dir=workspace)).resolve()
        self.addCleanup(self.retire, retired / self.root.name)
        self.trash = self.root / "Trash"
        self.candidate = self.root / "release-new"
        self.work = self.root / ".work-swap"
        for folder in (self.trash, self.candidate, self.work):
            folder.mkdir()
        self.layout = Layout(dict(root=self.root, trash=self.trash, target="windows-amd64"))
        self.files = ["checklist.exe", "checklist-relay.exe"]
        for name in self.files:
            (self.root / name).write_bytes(b"before")
            (self.candidate / name).write_bytes(b"after")

    def retire(self, destination):
        self.root.rename(destination)
        self.assertFalse(self.root.exists())
        self.assertTrue(destination.is_dir())

    def test_shared_launchers_and_exclusive_writer(self):
        lock = self.root / ".sessions.lock"
        with lease(lock):
            with self.assertRaises(Busy), lease(lock, shared=True):
                self.fail("session admitted during swap")
        with lease(lock, shared=True), lease(lock, shared=True):
            with self.assertRaises(Busy), lease(lock):
                self.fail("update admitted during session")

    def swap(self):
        self.layout.swap(self.layout.previous(), self.candidate, self.work)

    def restored(self):
        self.layout.restore(self.root, self.work)
        self.assertEqual([(self.root / name).read_bytes() for name in self.files], [b"before"] * 2)

    def test_live_relay_prevents_second_rename(self):
        with (self.root / self.files[1]).open("rb") as held:
            with self.assertRaises(Busy):
                self.swap()
            self.assertEqual(held.read(), b"before")
            self.assertEqual((self.root / self.files[0]).read_bytes(), b"after")
            self.restored()

    def test_live_cli_prevents_first_rename(self):
        with (self.root / self.files[0]).open("rb"), self.assertRaises(Busy):
            self.swap()
        self.restored()

    def test_process_exit_between_replacements_keeps_launchers_closed(self):
        floors = {s: dict(sequence=0, version=f"0.0.0-{s}.00000000.0") for s in manifest.STREAMS}
        save(self.layout.state, dict(target=manifest.WINDOWS, floors=floors, pending=dict(phase="switch")))
        child = """
import os, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
from storage import Layout, lease
root = Path(sys.argv[2])
layout = Layout(dict(root=root, trash=root / "Trash", target="windows-amd64"))
with lease(root / ".sessions.lock"), (root / "checklist-relay.exe").open("rb"):
    try:
        layout.swap(root, root / "release-new", root / ".work-swap")
    except Exception:
        os._exit(42)
"""
        result = subprocess.run([sys.executable, "-IB", "-c", child, sys.path[0], self.root], timeout=15)
        self.assertEqual(result.returncode, 42)
        self.assertEqual((self.root / self.files[0]).read_bytes(), b"after")
        self.assertEqual((self.root / self.files[1]).read_bytes(), b"before")
        for program in ("checklist", "checklist-relay"):
            with self.assertRaisesRegex(Busy, "recovery"):
                launch(self.root, program, [])
        self.restored()

    def test_pair_rollback_and_state_replacement(self):
        self.swap()
        save(self.layout.state, {"sequence": 12})
        save(self.layout.state, {"sequence": 13})
        self.assertEqual(self.layout.state.read_text(), '{"sequence": 13}')
        self.restored()
        self.layout.retire(self.work)
        self.assertTrue(list(self.trash.glob("*/checklist.exe.failed")))


if __name__ == "__main__":
    unittest.main(verbosity=2)
