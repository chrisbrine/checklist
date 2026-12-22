"""Workspace-only Cargo library retirement using disposable profiles."""

import fcntl
import json
import os
import sys
import time
import unittest
from unittest.mock import patch

import retire_test_builds as cleanup
from retire_libraries import library_candidates
from service_gates_trash import make_fixture_dir


@unittest.skipUnless(sys.platform.startswith("linux"), "Linux Cargo profile")
class Libraries(unittest.TestCase):
    def setUp(self):
        self.root = make_fixture_dir(self, "library-profile-")
        self.trash = self.root / "trash"
        self.trash.mkdir()
        self.profile = self.root / "target/debug"
        (self.profile / "deps").mkdir(parents=True)
        (self.profile.parent / "CACHEDIR.TAG").write_bytes(cleanup.TAG)
        for lock in cleanup.LOCKS:
            (self.profile / lock).touch()
        (self.root / "Cargo.toml").write_text('[workspace]\nmembers = ["crates/*"]\n')
        self.crate = self.root / "crates/checklist-example"
        self.source = self.crate / "src/lib.rs"
        self.source.parent.mkdir(parents=True)
        (self.crate / "Cargo.toml").write_text('[package]\nname = "checklist-example"\n')
        self.source.write_text("pub fn example() {}")
        self.now = time.time() + cleanup.IDLE + 60
        self.base = int(time.time()) - cleanup.IDLE * 2
        self.date(self.source, 2)
        self.first = self.build(1)
        self.second = self.build(3)
        self.third = self.build(4)

    def date(self, path, offset):
        stamp = self.base + offset
        os.utime(path, (stamp, stamp))

    def build(self, index, check=False, **settings):
        target = "checklist_example"
        suffix = f"{index:016x}"
        marker = f"lib-{target}"
        dep = self.profile / "deps" / f"{target}-{suffix}.d"
        meta = dep.with_name(f"lib{dep.stem}.rmeta")
        meta.write_bytes(b"rust metadata")
        outputs = [meta]
        if not check:
            arc = meta.with_suffix(".rlib")
            arc.write_bytes(b"!<arch>\ncontents")
            outputs.append(arc)
        dep.write_text("".join(f"{p}: crates/checklist-example/src/lib.rs\n\n" for p in [dep, *outputs]))
        folder = self.profile / ".fingerprint" / f"checklist-example-{suffix}"
        folder.mkdir(parents=True)
        (folder / marker).write_text(suffix)
        (folder / ("dep-" + marker)).write_bytes(b"input")
        (folder / "invoked.timestamp").touch()
        info = f"debug/.fingerprint/{folder.name}/dep-{marker}"
        data = dict(rustc=1, features="[]", declared_features="[]", profile=2, target=3, path=4,
                    rustflags=[], config=5, compile_kind=0, deps=[[1, "dep", False, index]],
                    local=[{"CheckDepInfo": {"dep_info": info}}])
        (folder / (marker + ".json")).write_text(json.dumps(data | settings))
        for path in (folder, *folder.iterdir(), dep, *outputs):
            self.date(path, index)
        return (folder, dep, *outputs)

    def candidates(self):
        return library_candidates(self.profile, self.now - cleanup.IDLE)

    def sweep(self):
        cleanup.sweep(self.profile, self.trash, True, cleanup.CAP, self.now)

    def test_verified_pair_and_check_only_are_independent_of_executable_cap(self):
        check = self.build(0, check=True)
        self.build(5, check=True)
        self.build(6, check=True)
        os.link(self.third[2], self.root / "current")
        before = self.first[2].stat().st_atime_ns
        self.assertEqual(len(self.candidates()), 2)
        self.assertEqual(self.first[2].stat().st_atime_ns, before)
        self.sweep()
        holder, = self.trash.iterdir()
        for path in (*check, *self.first):
            self.assertFalse(path.exists())
            self.assertTrue((holder / path.relative_to(self.profile)).exists())
        self.assertTrue(all(p.exists() for p in (*self.second, *self.third)))
        self.assertEqual(len((holder / "plan.jsonl").read_text().splitlines()), 2)

    def test_unchanged_or_not_rebuilt_source_is_never_superseded(self):
        for offset in (0, 1, 4, 6):
            self.date(self.source, offset)
            self.assertFalse(self.candidates())

    def test_two_versions_or_unrelated_configurations_do_not_count(self):
        self.third[0].rename(self.root / "incomplete")
        self.build(5, rustc=9)
        self.build(6, features='["other"]')
        self.build(7, profile=9)
        self.build(8, deps=[[1, "foreign", False, 8]])
        self.build(9, check=True)
        self.assertFalse(self.candidates())

    def test_third_party_or_excluded_crates(self):
        manifest = self.root / "Cargo.toml"
        manifest.write_text('[workspace]\nmembers = ["crates/*"]\nexclude = ["crates/checklist-example"]')
        self.assertFalse(self.candidates())
        manifest.write_text('[workspace]\nmembers = ["crates/*"]')
        (self.crate / "Cargo.toml").write_text('[package]\nname = "foreign"')
        self.assertFalse(self.candidates())

    def test_recent_ctime_or_either_recent_read_keeps_both_outputs(self):
        self.assertFalse(library_candidates(self.profile, time.time() - cleanup.IDLE))
        for path in self.first[2:]:
            os.utime(path, (self.now - 1, self.base))
            self.assertFalse(self.candidates())
            self.date(path, 1)

    def test_hard_links_and_incomplete_units_stay(self):
        os.link(self.first[2], self.root / "linked")
        self.assertFalse(self.candidates())
        damaged = self.build(0)
        damaged[3].write_bytes(b"unexpected")
        self.date(damaged[3], 0)
        self.assertFalse(self.candidates())
        damaged[3].rename(self.root / "missing")
        self.assertFalse(self.candidates())

    def test_malformed_or_foreign_fingerprint_and_depfile(self):
        path = self.first[0] / "lib-checklist_example.json"
        original = path.read_text()
        for data in ("{", "{}", original.replace("debug/", "release/")):
            path.write_text(data)
            self.date(path, 1)
            self.assertFalse(self.candidates())
        path.write_text(original)
        self.date(path, 1)
        self.first[1].write_text(f"{self.first[1]}: /registry/src/lib.rs\n")
        self.date(self.first[1], 1)
        self.assertFalse(self.candidates())

    def test_cargo_lock_and_late_metadata_reader(self):
        with (self.profile / cleanup.LOCKS[-1]).open("r+") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            self.sweep()
            self.assertFalse(list(self.trash.iterdir()))
        selected = self.candidates()
        with self.first[2].open("rb"):
            cleanup.retire(selected, self.profile, self.trash)
        self.assertTrue(all(p.exists() for p in self.first))

    def test_replaced_successor_cancels_retirement(self):
        selected = self.candidates()
        self.third[2].write_bytes(b"new")
        with self.assertRaisesRegex(ValueError, "Supersession evidence changed"):
            cleanup.retire(selected, self.profile, self.trash)
        self.assertTrue(all(p.exists() for p in self.first))

    def test_interruption_invalidates_fingerprint_before_moving_outputs(self):
        rename = cleanup._rename_noreplace

        def interrupted(path, dest):
            if path == self.first[2]:
                raise OSError("interrupted")
            return rename(path, dest)

        with patch.object(cleanup, "_rename_noreplace", interrupted), self.assertRaises(OSError):
            self.sweep()
        self.assertFalse(self.first[0].exists())
        self.assertTrue(all(p.exists() for p in self.first[2:]))
        pending, = self.profile.glob(".pending-*")
        self.assertIn(self.first[3].name, pending.read_text())

    def test_corrupt_newer_output_is_not_a_witness(self):
        for pair in (self.third, self.second):
            for path in pair[2:]:
                original = path.read_bytes()
                path.write_bytes(b"not a Cargo output")
                self.date(path, 4 if pair == self.third else 3)
                self.assertFalse(self.candidates())
                path.write_bytes(original)
                self.date(path, 4 if pair == self.third else 3)
                self.assertTrue(self.candidates())

    def test_new_marker_does_not_date_an_older_artifact(self):
        for path in self.third[2:]:
            self.date(path, 0)
            self.assertFalse(self.candidates())
            self.date(path, 4)

    def test_conflicting_or_duplicate_dependency_rules_are_ambiguous(self):
        for unit, offset in ((self.first, 1), (self.third, 4)):
            dep = unit[1]
            original = dep.read_text()
            for change in (original.replace(f"{unit[2]}: crates/", f"{unit[2]}: /registry/"),
                           original + original.splitlines()[0] + "\n", original + "unknown rule\n"):
                dep.write_text(change)
                self.date(dep, offset)
                self.assertFalse(self.candidates())
            dep.write_text(original)
            self.date(dep, offset)

    def test_changed_workspace_or_member_manifest_stops_before_move(self):
        for manifest in (self.root / "Cargo.toml", self.crate / "Cargo.toml"):
            selected = self.candidates()
            previous = manifest.read_text()
            manifest.write_text('[package]\nname = "elsewhere"')
            with self.assertRaisesRegex(ValueError, "Supersession evidence changed"):
                cleanup.retire(selected, self.profile, self.trash)
            self.assertTrue(all(p.exists() for p in self.first))
            manifest.write_text(previous)

    def test_recent_depfile_and_marker_reads_keep_library(self):
        for path in (self.first[1], *self.first[0].iterdir()):
            os.utime(path, (self.now - 1, self.base + 1))
            self.assertFalse(self.candidates())
            self.date(path, 1)
