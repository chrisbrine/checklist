"""Verify authority and replay changes independently of the promotion command."""

from copy import deepcopy
from types import SimpleNamespace
from unittest.mock import MagicMock, call, patch

from evidence import Refusal, canonical, sha
from postgres import projection_digest
from promotion_delta import compare_replay, validate_owner, verify_approval, verify_promotion
from test_verify import Fixture, HEX
from verify import require_current_graph


START = "2026-12-01T20:00:00Z"
PROMOTED = "2026-12-01T20:00:01Z"
END = "2026-12-01T20:00:02Z"
DEADLINE = "2026-12-31T20:00:01Z"


class PromotionDelta(Fixture):
    def test_projection_digest_uses_v8_and_decimal_part_sizes(self):
        destination = {"server": "fixture-server", "incarnation": "fixture-target", "build": "ab" * 32}
        bundle = SimpleNamespace(
            manifest_sha="cd" * 32,
            manifest={"source_snapshot_id": "ef" * 32, "sqlite_event_high_water": "9007199254740993"},
            files={
                "records/fixture.ndjson": {"sha256": "34" * 32, "record_count": 3, "bytes": 200},
                "managed/fixture": {"sha256": "12" * 32, "record_count": 0, "bytes": "9007199254740993"},
            },
        )
        basis = [
            "checklist-move-projection-v9", destination | {"build": [0xab] * 32},
            [0xcd] * 32, [0xef] * 32, "9007199254740993",
            [["managed/fixture", [0x12] * 32, "0", "9007199254740993"],
             ["records/fixture.ndjson", [0x34] * 32, "3", "200"]],
        ]
        self.assertEqual(projection_digest(bundle, destination), sha(canonical(basis)))

    def owner(self):
        key = "04" + "01" * 64
        recovery = "04" + "02" * 64
        profile = {"device": "owner-device", "principal": "owner", "signing_key": key, "recovery_key": recovery}
        approval = {"owner_device": "owner-device", "owner_generation": 1}
        rows = [[["owner-device", "owner", "owner_device", 1, key, None, None]],
                [["owner-device", 1, "owner_signing", key, sha(bytes.fromhex(key)), None]],
                [[True, "owner", recovery, True]]]
        return profile, approval, rows

    def test_exact_owner_binding_and_signing_key_delta(self):
        owner, approval, rows = self.owner()
        validate_owner(rows, owner, approval)
        for table, index, value in [(0, 0, "unexpected-device"), (0, 1, "different-owner"),
                                     (0, 2, "machine"), (0, 3, True), (0, 4, "04" + "02"*64),
                                     (0, 5, "label"), (0, 6, END), (1, 2, "owner_transport"),
                                     (1, 4, HEX), (1, 5, END), (2, 0, 1), (2, 2, HEX), (2, 3, False)]:
            with self.subTest(table=table, field=index):
                changed = deepcopy(rows)
                changed[table][0][index] = value
                with self.assertRaises(Refusal):
                    validate_owner(changed, owner, approval)
        for table in (0, 1, 2):
            changed = deepcopy(rows)
            changed[table].append(changed[table][0])
            with self.assertRaises(Refusal):
                validate_owner(changed, owner, approval)

    def test_approval_binds_destination_and_exact_signed_proof_without_a_clock_read(self):
        statement = {"destination": {"incarnation": "current"}, "manifest_digest": HEX,
                     "projected_digest": [1] * 32, "target_graph_digest": [2] * 32}
        proof = {"statement": statement, "signature": [1]}
        result = {"promotion_proof": proof}
        decision = {"destination": statement["destination"],
                    "verification_digest": list(bytes.fromhex(sha(canonical(proof)))),
                    "expires_at": "2000-01-01T00:00:00Z"}
        approval = {"statement": decision}
        with patch("promotion_delta.postgres") as postgres:
            verify_approval(result, approval)
            wrong_destination = {"statement": decision | {"destination": {"incarnation": "prior"}}}
            with self.assertRaises(Refusal):
                verify_approval(result, wrong_destination)
            for field in ("manifest_digest", "projected_digest", "target_graph_digest"):
                changed = proof | {"statement": statement | {field: "different"}}
                with self.subTest(field=field), self.assertRaises(Refusal):
                    verify_approval({"promotion_proof": changed}, approval)
            postgres.assert_not_called()

    def test_replay_delta_checks_both_relations_and_preserves_every_other_column(self):
        before = {"commands": [[HEX, None, True], ["preserved", START, False]],
                  "operations": [[HEX, "infinity", True], ["preserved", None, False]]}
        actual = {"commands": [[HEX, DEADLINE, False], ["preserved", START, False]],
                  "operations": [[HEX, DEADLINE, False], ["preserved", None, False]]}
        with patch("promotion_delta.replay_rows", side_effect=lambda _db, table: iter(deepcopy(actual[table]))):
            compare_replay(None, before, PROMOTED)
            for table in before:
                saved = actual[table]
                for change in ([[HEX, START, False], saved[1]], [["modified", DEADLINE, False], saved[1]],
                               [saved[0], ["preserved", END, False]], [saved[0]]):
                    with self.subTest(table=table, change=change):
                        actual[table] = change
                        with self.assertRaises(Refusal):
                            compare_replay(None, before, PROMOTED)
                actual[table] = saved

    def test_promotion_binds_exact_evidence_run_and_no_effects(self):
        profile, approval, owner = self.owner()
        approval = {"statement": approval, "signature": [2]}
        proof = {"statement": {"graph": HEX}, "signature": [1]}
        before = {"mode": "read_only", "promoted": False, "approved": False, "verification_run": "current",
                  "semantic_write_seen": False, "external_effect_admitted": False, "reserved_bytes": "3"}
        result = {"promotion_proof": proof, "target": {"journal": before}}
        earlier_commit = "2026-12-01T19:59:59Z"
        expected = before | {"mode": "writable", "promoted_at": earlier_commit, "promoted": True, "approved": True,
                             "approved_evidence": sha(canonical([proof, approval]))}
        for changed in ({}, {"promoted_at": None}, {"verification_run": "different"}, {"approved_evidence": HEX},
                        {"semantic_write_seen": True}, {"external_effect_admitted": True}, {"reserved_bytes": "4"}):
            with self.subTest(changed=changed), patch("promotion_delta.postgres") as postgres:
                db = postgres.return_value.__enter__.return_value
                db.one.return_value = expected | changed
                config = {"owner": profile, "schema_acl_sha256": HEX, "service_role": "service"}
                with (patch("promotion_delta.verify_empty_state"), patch("promotion_delta.owner_rows", return_value=owner),
                      patch("promotion_delta.compare_replay") as replay,
                      patch("promotion_delta.acl_digest", return_value=HEX) as acl,
                      patch("promotion_delta.service_read") as read):
                    order = MagicMock()
                    for name, method in (("replay", replay), ("acl", acl), ("read", read)):
                        order.attach_mock(method, name)
                    if changed:
                        with self.assertRaises(Refusal):
                            verify_promotion(config, result, approval, {})
                        self.assertFalse(order.mock_calls)
                    else:
                        self.assertEqual(verify_promotion(config, result, approval, {})["promoted_at"],
                                         earlier_commit)
                        self.assertEqual(order.mock_calls, [call.replay(db, {}, earlier_commit), call.acl(db),
                                                           call.read(db, "service")])
                db.one.assert_called_once()

    def test_final_graph_and_replay_rows_use_one_snapshot(self):
        snapshot, calls = MagicMock(), MagicMock()
        rows = {"commands": [[HEX, None, True]], "operations": [[HEX, "infinity", True]]}
        db = snapshot.__enter__.return_value
        calls.attach_mock(snapshot, "snapshot")
        with (patch("verify.postgres", return_value=snapshot) as postgres,
              patch("verify.verify_definitions", return_value=HEX),
              patch("verify.database_graph", return_value=HEX) as graph,
              patch("verify.read_replay", return_value=rows) as replay):
            calls.attach_mock(graph, "graph")
            calls.attach_mock(replay, "replay")
            self.assertEqual(require_current_graph({"schema_acl_sha256": HEX}, HEX), rows)
            postgres.assert_called_once_with()
            self.assertEqual(calls.mock_calls, [call.snapshot.__enter__(), call.graph(db, HEX), call.replay(db),
                                                call.snapshot.__exit__(None, None, None)])
            replay.reset_mock()
            with self.assertRaisesRegex(Refusal, "graph changed"):
                require_current_graph({"schema_acl_sha256": HEX}, "different")
            replay.assert_not_called()
