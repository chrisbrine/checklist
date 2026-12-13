"""Exercise retirement decisions without loading launchd or accessing the machine."""
import argparse
import hashlib
import json
from pathlib import Path
import runpy
import unittest
import uuid
from unittest.mock import MagicMock, patch

MODULE = runpy.run_path(str(Path(__file__).with_name("retire-fenced-host.py")))
ORIGIN = MODULE["ORIGIN"]


class RetirementTests(unittest.TestCase):
    def setUp(self):
        computer, project, approval = [str(uuid.uuid4()) for _ in range(3)]
        self.data = {
            "config": {"origin": ORIGIN, "project_id": project},
            "computer-id": computer,
            "credentials": {"origin": ORIGIN, "credentials": None, "expires_at": 1},
            "pairing-pending": {"state": "pending", "approval_id": approval, "command_id": str(uuid.uuid4())},
        }
        digest = hashlib.sha256(self.records()["config"]).hexdigest()
        self.args = argparse.Namespace(computer=computer, config_sha256=digest, project=project, used_approval=approval)

    def records(self):
        return {key: json.dumps(value).encode() for key, value in self.data.items()}

    def test_only_the_reconciled_fence_is_eligible(self):
        MODULE["verify"](self.records(), self.args)
        for field in vars(self.args):
            with self.subTest(field=field), self.assertRaises(ValueError):
                changed = argparse.Namespace(**{**vars(self.args), field: str(uuid.uuid4())})
                MODULE["verify"](self.records(), changed)

    def test_healthy_unfinished_corrupt_or_foreign_state_is_preserved(self):
        for key, raw in [
            ("credentials", b"{}"),
            ("credentials", b'{"credentials":null,"credentials":null}'),
            ("credentials", json.dumps(dict(self.data["credentials"], credentials={})).encode()),
            ("credentials", json.dumps(dict(self.data["credentials"], origin="other")).encode()),
            ("pairing-pending", json.dumps(dict(self.data["pairing-pending"], state="refused")).encode()),
        ]:
            with self.subTest(key=key), self.assertRaises(ValueError):
                MODULE["verify"]({**self.records(), key: raw}, self.args)
        records = self.records()
        records.pop("credentials")
        with self.assertRaises(KeyError):
            MODULE["verify"](records, self.args)


class ArchiveTests(unittest.TestCase):
    def exercise(self, acl_error=False, busy=False):
        fn = MODULE["retire"]
        machine, lock, check, stop, confirm = [MagicMock() for _ in range(5)]
        archive = machine.parent.__truediv__.return_value
        if acl_error:
            check.side_effect = [None, None, ValueError("ACL")]
        if busy:
            lock.flock.side_effect = BlockingIOError()
        root = MagicMock()
        root.geteuid.return_value = 0
        env = dict(MACHINE=machine, fcntl=lock, checked_file=MagicMock(), os=root,
                   subprocess=stop, protected_dir=check, confirm=confirm,
                   inactive=MagicMock(side_effect=[False, True]))
        args = argparse.Namespace(archive=True, used_approval=str(uuid.uuid4()))
        with patch.dict(fn.__globals__, env):
            if busy or acl_error:
                with self.assertRaises((BlockingIOError, ValueError)):
                    fn(args)
                machine.rename.assert_not_called()
                if busy:
                    stop.run.assert_not_called()
                return
            fn(args)
        self.assertEqual(confirm.call_count, 2)
        check.assert_called_with(archive, 0o700)
        machine.rename.assert_called_once_with(archive / machine.name)

    def test_exclusive_archive_and_refusals(self):
        self.exercise(acl_error=True)
        self.exercise(busy=True)
        self.exercise()


if __name__ == "__main__":
    unittest.main()
