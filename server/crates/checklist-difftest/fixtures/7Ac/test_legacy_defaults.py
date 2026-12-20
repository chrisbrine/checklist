"""Missing legacy values and explicit nulls have distinct projection semantics."""

from contextlib import closing
import unittest

from evidence import Refusal, canonical, sha
from projections import Ledger
from record_contract import ROUTES, source_row, transformed
from test_verify import record


def row(family, data):
    route = ROUTES[family]
    return transformed(route, data, source_row(route, "record", "fixture-project", 1, 1, data))


class LegacyDefaults(unittest.TestCase):
    def test_project_uses_legacy_defaults_only_for_absent_fields(self):
        expected = dict.fromkeys(("policy_revision", "taxonomy_revision", "settings_revision", "context_revision",
                                  "next_ticket_number", "next_epic_number", "next_triage_number"), 1)
        expected.update(key_prefix="TASK", archived=False, agent_rule_changes="allowed",
                        closed_days=15, closed_purge_enabled=True, done_evidence_enabled=True)
        derived = row("project", {})
        self.assertEqual({key: derived[key] for key in expected}, expected)
        for field in ("policy_revision", "taxonomy_revision", "settings_revision", "context_revision",
                      "next_number", "next_epic_number", "next_triage_number"):
            column = "next_ticket_number" if field == "next_number" else field
            self.assertEqual(row("project", {field: 7})[column], 7)
            for value in (None, 0, -1):
                with self.subTest(field=field, value=value), self.assertRaises(Refusal):
                    row("project", {field: value})

    def test_cleanup_and_policy_keep_explicit_values_and_refuse_nulls(self):
        cleanup = {"closed_days": 91, "closed_purge_enabled": False, "done_evidence_enabled": False}
        derived = row("project", {"ticket_cleanup": cleanup, "policy": {"agent_rule_changes": "owner_only"}})
        self.assertEqual({key: derived[key] for key in cleanup}, cleanup)
        self.assertEqual(derived["agent_rule_changes"], "owner_only")
        for invalid in ({"ticket_cleanup": None}, {"ticket_cleanup": {}},
                        {"ticket_cleanup": cleanup | {"unknown": True}}, {"policy": None},
                        {"policy": {"agent_rule_changes": None}}, {"key_prefix": None},
                        *({"ticket_cleanup": cleanup | {"closed_days": value}} for value in (None, "15", 0, 36501)),
                        *({"ticket_cleanup": cleanup | {flag: None}} for flag in cleanup if flag != "closed_days")):
            with self.subTest(invalid=invalid), self.assertRaises(Refusal):
                row("project", invalid)

    def test_group_counters_advance_over_existing_keys(self):
        stub = type("BundleProof", (), {"manifest": {"managed_inventory": []}})()
        with closing(Ledger(":memory:", stub)) as ledger:
            ledger.expect("records", "project", record("project", "fixture-project", {"name": "Synthetic"}))
            for family, key, ident in (("epic", "OLD-e+23", "e1"), ("epic", "OLD-E8", "e2"),
                                       ("triage", "NEW-T4", "t")):
                ledger.expect("records", "group", record("group", ident, {"kind": family, "key": key}))
            ledger.complete()
            projected = ledger.expected_row("projects", "fixture-project")
            self.assertEqual((projected["next_epic_number"], projected["next_triage_number"]), (24, 5))

    def test_record_defaults_preserve_explicit_values(self):
        for family in ("status", "tag"):
            with self.subTest(family=family):
                self.assertEqual(row(family, {})["sort_order"], 0)
                self.assertEqual(row(family, {"sort_order": -3})["sort_order"], -3)
                with self.assertRaises(Refusal):
                    row(family, {"sort_order": None})
        self.assertEqual(row("relation", {})["state"], "active")
        self.assertEqual(row("relation", {"state": "retired"})["state"], "retired")
        with self.assertRaises(Refusal):
            row("relation", {"state": None})
        self.assertEqual(row("message", {})["kind"], "note")
        self.assertEqual(row("message", {"kind": "decision"})["kind"], "decision")
        with self.assertRaises(Refusal):
            row("message", {"kind": None})
        for family, flags in (("project", ("archived",)), ("status", ("retired",)), ("tag", ("retired",)),
                              ("attachment", ("keep_original", "unlinked")),
                              ("message", ("requires_action", "pickup_pending")),
                              ("conversation", ("owner_participant",))):
            for flag in flags:
                with self.subTest(family=family, flag=flag):
                    self.assertIs(row(family, {})[flag], False)
                    self.assertIs(row(family, {flag: True})[flag], True)
                    for invalid in (None, "true"):
                        with self.assertRaises(Refusal):
                            row(family, {flag: invalid})

    def test_request_state_defaults_to_pending(self):
        stub = type("BundleProof", (), {"manifest": {"managed_inventory": []}})()
        with closing(Ledger(":memory:", stub)) as ledger:
            for ident, data, expected in (("old", {}, "pending"), ("new", {"state": "answered"}, "answered")):
                ledger.record_ready("request", record("request", ident, {"requester": "human_ui"} | data))
                projected = ledger.expected_row("human_requests", "fixture-project", ident)
                self.assertEqual((projected["state"], projected["form_revision"]), (expected, 1))
            with self.assertRaises(Refusal):
                ledger.record_ready("request", record("request", "invalid", {"requester": "human_ui", "state": None}))

    def test_review_request_uses_the_exact_manifest_instant_only_when_omitted(self):
        stub = type("BundleProof", (), {"manifest": {"managed_inventory": []}})()
        with closing(Ledger(":memory:", stub)) as ledger:
            source = {"task_id": "ticket", "manifest_id": "manifest", "gate": "check", "state": "queued"}
            ledger.expect("records", "review_request", record("review_request", "auto", source))
            created = "2026-12-04T12:00:00Z"
            ledger.record_ready("manifest", record("manifest", "manifest", {"task_id": "ticket", "created_at": created}))
            ledger.complete()
            auto = ledger.expected_row("review_requests", "fixture-project", "auto")
            self.assertEqual(auto["created_at"], "2026-12-04T12:00:00.000000+00:00")
            manual = source | {"created_at": "2026-12-04T13:00:00Z"}
            ledger.record_ready("review_request", record("review_request", "manual", manual))
            manual = ledger.expected_row("review_requests", "fixture-project", "manual")
            self.assertEqual(manual["created_at"], "2026-12-04T13:00:00.000000+00:00")
            for invalid in ({"created_at": None}, {"task_id": "other"}, {"manifest_id": "other"}):
                with self.subTest(invalid=invalid), self.assertRaises(Refusal):
                    ledger.record_ready("review_request", record("review_request", "bad", source | invalid))

    def test_expired_reader_holds_retain_only_scoped_attachment_links(self):
        stub = type("BundleProof", (), {"manifest": {"managed_inventory": []}})()
        with closing(Ledger(":memory:", stub)) as ledger:
            cases = (
                ("bound", "existing", "released", "existing"),
                ("old-released", "missing", "released", None),
                ("old-active", "missing", "active", None),
            )
            for ident, attachment, state, _ in cases:
                ledger.expect("records", "storage_hold",
                              record("storage_hold", ident, {"kind": "reader", "attachment_id": attachment, "state": state}))
            ledger.record_ready("attachment", record("attachment", "existing", {"mode": "external", "availability": "available"}))
            ledger.complete()
            for ident, attachment, state, target in cases:
                projected = ledger.expected_row("storage_holds", ident)
                self.assertEqual((projected["attachment_id"], projected["state"]), (target, "expired"))
                data = {"kind": "reader", "attachment_id": attachment, "state": state}
                self.assertEqual(projected["_body"], sha(canonical(record("storage_hold", ident, data)["body"]["data"])))

    def test_ticket_and_group_defaults_respect_tombstones_and_nulls(self):
        stub = type("BundleProof", (), {"manifest": {"managed_inventory": []}})()
        with closing(Ledger(":memory:", stub)) as ledger:
            for ident, data, expected in (
                ("live", {}, ("draft", "work", "normal")),
                ("explicit-null", {"kind": None, "priority": None}, ("draft", "work", "normal")),
                ("ready", {"readiness": "ready", "kind": "bug", "priority": "high"}, ("ready", "bug", "high")),
                ("purged", {"purged": True}, (None, None, None)),
                ("purged-null", {"purged": True, "kind": None, "priority": None}, (None, None, None)),
            ):
                ledger.record_ready("task", record("task", ident, data))
                projected = ledger.expected_row("tickets", "fixture-project", ident)
                self.assertEqual((projected["readiness"], projected["kind"], projected["priority"]), expected)
            for field in ("readiness", "archived", "trashed", "purged"):
                with self.subTest(field=field), self.assertRaises(Refusal):
                    ledger.record_ready("task", record("task", "invalid", {field: None}))
            for field in ("kind", "priority"):
                with self.subTest(field=field), self.assertRaises(Refusal):
                    ledger.record_ready("task", record("task", "invalid-type", {field: 123}))
            ledger.record_ready("group", record("group", "epic", {"kind": "epic"}))
            self.assertIs(ledger.expected_row("epics", "fixture-project", "epic")["archived"], False)
            with self.assertRaises(Refusal):
                ledger.record_ready("group", record("group", "invalid", {"kind": "epic", "archived": None}))
