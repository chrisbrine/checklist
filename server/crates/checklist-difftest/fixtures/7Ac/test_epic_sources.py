"""CL-706: the Epic proof that import records for each source family."""

from contextlib import closing
from pathlib import Path
from types import SimpleNamespace
import tempfile
import unittest

from epic_references import source_status, token_digest
from evidence import Refusal
from projections import Ledger


def source_line(family, ident, status, **fields):
    data = {"id": ident, "project_id": "p", "revision": 1} | fields
    return {"key": [ident], "revision": 1, "source_ordinal": None, "source_epic_payload": status,
            "disposition": "retained", "body": {"project_id": "p", "data": data}}


class EpicSources(unittest.TestCase):
    def test_storage_job_families_drop_only_the_size_attestation(self):
        for family in ("storage_job", "cleanup_job"):
            oversized = source_line(family, "job", "payload_too_large")
            self.assertEqual(source_status(family, oversized), "valid")
            invalid = source_line(family, "job", "invalid_payload")
            self.assertEqual(source_status(family, invalid), "invalid_payload")
        review = source_line("review", "review", "payload_too_large")
        self.assertEqual(source_status("review", review), "payload_too_large")

    def test_oversized_storage_job_indexes_its_epics_without_an_unproven_row(self):
        proof = SimpleNamespace(manifest={"managed_inventory": []})
        with tempfile.TemporaryDirectory() as work:
            with closing(Ledger(Path(work) / "ledger.sqlite", proof, epic_ids=["epic"])) as ledger:
                job = source_line("storage_job", "big-job", "payload_too_large", kind="ticket_object_delete",
                                  state="completed", objects=[], note="epic")
                ledger.expect("records", "storage_job", job)
                with self.assertRaisesRegex(Refusal, "missing verified epic_unproven_sources"):
                    ledger.expected_row("epic_unproven_sources", "record", "big-job", "p")
                rows = iter([("record", "big-job", "p", 1, token_digest(["epic"]))])
                count, _ = ledger.epic_references.verify(SimpleNamespace(rows=lambda _: rows))
                self.assertEqual(count, 1)


if __name__ == "__main__":
    unittest.main()
