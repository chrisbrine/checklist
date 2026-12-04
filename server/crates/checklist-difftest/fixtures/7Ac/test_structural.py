"""Generated comparison, schema, and derived references checks."""

from contextlib import closing
from pathlib import Path
import re
import sqlite3
from types import SimpleNamespace
from unittest.mock import patch

import test_verify as base
from capture import uuid_text
from derived import VIEW_READS
from evidence import Refusal, canonical, decode, exact
from projections import Ledger
from record_contract import flag, target_column, time, wire_integer
from schema_audit import catalog_definitions, check_definitions


class ExactValues(base.Fixture):
    def test_exact_type_and_precision_matrix(self):
        values = (None, False, True, 0, 1, "1", 9007199254740993, "9007199254740993",
                  decode("0.123456789012345678901"), decode("0.123456789012345678902"),
                  b"a", "a", {"value": None}, {}, [1, 2], [2, 1], [1, 1, 2])
        for actual in values:
            for expected in values:
                with self.subTest(actual=actual, expected=expected):
                    if actual is expected:
                        self.assertTrue(exact(actual, expected))
                    else:
                        self.assertFalse(exact(actual, expected))
        self.assertTrue(exact(decode("1e0"), 1))
        self.assertTrue(exact({"a": 1, "b": 2}, {"b": 2, "a": 1}))

    def test_explicit_conversion_rules_accept_only_their_input_format(self):
        stamp_ = "2026-12-02T18:00:01.123456+00:00"
        for spelling in ("2026-12-02T10:00:01.123456-08:00", "2026-12-02T18:00:01.123456Z"):
            self.assertEqual(time(spelling), stamp_)
            self.assertFalse(exact(spelling, stamp_))
        for spelling in ("2026-12-02T18:00:01.1234567Z", "2026-12-02T18:00:01", "2026-12-02 18:00:01Z"):
            with self.assertRaises(Refusal):
                time(spelling)
        self.assertEqual(target_column("digest", "\\x" + base.HEX), base.HEX)
        for spelling in (base.HEX, "\\x" + "A" * 64, "\\x" + "1" * 63):
            with self.assertRaises(Refusal):
                target_column("digest", spelling)
        self.assertEqual(wire_integer("9007199254740993"), 9007199254740993)
        for spelling in ("09007199254740993", " 9007199254740993", "1e1", "+1", True, decode("1.1")):
            with self.assertRaises(Refusal):
                wire_integer(spelling)
        self.assertTrue(flag({"archived": True}, "archived"))
        self.assertFalse(flag({"archived": None}, "archived"))
        self.assertFalse(flag({}, "archived"))
        for spelling in (1, "true", [], {}):
            with self.assertRaises(Refusal):
                flag({"archived": spelling}, "archived")
        ident = "00000000-0000-4000-8000-0000000000af"
        self.assertEqual(uuid_text(ident.upper()), ident)
        for spelling in (ident.replace("-", ""), "{" + ident + "}"):
            with self.assertRaises(Refusal):
                uuid_text(spelling)

    def test_legacy_generation_remains_opaque_text(self):
        from generations import Generations

        generations = Generations()
        generations.add("fixture", "1")
        generations.add("fixture", "01")
        generations.finish()
        self.assertNotEqual(generations.lookup("fixture", "1"), generations.lookup("fixture", "01"))
        with self.assertRaises(Refusal):
            generations.add("fixture", 1)

    def test_inline_json_type_mutations_remain_visible(self):
        bundle = type("BundleProof", (), {"manifest": {"managed_inventory": []}})()
        layout = base.ledger_layout("events")
        inline = {"wide": "9007199254740993", "present": None, "count": 1,
                  "fraction": decode("0.123456789012345678901"), "order": [1, 2]}
        mutations = {"wide": 9007199254740993, "count": True,
                     "fraction": decode("0.123456789012345678902"), "order": [2, 1]}
        for changed in ({key: value for key, value in inline.items() if key != "present"},
                        *(inline | {key: value} for key, value in mutations.items()), inline):
            with self.subTest(changed=changed), closing(Ledger(":memory:", bundle)) as ledger:
                raw = {"seq": 1, "id": "fixture", "project_id": None, "entity_id": None,
                       "visibility": "owner", "visibility_key": None, "payload": changed}
                fields = {"seq": 1, "id": "fixture", "project_id": None, "entity_id": None,
                          "_known_event": False, "_body": base.sha(canonical(inline))}
                ledger.row("events", "events", fields)
                if changed is inline:
                    ledger.match("events", layout, raw)
                else:
                    with self.assertRaisesRegex(Refusal, "_body"):
                        ledger.match("events", layout, raw)

    def test_imported_sessions_have_no_conversation_proof(self):
        bundle = SimpleNamespace(manifest={"managed_inventory": []})
        row = dict(id="legacy-session", state="fenced", machine_id=None, parent_session_id=None, principal=None,
                   reported_conversation_uuid=None, conversation_proof_location=None, reported_uuid_collision=None)
        mutations = {
            "reported_conversation_uuid": "00000000-0000-4000-8000-000000000001",
            "conversation_proof_location": "null",
            "reported_uuid_collision": "{}",
        }
        with closing(Ledger(":memory:", bundle)) as ledger:
            ledger.row("sessions", "session", {"id": row["id"], "state": row["state"]})

            def verify(candidate):
                def rows(sql):
                    self.assertIn("r.conversation_proof_location::text", sql)
                    self.assertIn("r.reported_uuid_collision::text", sql)
                    return (candidate,)
                ledger.verify_table(SimpleNamespace(rows=rows), "sessions")

            for field, value in mutations.items():
                with self.subTest(field=field), self.assertRaisesRegex(Refusal, f"unexpected {field}"):
                    verify(row | {field: value})
            verify(row)


class DerivedDefinitions(base.Fixture):
    def test_every_catalog_definition_has_a_rule_and_detects_drift(self):
        root = Path(__file__).resolve().parents[3]
        migrations = root / "checklist-store-core/migrations"
        reference = decode((root / "checklist-difftest/src/move_verify/schema_definitions.json").read_bytes())
        pattern = r"(?im)^CREATE (?:OR REPLACE )?(FUNCTION|AGGREGATE|VIEW|MATERIALIZED VIEW) (?:checklist[.])?(\w+)"
        seen = {(kind.lower() if "VIEW" not in kind else "view", name)
                for path in migrations.glob("*.sql") for kind, name in re.findall(pattern, path.read_text())}
        routines = {("routine", name) for kind, name in seen if kind != "view"}
        views = {("view", name) for kind, name in seen if kind == "view"}
        declared = {tuple(key.split("(")[0].split(":", 1)) for key in reference
                    if key.startswith(("view:", "routine:"))}
        self.assertEqual(declared, routines | views)
        from reader_inventory import inventory
        self.assertEqual(inventory(root, reference),
                         decode(Path(__file__).with_name("schema_readers.json").read_bytes()))
        check_definitions(reference, reference, VIEW_READS)
        representatives = {}
        for name in reference:
            representatives.setdefault(name.split(":", 1)[0], name)
        representatives["enabled media trigger"] = "trigger:media_records.media_terminal_sync_link"
        representatives["proof routine"] = "routine:agents_conversation_proof_location()"
        representatives["proof index"] = "index:sessions.sessions_live_reported_claude_uuid"
        representatives["proof projection trigger"] = "trigger:agents_roster_sessions.agents_conversation_proof_location"
        representatives["proof refresh trigger"] = "trigger:sessions.agents_conversation_proof_changed"
        for name in representatives.values():
            self.assertIn(name, reference)
            for mutation in ({key: value for key, value in reference.items() if key != name},
                             reference | {name: "changed"}):
                with self.subTest(name=name), self.assertRaises(Refusal):
                    check_definitions(mutation, reference, VIEW_READS)
        with self.assertRaisesRegex(Refusal, "view requires a result rule"):
            check_definitions(reference | {"view:unregistered": base.HEX}, reference, VIEW_READS)
        for kind in ("routine", "policy", "index", "constraint", "table", "sequence", "default", "trigger", "rule"):
            with self.subTest(extra=kind), self.assertRaisesRegex(Refusal, "target schema definition differs"):
                check_definitions(reference | {kind + ":unexpected": base.HEX}, reference, VIEW_READS)
        with self.assertRaisesRegex(Refusal, "object kind requires a rule"):
            catalog_definitions([("unsupported", "custom type", ["anything"])])
        normalized = {key.replace("events_2030_01", "events_2040_02"): value for key, value in reference.items()}
        check_definitions(normalized, reference, VIEW_READS)
        parts = [key for key in normalized if "events_2040_02" in key]
        self.assertTrue(parts)
        for key in parts:
            with self.subTest(partition=key), self.assertRaisesRegex(Refusal, "events_2040_02"):
                check_definitions(normalized | {key: "changed"}, reference, VIEW_READS)
        table = "events_2040_02"
        key = "index:" + table + "." + table + "_idx"
        good = catalog_definitions([("index", key.removeprefix("index:"), "ON checklist." + table)])
        wrong = catalog_definitions([("index", key.removeprefix("index:"), "ON checklist.events_2030_01")])
        self.assertNotEqual(good[key], wrong[key])

    def test_all_literal_reference_kinds_require_their_exact_edges(self):
        tokens = {
            "epic": "epic-fixture", "event": "event-fixture", "attachment": "attachment-fixture",
            "object": "00000000-0000-4000-8000-000000000055", "object-key": "projects/p/fixture/blob",
            "media": "media-target-fixture", "future literal": "future-target",
        }
        bundle = type("BundleProof", (), {"manifest": {"managed_inventory": []}})()
        for kind, token in tokens.items():
            with self.subTest(kind=kind), closing(Ledger(":memory:", bundle)) as ledger:
                ledger.tables = {"epic_incoming_refs", "epic_unproven_sources"}
                ledger.expected_epic_trigger(
                    "tickets", {"id": "source", "project_id": "p", "nested": [{token: "edge"}]},
                    {"_epic_bytes": 123},
                )
                class Destination:
                    def rows(self, sql):
                        rows = (decode(row) for row, in ledger.db.execute(
                            "SELECT fields FROM expected WHERE kind='epic_incoming_refs'"
                        ))
                        if "FROM checklist.epic_incoming_refs" in sql:
                            return (row for row in rows if row["target"] != token)
                        return ()
                with self.assertRaisesRegex(Refusal, "destination is missing projected rows"):
                    ledger.verify(Destination())

    def test_catalog_definition_compares_body_options_and_columns(self):
        rows = [("view", "v", ["v", None, "SELECT NULL AS x;", [["x", "text", None]]]),
                ("routine", "f()", ["f", "CREATE FUNCTION definition"])]
        original = catalog_definitions(rows)
        for index, (_, _, fields) in enumerate(rows):
            for column in range(len(fields)):
                changed = rows.copy()
                kind, name, replacement = changed[index]
                replacement = replacement.copy()
                replacement[column] = "changed"
                changed[index] = kind, name, replacement
                self.assertNotEqual(catalog_definitions(changed), original)
