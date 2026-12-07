"""Offline move ordering, isolation, and discard boundaries."""

from contextlib import ExitStack, closing, contextmanager
import json
from pathlib import Path
import os
import signal
import shutil
import sqlite3
from unittest.mock import Mock, patch
from uuid import uuid4

from capture import collation, preserved_inventory, preserved_tree
from cli import configuration
from confirmation import confirm_owner
from evidence import Directory, MOVE_FILESYSTEMS, Refusal, canonical, decode, sha, sync_local, write_json
from garage import Garage, probe_key
from garage_durability import SETTINGS
from move_progress import PreserveVerification
from postgres import require_isolated
from sealed_inventory import write_manifest
from rehearsal import check_bucket_provision, operate, preflight_source, workspace_lock
from rehearsal_metrics import stamp, step_metrics
from s5_forward import key_pair, signing_endpoint
from test_verify import Fixture, HEX
from verify import check_preserved_capture


DESTINATION = {"server": str(uuid4()), "incarnation": str(uuid4()), "build": HEX,
               "endpoint": "https://garage.invalid", "bucket": "fictional-move"}
PHASES = ("capture", "export", "provision", "import", "verification", "approval", "promotion")


class ForwardMove(Fixture):
    def setUp(self):
        super().setUp()
        self.scratch = self.work / "scratch"
        self.scratch.mkdir(mode=0o700)
        self.preserved = self.work / "preserved"
        self.preserved.mkdir(mode=0o700)
        (self.preserved / "checklist.sqlite").write_bytes(b"preserved")
        (self.preserved / "settings.json").write_bytes(b"unchanged")
        commands = ("source_offline", "capture", "export", "preflight_import", "provision", "garage_durability", "db_import",
                    "begin_verification", "promote", "discard")
        self.profile = {"scratch": str(self.scratch), "preserved": {"root": str(self.preserved)},
                        "commands": {name: [name] for name in commands},
                        "service_role": "service", "schema_acl_sha256": HEX}
        self.offline_since = stamp()
        self.events = []
        self.live = set()
        self.fail_at = self.drift_at = None
        self.source_offline = self.service_stopped = True
        self.destination = DESTINATION.copy()
        stack = ExitStack()
        self.addCleanup(stack.close)
        stack.enter_context(patch("evidence.workspace_root", return_value=self.work))
        stack.enter_context(patch("evidence.mount_points", return_value=[
            (self.work, MOVE_FILESYSTEMS[os.sys.platform], self.work.stat().st_dev),
        ]))
        stack.enter_context(patch("rehearsal.hook", side_effect=self.hook))
        stack.enter_context(patch("rehearsal.garage_hook", side_effect=self.garage_hook))
        stack.enter_context(patch("rehearsal.confirm_owner", side_effect=self.confirm_owner))
        for name in ("check_preserved_capture", "capture_material"):
            stack.enter_context(patch(f"rehearsal.{name}", return_value={"capture": HEX}))
        stack.enter_context(patch("rehearsal.verify", side_effect=self.verify))
        self.preflight = stack.enter_context(patch("rehearsal.preflight_source"))
        self.graph = stack.enter_context(patch("rehearsal.require_current_graph"))
        stack.enter_context(patch("rehearsal.postgres"))
        self.isolation = stack.enter_context(patch("rehearsal.require_isolated"))
        stack.enter_context(patch("rehearsal.acl_digest", return_value=HEX))
        stack.enter_context(patch("rehearsal.verify_empty_destination"))
        stack.enter_context(patch("rehearsal.Garage"))
        self.delta = stack.enter_context(patch("rehearsal.verify_promotion", return_value={"promoted": True}))
        self.retry_objects = stack.enter_context(patch("rehearsal.verify_completed_objects"))

    def confirm_owner(self, _profile, confirmation):
        self.events.append("owner_approval")
        self.assertEqual(confirmation["signature"], [1])
        if self.fail_at == "owner_approval":
            raise KeyboardInterrupt
        if self.drift_at == "owner_approval":
            (self.preserved / "settings.json").write_bytes(b"changed")
        return {"statement": {"destination": confirmation["statement"]["destination"],
                              "verification_digest": list(bytes.fromhex(sha(canonical(confirmation))))}}

    @contextmanager
    def garage_hook(self, _action, env, _lock):
        phases = iter(("preflight", "after_probe", "before_readback", "after_readback", "before_promotion"))
        process = Mock()
        process.stdout.readline.side_effect = lambda _limit: canonical(
            self.hook([next(phases)], env, "garage_durability", _lock)) + b"\n"
        yield process

    def hook(self, action, env, phase, _lock):
        if phase == "preflight_import":
            entries = [{"stream": "records/records--session.ndjson", "ordinal": 1,
                        "reason": "source identity cannot be represented in PostgreSQL"}]
            if self.fail_at != phase:
                entries = []
            return {"manifest_sha256": env["MOVE_VERIFY_MANIFEST_SHA256"], "importer_build": HEX,
                    "refusals": {"total": len(entries), "entries": entries}}
        event = action[-1] if phase == "garage_durability" else phase
        self.events.append(event)
        if phase == "export":
            bundle = Path(env["MOVE_VERIFY_BUNDLE"])
            bundle.mkdir(mode=0o700)
            write_manifest(bundle, {
                "families": [], "files": [], "managed_inventory": [], "format": "checklist-move", "version": 1,
                "schema_version": 6, "captured_at": "", "event_head": "0", "sqlite_event_high_water": "0",
                "source_fingerprint": HEX, "source_fence_id": "", "source_incarnation": "", "exporter_build": "fixture",
            })
        if phase == "provision":
            self.assertEqual(env["MOVE_VERIFY_IMPORTER_BUILD"], HEX)
            self.live.add(env["MOVE_VERIFY_ATTEMPT"])
        if event == self.fail_at:
            raise KeyboardInterrupt
        if event == self.drift_at and phase != "garage_durability":
            (self.preserved / "settings.json").write_bytes(b"changed")
        if phase == "capture":
            write_json(Path(env["MOVE_VERIFY_WORK"]) / "source-fence.json", {"id": env["MOVE_VERIFY_ATTEMPT"]})
        elif phase == "discard":
            identity = env["MOVE_VERIFY_ATTEMPT"]
            self.live.discard(identity)
            return {"attempt": identity, "discarded": True}
        elif phase == "begin_verification":
            return {"run_id": str(uuid4()), "verifier_build": action[-1], "binding": HEX}
        elif phase == "db_import":
            return measurement(env["MOVE_VERIFY_INVOCATION"], env["MOVE_VERIFY_MANIFEST_SHA256"])
        elif phase == "garage_durability":
            return {"attempt": env["MOVE_VERIFY_ATTEMPT"], "bucket_id": env["MOVE_VERIFY_GARAGE_BUCKET_ID"],
                    "phase": event, "synced": event in {"preflight", "before_promotion"},
                    "storage": {"settings": SETTINGS | {"metadata_dir": "/var/lib/garage/meta",
                                                        "data_dir": "/var/lib/garage/data"},
                                "node": "b" * 64 if self.drift_at == event else HEX,
                                "directories": [[1, 1], [1, 2]], "config_sha256": HEX, "container": HEX,
                                "process": [81, 1000]}}
        return {
            "source_offline": {"stopped": True, "checkpointed": True, "launch_agent_disabled": self.source_offline,
                               "newest_protected_backup_copy": True,
                               "offline_since": self.offline_since},
            "capture": {"protected_capture_verified": True},
            "provision": {"service_stopped": self.service_stopped, "created_bucket_id": HEX,
                          "attempt": env.get("MOVE_VERIFY_ATTEMPT"),
                          "destination": self.destination, "mover_access_key_id": "fixture",
                          "garage_bucket": {"id": HEX, "globalAliases": [self.destination["bucket"]],
                                            "keys": [{"accessKeyId": "fixture",
                                                      "permissions": {"write": True, "owner": True}}]},
                          "garage_probe": garage_probe(env.get("MOVE_VERIFY_GARAGE_PROBE", ""))},
        }.get(phase, {})

    def verify(self, _profile, *, identity=None, source_only=False, preflight=False):
        if source_only:
            self.assertTrue(preflight)
            if self.fail_at == "source_projection":
                raise Refusal("source projection differs from SQLite")
            return {"status": "source_verified"}
        self.events.append("verify")
        if self.fail_at == "verify":
            raise Refusal("fixture independent verification failure")
        return {"source": {"capture": HEX}, "target": {"journal": {"projected": HEX}, "objects": {"s3_retries": 1},
                                                     "payloads": {}, "database_graph_sha256": HEX},
                "identity": identity,
                "promotion_proof": {"statement": {"destination": self.destination}, "signature": [1]},
                "target_graph_sha256": HEX}

    def run_move(self, action):
        return operate(self.profile, HEX, action)

    def assert_disjoint_refusal(self, workspace, source):
        prior = preserved_tree({"root": str(self.preserved)})
        profile = self.profile | {"scratch": str(workspace), "preserved": {"root": str(source)}}
        for action in ("cutover", "rehearse"):
            with self.subTest(action=action), self.assertRaisesRegex(Refusal, "must be disjoint"):
                operate(profile, HEX, action)
        self.assertEqual(preserved_tree({"root": str(self.preserved)}), prior)
        self.assertFalse(self.events)

    def test_source_case_alias_leaves_preserved_tree_unchanged(self):
        nested = self.preserved / "work"
        nested.mkdir(mode=0o700)
        alias = self.preserved.with_name("PRESERVED")
        if not alias.exists():
            self.skipTest("case-sensitive fixture volume")
        self.assertTrue((alias / "work").samefile(nested))
        for workspace, source in ((alias / "work", self.preserved), (alias, nested), (alias, self.preserved)):
            self.assert_disjoint_refusal(workspace, source)

    def test_source_overlap_in_either_direction_with_real_or_symlink_paths(self):
        nested = self.preserved / "work"
        nested.mkdir(mode=0o700)
        alias = self.work / "alias"
        alias.symlink_to(self.preserved, target_is_directory=True)
        for root in (self.preserved, alias):
            for workspace, source in ((root / "work", self.preserved), (root, nested), (root, self.preserved)):
                with self.subTest(workspace=workspace, source=source):
                    self.assert_disjoint_refusal(workspace, source)

    def test_cli_rejects_workspace_inside_each_aliased_input(self):
        alias = self.work / "alias"
        alias.symlink_to(self.preserved, target_is_directory=True)
        nested = self.preserved / "work"
        nested.mkdir(mode=0o700)
        profile = self.work / "profile.json"
        for sealed in ({"capture": str(alias)}, {"bundle": str(alias)},
                       {"preserved": {"root": str(alias)}}):
            with self.subTest(sealed=sealed):
                write_json(profile, {"scratch": str(nested)} | sealed)
                with self.assertRaisesRegex(Refusal, "workspace would write inside sealed inputs"):
                    configuration(profile)
        self.assertEqual(list(nested.iterdir()), [])

    def test_failed_source_baseline_creates_no_workspace_files(self):
        (self.preserved / "checklist.sqlite-wal").write_bytes(b"uncheckpointed")
        for action in ("cutover", "rehearse"):
            with self.subTest(action=action), self.assertRaisesRegex(Refusal, "sidecar"):
                self.run_move(action)
            self.assertEqual(list(self.scratch.iterdir()), [])
        self.assertEqual(self.events, ["source_offline", "source_offline"])

    def test_rehearsal_finishes_source_checks_before_provision_and_discards(self):
        outcome = self.run_move("rehearse")
        self.assertEqual(tuple(outcome["phases"]), PHASES[:5])
        self.assertEqual(outcome["phases"]["provision"]["observed"]["garage_storage"]["process"], [81, 1000])
        self.assertEqual(self.events, ["source_offline", "capture", "source_offline", "export",
                                       "provision", "preflight", "after_probe", "db_import", "begin_verification",
                                       "before_readback", "verify", "after_readback", "source_offline",
                                       "before_promotion", "discard"])
        self.assertFalse(self.live)
        self.assertFalse(list(self.scratch.glob("attempt-*")))
        self.assertEqual(decode((self.scratch / "rehearsal.json").read_bytes())["attempt"], outcome["attempt"])

    def test_cutover_requires_approval_and_retains_the_qualified_destination(self):
        outcome = self.run_move("cutover")
        self.assertEqual(tuple(outcome["phases"]), PHASES)
        self.assertLess(self.events.index("verify"), self.events.index("owner_approval"))
        self.assertLess(self.events.index("owner_approval"), self.events.index("promote"))
        self.assertLess(self.events.index("owner_approval"), self.events.index("before_promotion"))
        self.assertLess(self.events.index("before_promotion"), self.events.index("promote"))
        self.assertEqual(self.events[self.events.index("after_readback"):],
                         ["after_readback", "source_offline", "owner_approval",
                          "before_promotion", "promote", "source_offline"])
        self.assertEqual(self.live, {outcome["attempt"]})
        self.graph.assert_called_once()
        self.delta.assert_called_once()
        self.assertGreaterEqual(int(outcome["stop_to_durable_ns"]), int(outcome["elapsed_ns"]))
        self.assertEqual(outcome["phases"]["verification"]["observed"]["objects"]["s3_retries"], 1)
        self.assertTrue(self.run_move("cutover")["already_completed"])
        self.retry_objects.assert_called_once()
        with self.assertRaisesRegex(Refusal, "completed cutover"):
            self.run_move("rehearse")

    def test_every_interrupted_phase_discards_and_retry_starts_at_capture(self):
        for phase in ("capture", "export", "provision", "preflight", "after_probe", "db_import",
                      "begin_verification", "before_readback", "verify", "after_readback",
                      "owner_approval", "before_promotion", "promote"):
            with self.subTest(phase=phase):
                self.fail_at = phase
                with self.assertRaises((KeyboardInterrupt, Refusal)):
                    self.run_move("cutover")
                self.assertEqual(self.events[-1], phase if phase in ("capture", "export") else "discard")
                self.assertFalse(self.live)
                self.assertFalse(list(self.scratch.glob("attempt-*")))
                self.events.clear()
                self.fail_at = None
                self.run_move("rehearse")
                self.assertEqual(self.events[:5], ["source_offline", "capture", "source_offline", "export", "provision"])

    def test_changed_garage_deployment_cannot_promote(self):
        self.drift_at = "before_promotion"
        with self.assertRaisesRegex(Refusal, "Garage deployment changed"):
            self.run_move("cutover")
        self.assertNotIn("promote", self.events)
        self.assertFalse(self.live)

    def test_completed_retry_refuses_object_loss_without_discarding(self):
        completed = self.run_move("cutover")
        self.events.clear()
        self.retry_objects.side_effect = Refusal("journaled Garage object is missing")
        with self.assertRaisesRegex(Refusal, "Garage object is missing"):
            self.run_move("cutover")
        self.assertFalse(self.events)
        self.assertIn(completed["attempt"], self.live)
        self.assertTrue((self.scratch / completed["attempt"] / "cutover.json").is_file())

    def test_failed_durable_publication_discards_even_if_file_was_replaced(self):
        def publication(path, value):
            write_json(path, value)
            if path.name == "cutover.json":
                raise OSError("synthetic directory sync failure")

        with patch("rehearsal.write_json", side_effect=publication), self.assertRaises(OSError):
            self.run_move("cutover")
        self.assertFalse(self.live)
        self.assertFalse(list(self.scratch.glob("attempt-*")))

    def test_parked_import_remains_intact_across_a_normal_rerun(self):
        with (patch("rehearsal.Move.verification",
                    side_effect=PreserveVerification("operator run window reached")),
              self.assertRaises(PreserveVerification)):
            self.run_move("cutover")
        attempt, = self.scratch.glob("attempt-*")
        self.assertEqual(self.live, {attempt.name})
        self.assertTrue((attempt / "retained-import.json").is_file())
        self.assertNotIn("discard", self.events)
        self.events.clear()
        with self.assertRaisesRegex(Refusal, "retained for explicit verification recovery"):
            self.run_move("cutover")
        self.assertEqual(self.live, {attempt.name})
        self.assertFalse(self.events)

    def test_failed_publication_and_failed_discard_are_reaped_on_the_next_run(self):
        def publication(path, value):
            write_json(path, value)
            if path.name == "cutover.json":
                raise OSError("synthetic directory sync failure")

        self.fail_at = "discard"
        with patch("rehearsal.write_json", side_effect=publication), self.assertRaises(KeyboardInterrupt):
            self.run_move("cutover")
        self.assertEqual(len(self.live), 1)
        attempt, = self.scratch.glob("attempt-*")
        self.assertTrue((attempt / "cutover.json").is_file())
        self.assertFalse((attempt / "cutover.fsync.json").exists())
        self.events.clear()
        self.fail_at = None
        self.run_move("rehearse")
        self.assertEqual(self.events[:5], ["source_offline", "capture", "source_offline", "export", "discard"])
        self.assertFalse(self.live)
        self.assertFalse(attempt.exists())

    def test_sync_record_is_revoked_before_destructive_discard(self):
        def publication(path, value):
            write_json(path, value)
            if path.name == "cutover.fsync.json":
                raise OSError("synthetic sync record directory failure after replacement")

        def interrupted_discard(action, env, phase, lock):
            result = self.hook(action, env, phase, lock)
            if phase == "discard":
                raise KeyboardInterrupt
            return result

        with (patch("rehearsal.write_json", side_effect=publication),
              patch("rehearsal.hook", side_effect=interrupted_discard),
              self.assertRaises(KeyboardInterrupt)):
            self.run_move("cutover")
        attempt, = self.scratch.glob("attempt-*")
        self.assertTrue((attempt / "cutover.json").is_file())
        self.assertFalse((attempt / "cutover.fsync.json").exists())
        self.assertFalse(self.live)
        self.assertNotEqual(self.run_move("rehearse")["attempt"], attempt.name)

    def test_discard_retry_cannot_restore_its_completion_witness(self):
        original_fsync = sync_local
        witness = saved_witness = None
        synced_absence = False

        def publication(path, value):
            nonlocal witness, saved_witness
            write_json(path, value)
            if path.name == "cutover.fsync.json":
                witness, saved_witness = path, path.read_bytes()
                raise OSError("synthetic witness publication failure")

        def absence_is_being_synced(fd):
            return (witness is not None and not witness.exists()
                    and os.path.samestat(os.fstat(fd), witness.parent.stat()))

        def interrupt_first_discard_sync(fd):
            if absence_is_being_synced(fd):
                raise KeyboardInterrupt
            original_fsync(fd)

        with (patch("rehearsal.write_json", side_effect=publication),
              patch("rehearsal.sync_local", side_effect=interrupt_first_discard_sync),
              self.assertRaises(KeyboardInterrupt)):
            self.run_move("cutover")
        self.assertFalse(witness.exists())
        self.assertEqual(self.live, {witness.parent.name})

        def observe_sync(fd):
            nonlocal synced_absence
            original_fsync(fd)
            if absence_is_being_synced(fd):
                synced_absence = True

        def interrupted_drop(action, env, phase, lock):
            result = self.hook(action, env, phase, lock)
            if phase == "discard":
                self.assertEqual(Path(env["MOVE_VERIFY_WORK"]), witness.parent)
                if not synced_absence:
                    witness.write_bytes(saved_witness)
                raise KeyboardInterrupt
            return result

        with (patch("rehearsal.hook", side_effect=interrupted_drop),
              patch("rehearsal.sync_local", side_effect=observe_sync),
              self.assertRaises(KeyboardInterrupt)):
            self.run_move("cutover")
        self.assertFalse(self.live)
        result = self.run_move("cutover")
        self.assertFalse(result.get("already_completed", False))
        self.assertNotEqual(result["attempt"], witness.parent.name)
        self.assertTrue(synced_absence)

    def test_interrupt_at_durable_publication_leaves_the_completed_cutover(self):
        def publication(path, value):
            write_json(path, value)
            if path.name == "cutover.fsync.json":
                os.kill(os.getpid(), signal.SIGTERM)

        def interrupt(_signum, _frame):
            raise KeyboardInterrupt

        previous = signal.signal(signal.SIGTERM, interrupt)
        try:
            with patch("rehearsal.write_json", side_effect=publication), self.assertRaises(KeyboardInterrupt):
                self.run_move("cutover")
        finally:
            signal.signal(signal.SIGTERM, previous)
        self.assertEqual(len(self.live), 1)
        self.assertTrue((self.scratch / next(iter(self.live)) / "cutover.json").is_file())
        self.assertTrue((self.scratch / next(iter(self.live)) / "cutover.fsync.json").is_file())
        self.assertNotIn("discard", self.events)
        self.assertTrue(self.run_move("cutover")["already_completed"])

    def test_retry_sync_failure_prevents_reading_completion_or_discarding(self):
        completed = self.run_move("cutover")
        attempt = self.scratch / completed["attempt"]
        original_fsync, original_json = sync_local, Directory.json

        def fail_attempt_sync(fd):
            if os.path.samestat(os.fstat(fd), attempt.stat()):
                raise OSError("synthetic retry directory sync failure")
            original_fsync(fd)

        def forbid_completion_read(directory, name, *args):
            self.assertNotIn(name, {"cutover.json", "cutover.fsync.json"})
            return original_json(directory, name, *args)

        self.events.clear()
        with (patch("rehearsal.sync_local", side_effect=fail_attempt_sync),
              patch.object(Directory, "json", forbid_completion_read),
              self.assertRaisesRegex(OSError, "synthetic retry directory sync failure")):
            self.run_move("cutover")
        self.assertEqual(self.events, [])
        self.assertTrue(self.run_move("cutover")["already_completed"])

    def test_stale_attempt_is_discarded_before_the_next_provision(self):
        attempt = "attempt-" + str(uuid4())
        interrupted = self.scratch / attempt
        interrupted.mkdir(mode=0o700)
        write_json(self.scratch / "move-profile.json", {"profile": HEX})
        (interrupted / "bundle").mkdir()
        self.live.add(attempt)
        result = self.run_move("rehearse")
        self.assertEqual(self.events[:5], ["source_offline", "capture", "source_offline", "export", "discard"])
        self.assertNotEqual(result["attempt"], attempt)
        self.assertFalse(interrupted.exists())
        self.assertFalse(self.live)

    def test_mismatched_directory_sync_record_is_incomplete(self):
        outcome = self.run_move("cutover")
        stale = self.scratch / outcome["attempt"]
        write_json(stale / "cutover.fsync.json", {"marker_sha256": "1" * 64})
        self.events.clear()
        self.run_move("rehearse")
        self.assertEqual(self.events[:5], ["source_offline", "capture", "source_offline", "export", "discard"])
        self.assertFalse(stale.exists())

    def test_source_changes_before_promotion_cannot_publish_a_cutover(self):
        self.drift_at = "owner_approval"
        with self.assertRaisesRegex(Refusal, "preserved Swift bytes changed"):
            self.run_move("cutover")
        self.assertIn("promote", self.events)
        self.delta.assert_called_once()
        self.assertFalse(self.live)
        self.assertFalse(list(self.scratch.glob("attempt-*")))

    def test_source_refusal_keeps_workspace_and_destination_untouched(self):
        capture, _, _ = self.legacy("exportable")
        source = self.preserved / "checklist.sqlite"
        shutil.copyfile(capture / "database.sqlite", source)
        record = {"id": "note", "project_id": "fixture-project", "revision": 1, "body": "A\0B"}
        with closing(sqlite3.connect(source)) as db, db:
            db.create_collation("checklist_storage_v2", collation)
            db.execute("INSERT INTO records(id,type,project_id,revision,data) VALUES(?,?,?,?,?)",
                       ("note", "message", "fixture-project", 1, canonical(record).decode()))
        before = source.read_bytes()
        self.preflight.side_effect = preflight_source
        with self.assertRaisesRegex(Refusal, 'source values cannot be moved.*"/data/body"'):
            operate(self.profile, HEX, "cutover")
        self.assertEqual(self.events, ["source_offline"])
        self.assertFalse(self.live)
        self.assertFalse(list(self.scratch.iterdir()))
        self.assertEqual(source.read_bytes(), before)

    def test_managed_source_refusal_happens_before_any_provisioning(self):
        with patch("rehearsal.check_managed_projection", side_effect=Refusal("objects.object_key exceeds bound")):
            with self.assertRaisesRegex(Refusal, "objects.object_key"):
                self.run_move("cutover")
        self.assertEqual(self.events, ["source_offline", "capture", "source_offline", "export"])
        self.assertFalse(self.live)
        self.assertFalse(list(self.scratch.glob("attempt-*")))

    def test_independent_projection_disagreement_refuses_before_provisioning(self):
        self.fail_at = "source_projection"
        with self.assertRaisesRegex(Refusal, "source projection differs from SQLite"):
            self.run_move("cutover")
        self.assertEqual(self.events, ["source_offline", "capture", "source_offline", "export"])
        self.assertFalse(self.live)

    def test_importer_refusal_stops_before_provisioning(self):
        self.fail_at = "preflight_import"
        with self.assertRaisesRegex(Refusal, r'source rows cannot be imported: .*"total":1'):
            self.run_move("cutover")
        self.assertEqual(self.events, ["source_offline", "capture", "source_offline", "export"])
        self.assertFalse(self.live)

    def test_managed_source_refusal_does_not_discard_an_interrupted_attempt(self):
        outcome = self.run_move("cutover")
        stale = self.scratch / outcome["attempt"]
        write_json(stale / "cutover.fsync.json", {"marker_sha256": "1" * 64})
        self.events.clear()
        with patch("rehearsal.check_managed_projection", side_effect=Refusal("objects.object_key exceeds bound")):
            with self.assertRaisesRegex(Refusal, "objects.object_key"):
                self.run_move("rehearse")
        self.assertEqual(self.events, ["source_offline", "capture", "source_offline", "export"])
        self.assertEqual(self.live, {outcome["attempt"]})
        self.assertEqual(list(self.scratch.glob("attempt-*")), [stale])

    def test_source_refusal_does_not_discard_an_interrupted_attempt(self):
        outcome = self.run_move("cutover")
        stale = self.scratch / outcome["attempt"]
        write_json(stale / "cutover.fsync.json", {"marker_sha256": "1" * 64})
        self.events.clear()
        self.preflight.side_effect = Refusal("source values cannot be moved")
        with self.assertRaisesRegex(Refusal, "source values cannot be moved"):
            self.run_move("rehearse")
        self.assertEqual(self.events, ["source_offline"])
        self.assertTrue(stale.exists())

    def test_any_sqlite_sidecar_refuses_the_source(self):
        for suffix in ("-wal", "-shm", "-journal"):
            with self.subTest(suffix=suffix):
                root = self.work / f"sidecar{suffix}"
                root.mkdir()
                (root / "checklist.sqlite").write_bytes(b"database")
                (root / ("checklist.sqlite" + suffix)).write_bytes(b"sidecar")
                with self.assertRaisesRegex(Refusal, "sidecar"):
                    preserved_tree({"root": str(root)})

    def test_capture_compares_a_checkpointed_wal_source_without_writing_it(self):
        capture, fence, digest = self.legacy("exportable")
        source = self.preserved / "checklist.sqlite"
        shutil.copyfile(capture / "database.sqlite", source)
        shutil.copytree(capture / "managed", self.preserved / "managed", symlinks=True)
        connection = sqlite3.connect(source)
        connection.create_collation("checklist_storage_v2", collation)
        try:
            self.assertEqual(connection.execute("PRAGMA journal_mode=WAL").fetchone(), ("wal",))
        finally:
            connection.close()
        original = preserved_tree({"root": str(self.preserved)})
        profile = {"capture": str(capture), "fence": str(fence), "fence_sha256": digest,
                   "preserved": {"root": str(self.preserved), "managed_prefix": "managed/",
                                 "source_root": decode((capture / "manifest.json").read_bytes())["sourceRoot"]}}
        self.assertEqual(check_preserved_capture(profile)["fence"], digest)
        self.assertEqual(preserved_tree(profile["preserved"]), original)
        connection = sqlite3.connect(source)
        connection.create_collation("checklist_storage_v2", collation)
        try:
            connection.execute("UPDATE metadata SET value='changed' WHERE key='incarnation'")
            connection.commit()
        finally:
            connection.close()
        with self.assertRaisesRegex(Refusal, "preserved SQLite metadata"):
            check_preserved_capture(profile)

    def test_workspace_is_locked_until_all_work_exits(self):
        with workspace_lock(self.scratch), self.assertRaises(BlockingIOError):
            self.run_move("rehearse")
        self.assertFalse(self.events)
        self.assertEqual(list(self.scratch.iterdir()), [])

    def test_workspace_honors_an_existing_move_lock(self):
        lock = self.scratch / "move.lock"
        lock.touch(mode=0o600)
        with workspace_lock(self.scratch), self.assertRaises(BlockingIOError):
            self.run_move("cutover")
        self.assertFalse(self.events)
        self.assertEqual(list(self.scratch.iterdir()), [lock])

    def test_import_identity_stays_exact_when_phase_clocks_are_absent_or_partial(self):
        result = measurement("invocation", HEX)
        self.assertEqual(step_metrics(result, "invocation", HEX)["digest"], HEX)
        self.assertEqual(step_metrics(result | {"database_ns": "0"}, "invocation", HEX)["database_ns"], "0")
        for edited in ({"manifest_sha256": "1" * 64}, {"projection_reused": True}, {"digest": None}):
            with self.subTest(edited=edited), self.assertRaises(Refusal):
                step_metrics(result | edited, "invocation", HEX)

    def test_missing_source_clock_does_not_stop_cutover_or_retry_guard(self):
        self.offline_since = None
        self.assertIsNone(self.run_move("cutover")["stop_to_durable_ns"])
        retry = self.run_move("cutover")
        self.assertTrue(retry["already_completed"])
        self.assertIsNone(retry["stop_to_durable_ns"])

    def test_preflight_checks_source_launch_agent_and_destination_service(self):
        for property_name, forbidden in (("source_offline", "capture"), ("service_stopped", "db_import")):
            with self.subTest(property_name=property_name):
                setattr(self, property_name, False)
                self.events.clear()
                with self.assertRaises(Refusal):
                    self.run_move("cutover")
                self.assertNotIn(forbidden, self.events)
                setattr(self, property_name, True)

    def test_checks_refuse_role_session_graph_and_service_read_failures(self):
        for gate, forbidden in ((self.isolation, "db_import"), (self.graph, "promote"), (self.delta, "discard")):
            with self.subTest(gate=gate):
                gate.side_effect = Refusal("fixture gate refused")
                self.events.clear()
                with self.assertRaisesRegex(Refusal, "gate refused"):
                    self.run_move("cutover")
                self.assertFalse(self.live)
                self.assertFalse(list(self.scratch.glob("attempt-*")))
                self.assertNotIn(forbidden, self.events[:-1])
                gate.side_effect = None

    def test_durability_preflight_checks_local_override_and_server_settings(self):
        for sync, fsync, pages in (("on", "on", "on"), ("off", "on", "on"),
                                   ("on", "off", "on"), ("on", "on", "off")):
            with self.subTest(sync=sync, fsync=fsync, pages=pages):
                db = Mock()
                db.one.side_effect = [True, sync == fsync == pages == "on"]
                if sync == fsync == pages == "on":
                    require_isolated(db, "service")
                else:
                    with self.assertRaisesRegex(Refusal, "durable commits"):
                        require_isolated(db, "service")
                db.send.assert_called_once_with("SET LOCAL synchronous_commit=on;")
                query, = db.one.call_args.args
                for setting in ("synchronous_commit", "fsync", "full_page_writes"):
                    self.assertIn(f"current_setting('{setting}')='on'", query)

    def test_durability_preflight_propagates_error_setting_local_override(self):
        db = Mock()
        db.one.side_effect = [True, Refusal("PostgreSQL verification query failed")]
        with self.assertRaisesRegex(Refusal, "PostgreSQL verification query failed"):
            require_isolated(db, "service")
        db.send.assert_called_once_with("SET LOCAL synchronous_commit=on;")

    def test_preserved_directory_inventory_and_database_last_hash(self):
        config = {"root": str(self.preserved)}
        before = preserved_tree(config)
        managed = self.preserved / "empty"
        managed.mkdir(mode=0o700)
        after = preserved_tree(config)
        self.assertNotEqual(after, before)
        managed.chmod(0o755)
        self.assertNotEqual(preserved_tree(config), after)

        def walk(root, name):
            inventory = preserved_inventory(root, name)
            (self.preserved / name).write_bytes(b"changed during tree walk")
            return inventory

        before = preserved_tree(config)
        with patch("capture.preserved_inventory", side_effect=walk):
            self.assertNotEqual(preserved_tree(config), before)


def measurement(invocation, digest):
    return dict(invocation=invocation, phase="db_import", manifest_sha256=digest,
                digest=HEX, projection_reused=False)


def garage_probe(nonce):
    return {"bucketId": HEX, "key": probe_key(nonce),
            "versions": [{"size": len(nonce), "uploading": False, "aborted": False, "deleteMarker": False}]}


class IsolationChecks(Fixture):
    def test_bucket_creation_and_writer_inventory_are_exact(self):
        mover = {"accessKeyId": "mover", "permissions": {"write": True, "owner": True}}
        reader = {"accessKeyId": "reader", "permissions": {"write": False, "owner": False}}
        bucket = {"id": HEX, "globalAliases": ["fixture"], "keys": [mover, reader]}
        proof = {"created_bucket_id": HEX, "mover_access_key_id": "mover", "garage_bucket": bucket,
                 "garage_probe": garage_probe("current")}
        check_bucket_provision(proof, "fixture", "current")
        for keys in ([], [mover, mover], [mover, reader | {"permissions": {"write": False, "owner": True}}],
                     [mover, reader | {"permissions": {"write": True, "owner": False}}]):
            with self.subTest(keys=keys), self.assertRaisesRegex(Refusal, "another writer or owner"):
                check_bucket_provision(proof | {"garage_bucket": bucket | {"keys": keys}}, "fixture", "current")
        with self.assertRaisesRegex(Refusal, "not created"):
            check_bucket_provision(proof | {"created_bucket_id": "1" * 64}, "fixture", "current")
        with self.assertRaisesRegex(Refusal, "data plane probe"):
            check_bucket_provision(proof, "fixture", "wrong")
        with self.assertRaisesRegex(Refusal, "automatic lifecycle"):
            check_bucket_provision(proof | {"garage_bucket": bucket | {"lifecycleRules": [{"id": "expire"}]}},
                                   "fixture", "current")

    def test_paginated_bucket_inventory_requires_each_key_and_no_uploads(self):
        client = Mock()
        garage = Garage(DESTINATION, 10, client=client)
        pages = client.get_paginator.return_value.paginate
        pages.return_value = iter([{"Contents": [{"Key": "first"}]}, {"Contents": [{"Key": "second"}]}])
        client.list_multipart_uploads.return_value = {"IsTruncated": False}
        garage.require_inventory(("first", "second"))
        for observed, reason in ((["first", "other"], "unexpected"), (["first", "first"], "duplicate"),
                                 (["first"], "missing")):
            pages.return_value = [{"Contents": [{"Key": key} for key in observed]}]
            with self.subTest(observed=observed), self.assertRaisesRegex(Refusal, reason):
                garage.require_inventory(("first", "second"))
        pages.return_value = [{}]
        for uploads in ({"Uploads": [{}], "IsTruncated": False}, {"IsTruncated": True}):
            client.list_multipart_uploads.return_value = uploads
            with self.subTest(uploads=uploads), self.assertRaisesRegex(Refusal, "unfinished"):
                garage.require_empty()

    def test_owner_https_confirmation_receives_only_the_proof(self):
        profile = {"owner_confirmation_url": "https://signer.invalid/confirm"}
        proof = {"signature": [1], "statement": {"target_graph_digest": [2]}}
        with patch("confirmation.build_opener") as build:
            response = Mock(status=200)
            response.read.return_value = b'{"decision":true}'
            build.return_value.open.return_value.__enter__.return_value = response
            self.assertEqual(confirm_owner(profile, proof), {"decision": True})
            request, = build.return_value.open.call_args.args
            self.assertEqual((request.method, request.full_url, json.loads(request.data)),
                             ("POST", profile["owner_confirmation_url"], proof))
            self.assertEqual(request.header_items(), [("Content-type", "application/json")])
        with self.assertRaises(Refusal):
            confirm_owner({"owner_confirmation_url": "http://signer.invalid"}, proof)

    def test_synthetic_owner_signer_serves_exact_ssl_confirmation(self):
        owner, _, _ = key_pair(self.work, "test-owner")
        proof = {"statement": {"destination": DESTINATION, "target_graph_digest": [2]}, "signature": [1]}
        with signing_endpoint(self.work, owner) as endpoint:
            decision = confirm_owner(endpoint, proof)
        self.assertEqual(decision["statement"]["destination"], DESTINATION)
        self.assertEqual(len(decision["statement"]["verification_digest"]), 32)
        self.assertEqual(len(decision["signature"]), 64)
