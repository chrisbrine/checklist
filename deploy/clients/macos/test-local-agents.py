"""Public approval tests for the source-free Mac provider workspace."""
import hashlib
from pathlib import Path
import runpy
import unittest
import uuid

PREPARE = runpy.run_path(str(Path(__file__).with_name("prepare-mac-host-pairing.py")))


def grant(provider):
    path = Path(__file__).resolve().parent
    st = path.stat()
    reference = "mac-" + "a" * 40 + "-" + provider
    root = ["checklist-cli-workspace-v1", reference, str(st.st_dev), str(st.st_ino)]
    return dict(provider=provider, roles=["worker"], capabilities=["full"],
                workspace_path=str(path), workspace_id=str(uuid.uuid4()), root_ref=reference,
                root_fingerprint=hashlib.sha256(PREPARE["canonical"](root)).hexdigest())


class Approval(unittest.TestCase):
    def setUp(self):
        self.project = str(uuid.uuid4())
        self.profiles = ["claude", "codex", "claude_mac", "codex_mac", "gemini_mac"]
        self.config = dict(project_id=self.project, origin=PREPARE["ORIGIN"], installation={},
                           grants=[grant(provider) for provider in self.profiles])

    def prepare(self):
        return PREPARE["prepare"](self.config, "a" * 64, "fixture", self.project)["body"]["machine"]

    def test_one_project_separate_grants(self):
        machine = self.prepare()
        self.assertEqual(machine["providers"], ["claude", "codex", "gemini"])
        self.assertEqual([x["binding_scope"] for x in machine["workspaces"]],
                         ["claude_desktop", "codex_desktop", *self.profiles[2:]])
        self.assertEqual({x["project_id"] for x in machine["workspaces"]}, {self.project})

    def test_wrong_project_root_or_unpinned_image(self):
        self.config["project_id"] = str(uuid.uuid4())
        with self.assertRaises(ValueError):
            self.prepare()
        self.config["project_id"] = self.project
        for key, value in (("root_ref", "unapproved"), ("root_fingerprint", "b" * 64)):
            self.config["grants"][-1] = dict(grant("gemini_mac"), **{key: value})
            with self.subTest(key=key), self.assertRaises(ValueError):
                self.prepare()


if __name__ == "__main__":
    unittest.main()
