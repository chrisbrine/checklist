#!/usr/bin/env python3
"""Tests for disposable container caps (CL-775)."""

import contextlib
import io
import os
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
import disposable_caps
import heavy_budget

NALGROVE = {"CHECKLIST_HEAVY_HOST": "nalgrove"}


def fake_block_device(_path):
    return 9, 0


class FlagTests(unittest.TestCase):
    def setUp(self):
        self.budget = heavy_budget.load(NALGROVE)
        patcher = mock.patch.object(disposable_caps, "device_numbers", fake_block_device)
        patcher.start()
        self.addCleanup(patcher.stop)

    def test_pg_role_flags(self):
        flags = disposable_caps.flags(self.budget, "pg", tmpfs=["/var/lib/postgresql"])
        self.assertEqual(flags, [
            "--memory", "4g", "--memory-swap", str(4097 << 20),
            "--rm", "--label", "org.checklist.test=1", "--label", "org.checklist.test.role=pg",
            "--device-write-bps", "/dev/md0:48mb", "--device-write-bps", "/dev/md127:96mb",
            "--tmpfs", "/var/lib/postgresql:size=256m",
        ])

    def test_pg_image_volume_is_always_covered_once(self):
        for specs in ([], ["/var/lib/postgresql/data"], ["/var/lib/postgresql:size=128m"]):
            with self.subTest(specs=specs):
                flags = disposable_caps.flags(self.budget, "pg", tmpfs=specs)
                mounts = [arg for arg in flags if arg.startswith("/var/lib/postgresql:")]
                size = "128m" if specs and "size=" in specs[0] else "256m"
                self.assertEqual(mounts, [f"/var/lib/postgresql:size={size}"])
                self.assertIn("--rm", flags)
                self.assertIn("org.checklist.test=1", flags)

    def test_memory_override_keeps_swap_bounded(self):
        flags = disposable_caps.flags(self.budget, "runner", memory="6g", tmpfs=["/gate-run:exec,mode=0755"])
        self.assertEqual(flags[:4], ["--memory", "6g", "--memory-swap", str(6145 << 20)])
        self.assertEqual(flags[-1], "/gate-run:exec,mode=0755,size=4g")

    def test_other_hosts_keep_zero_swap(self):
        flags = disposable_caps.flags({**self.budget, "host": "other"}, "runner", memory="3g")
        self.assertEqual(flags[3], str(3 << 30))

    def test_default_tmpfs_never_exceeds_small_memory(self):
        flags = disposable_caps.flags(self.budget, "garage", memory="256m", tmpfs=["/var/lib/garage"])
        self.assertEqual(flags[-1], "/var/lib/garage:size=256m")

    def test_explicit_tmpfs_size_kept_or_refused(self):
        kept = disposable_caps.flags(self.budget, "pg", tmpfs=["/data:size=1g,mode=0700"])
        self.assertEqual(kept[-1], "/data:size=1g,mode=0700")
        with self.assertRaises(heavy_budget.BudgetError):
            disposable_caps.flags(self.budget, "garage", tmpfs=["/var/lib/garage:size=2g"])

    def test_write_cap_can_be_omitted_and_rate_validated(self):
        self.assertNotIn("--device-write-bps", disposable_caps.flags(self.budget, "pg", write_cap=False))
        self.budget["write_bps"] = "fast"
        with self.assertRaises(heavy_budget.BudgetError):
            disposable_caps.flags(self.budget, "pg")

    def test_build_role_skips_write_cap(self):
        flags = disposable_caps.flags(self.budget, "build", memory="6g")
        self.assertEqual(flags, ["--memory", "6g", "--memory-swap", str(6145 << 20)])

    def test_unknown_role_refused(self):
        with self.assertRaises(heavy_budget.BudgetError):
            disposable_caps.flags(self.budget, "redis")

    def test_cli_prints_one_argument_per_line(self):
        out = io.StringIO()
        with mock.patch.dict(os.environ, NALGROVE), contextlib.redirect_stdout(out):
            status = disposable_caps.main(["flags", "--role", "garage", "--tmpfs", "/var/lib/garage"])
        self.assertEqual(status, 0)
        self.assertEqual(out.getvalue().splitlines(), [
            "--memory", "512m", "--memory-swap", str(513 << 20), "--device-write-bps", "/dev/md0:48mb",
            "--device-write-bps", "/dev/md127:96mb", "--tmpfs", "/var/lib/garage:size=448m",
        ])

    def test_describe_names_device_numbers(self):
        line = disposable_caps.describe(self.budget, "pg")
        self.assertIn("write 48mb/s on /dev/md0 (9:0), 96mb/s on /dev/md127 (9:0)", line)
        self.assertIn("memory 4g, swap 1 MiB", line)


class BulkDataTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.budget = heavy_budget.load({"CHECKLIST_HEAVY_HOST": "nalgrove",
                                         "CHECKLIST_HEAVY_BULK_DATA_ROOT": self.tmp.name})

    def test_bulk_dir_created_private(self):
        path = disposable_caps.bulk_dir(self.budget, "gates")
        self.assertEqual(path, Path(self.tmp.name, "gates"))
        self.assertEqual(path.stat().st_mode & 0o777, 0o700)
        self.assertEqual(disposable_caps.bulk_dir(self.budget, "gates"), path)

    def test_new_run_cannot_reuse_scratch(self):
        disposable_caps.bulk_dir(self.budget, "owned", new=True)
        with self.assertRaises(FileExistsError):
            disposable_caps.bulk_dir(self.budget, "owned", new=True)

    def test_bulk_dir_refusals(self):
        for name in ("../escape", "", "a/b"):
            with self.subTest(name=name), self.assertRaises(heavy_budget.BudgetError):
                disposable_caps.bulk_dir(self.budget, name)
        for root in ("", str(Path(self.tmp.name, "missing"))):
            with self.subTest(root=root), self.assertRaises(heavy_budget.BudgetError):
                disposable_caps.bulk_dir({**self.budget, "bulk_data_root": root}, "gates")

    def test_bulk_dir_cli_exit_code_when_unavailable(self):
        err = io.StringIO()
        env = {**NALGROVE, "CHECKLIST_HEAVY_BULK_DATA_ROOT": str(Path(self.tmp.name, "missing"))}
        with mock.patch.dict(os.environ, env), contextlib.redirect_stderr(err):
            self.assertEqual(disposable_caps.main(["bulk-dir", "gates"]), 1)
        self.assertIn("no HDD bulk data root", err.getvalue())

    def test_pg_args(self):
        self.assertEqual(disposable_caps.pg_args(self.budget), [
            "-c", "fsync=off", "-c", "synchronous_commit=off", "-c", "full_page_writes=off"])


class DeviceTests(unittest.TestCase):
    def test_real_device_check_rejects_regular_file(self):
        with tempfile.NamedTemporaryFile() as handle, self.assertRaises(heavy_budget.BudgetError):
            disposable_caps.device_numbers(handle.name)

    def test_auto_detect_uses_whole_disk_for_partitions(self):
        with tempfile.TemporaryDirectory() as root:
            disk = Path(root, "devices/nvme0n1")
            (disk / "nvme0n1p3").mkdir(parents=True)
            (disk / "nvme0n1p3/partition").write_text("3\n")
            (Path(root, "dev/block")).mkdir(parents=True)
            Path(root, "dev/block/259:3").symlink_to(disk / "nvme0n1p3")
            Path(root, "dev/block/9:0").symlink_to(disk)
            for number in (os.makedev(259, 3), os.makedev(9, 0)):
                self.assertEqual(disposable_caps.disk_for(number, root), "/dev/nvme0n1")
            with self.assertRaises(heavy_budget.BudgetError):
                disposable_caps.disk_for(os.makedev(0, 50), root)


class ReadbackTests(unittest.TestCase):
    def test_reads_cap_files(self):
        with tempfile.TemporaryDirectory() as group:
            Path(group, "io.max").write_text("9:0 rbps=max wbps=50331648 riops=max wiops=max\n")
            Path(group, "memory.max").write_text("4294967296\n")
            Path(group, "memory.swap.max").write_text("0\n")
            values = disposable_caps.readback(group)
        self.assertEqual(values["io.max"], "9:0 rbps=max wbps=50331648 riops=max wiops=max")
        self.assertEqual(values["memory.swap.max"], "0")
        self.assertNotIn("memory.peak", values)

    def test_empty_directory_refused(self):
        with tempfile.TemporaryDirectory() as group, self.assertRaises(heavy_budget.BudgetError):
            disposable_caps.readback(group)

    def test_cgroup_of_self(self):
        self.assertTrue(str(disposable_caps.cgroup_of(os.getpid())).startswith("/sys/fs/cgroup"))


if __name__ == "__main__":
    unittest.main()
