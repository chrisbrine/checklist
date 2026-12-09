"""Independent 7Ac checks for scoped object edges and their historical exclusions."""

from pathlib import Path
from types import SimpleNamespace
import subprocess

from evidence import Refusal, canonical, decode, sha
from garage import verify_references
from projections import Ledger
from target_checks import EMPTY_RELATIONS, FRESH_SEQUENCES, verify_empty_state
from test_verify import Fixture, HEX


class ObjectReferences(Fixture):
    def ledger(self):
        generator = Path(__file__).resolve().parent.parent / "7Ab" / "make_projection.py"
        fixture = self.work / "object-references"
        subprocess.run(["python3", "-B", str(generator), str(fixture), "object-references"],
                       check=True, capture_output=True, timeout=30)
        root = fixture / "bundle"
        encoded = (root / "manifest.json").read_bytes()
        manifest = decode(encoded)
        bundle = SimpleNamespace(manifest=manifest, manifest_sha=sha(encoded),
                                 files={entry["path"]: entry for entry in manifest["files"]})
        ledger = Ledger(self.work / "projection.sqlite", bundle, "00000000-0000-4000-8000-0000000000aa")
        self.addCleanup(ledger.close)
        for family in manifest["families"]:
            if family["table"] == "records" and family["path"] is not None:
                for line in (root / family["path"]).read_bytes().splitlines():
                    ledger.expect(family["table"], family["label"], decode(line))
        return ledger

    def test_each_media_version_edge_is_required_at_exact_scope(self):
        ledger = self.ledger()
        ledger.complete()
        project, ticket = "fictional-project", "fictional-ticket"
        ident = ledger.original_objects[project, "fictional-attachment"][0]
        captured = ledger.bundle.manifest["captured_at"]
        links = ledger.object_links
        primary = [([obj, family, ref, rep], [True, scope, task], captured)
                   for obj, scope, task, _, family, ref, rep, *_ in links.values()]
        historical = [([ident, family, ref, "original"], [False, project, ticket], captured)
                      for family, ref in (("manifest", "ref-work-manifest"), ("request", "fictional-request"),
                                          ("request_response", "fictional-answer"))]
        media = [([ident, family, ref, "original"], [active, project, ticket], captured)
                 for family, ref, active in (
                     ("media_candidate", "ref-candidate", True),
                     ("media_intake_row", "ref-row", True),
                     ("media_item_target", "ref-target", True),
                     ("media_intake", "ref-intake", False),
                     ("media_owner_decision", "ref-decision", False),
                     ("media_round_manifest", "ref-manifest", False),
                 )]
        rows = lambda values: SimpleNamespace(rows=lambda _query: iter(values))
        self.assertEqual(len(verify_references(rows(primary + historical + media), links, ledger)), 12)
        for index, (edge, scope, _) in enumerate(primary + historical + media):
            changed = primary + historical + media
            changed[index] = (edge, scope, "2026-12-01T20:01:00Z")
            with self.subTest(edge=edge), self.assertRaisesRegex(Refusal, "references differ"):
                verify_references(rows(changed), links, ledger)
        for index, (ref, scope, linked) in enumerate(media):
            other = primary + historical + media[:index] + media[index + 1:]
            for change in ([], [(ref, [scope[0], project, "foreign-ticket"], linked)],
                           [(ref, [not scope[0], project, ticket], linked)],
                           [([primary[1][0][0], *ref[1:]], scope, linked)]):
                with self.subTest(family=ref[1], change=change), self.assertRaisesRegex(Refusal, "references differ"):
                    verify_references(rows(other + change), links, ledger)
        with self.assertRaisesRegex(Refusal, "duplicate object reference"):
            verify_references(rows(primary + historical + media + media[:1]), links, ledger)

    def test_manifest_and_request_artifacts_use_exact_ticket_and_digest(self):
        ledger = self.ledger()
        projection = ledger.object_projection
        project, ticket, attachment = "fictional-project", "fictional-ticket", "fictional-attachment"
        original = ledger.original_objects[project, attachment]
        ident, digest = original[0], original[8]
        artifact = dict(artifact_id=attachment, sha256=digest)
        acceptance = dict(attachment_id=attachment, sha256=digest)
        manifest_cases = [
            dict(artifact_refs=[artifact]),
            dict(acceptance_evidence=[dict(evidence_refs=[acceptance | {"kind": "attachment"}])]),
            dict(acceptance_evidence=[dict(evidence_refs=[acceptance | {"kind": "check_runner_report"}])]),
        ]
        for index, evidence in enumerate(manifest_cases):
            source = f"manifest-case-{index}"
            projection.manifest_artifacts(project, source, dict(task_id=ticket, evidence=evidence))
            self.assertEqual(projection.extra_edges[ident, "manifest", source, "original"], [False, project, ticket])
            projection.manifest_artifacts(project, source + "-other", dict(task_id="other-ticket", evidence=evidence))
            self.assertNotIn((ident, "manifest", source + "-other", "original"), projection.extra_edges)
        for response in (dict(id="file-response", files=[dict(mode="managed", artifact_refs=[artifact])]),
                         dict(id="image-response", inspected_images=[artifact])):
            projection.request_artifacts(project, "request-case", dict(task_id=ticket, target_attachment_id=attachment,
                                                                       target_sha256=digest, responses=[response]))
            self.assertEqual(projection.extra_edges[ident, "request_response", response["id"], "original"],
                             [False, project, ticket])
        self.assertEqual(projection.extra_edges[ident, "request", "request-case", "original"], [False, project, ticket])
        projection.request_artifacts(project, "different-digest", dict(task_id=ticket, target_attachment_id=attachment,
                                                                       target_sha256=HEX))
        self.assertNotIn((ident, "request", "different-digest", "original"), projection.extra_edges)
        ledger.complete()
        self.assertEqual(ledger.expected_row("human_requests", project, "fictional-request")["target_digest"], digest)

    def test_unavailable_media_bytes_and_mismatched_cleanup_item_stay_unlinked(self):
        ledger = self.ledger()
        reference = ledger.object_projection
        preview_record, = ledger.cleanup_previews
        ledger.complete()
        owner = "fictional-attachment"
        project = "fictional-project"
        original = ledger.original_objects[project, owner]
        self.assertEqual(reference.slot(project, dict(attachment_id=owner, sha256=HEX, size=original[7])), set())
        self.assertEqual(reference.slot("other-project", dict(attachment_id=owner, sha256=original[8],
                                                               size=original[7])), set())
        self.assertEqual(ledger.expected_row("storage_holds", "ref-hold")["object_id"], original[0])
        self.assertEqual(ledger.expected_row("storage_job_items", "ref-cleanup", "originals", 0)["object_id"], original[0])
        self.assertIsNone(ledger.expected_row("storage_job_items", "ref-cleanup", "originals", 1)["object_id"])
        preview, = [link[0] for link in ledger.object_links.values() if link[6] == "preview"]
        self.assertEqual(ledger.expected_row("storage_job_items", "ref-preview-job", "objects", 0)["object_id"], preview)
        self.assertEqual(ledger.expected_row("cleanup_previews", project, "ref-cleanup-preview")["_body"],
                         sha(canonical(preview_record["body"]["data"])))

    def test_media_lineage_refuses_target_revision_item_and_intake_substitution(self):
        ledger = self.ledger()
        projection = ledger.object_projection
        project = "fictional-project"
        member = dict(item_id="ref-item", target_id="ref-target", target_revision=1)
        for change in (dict(target_revision=2), dict(item_id="other-item"), dict(review_basis_signature=HEX),
                       dict(candidate_ids=["foreign-candidate"])):
            with self.subTest(change=change), self.assertRaisesRegex(Refusal, "media target"):
                projection.observed_target(project, member | change)
        with self.assertRaisesRegex(Refusal, "media intake row owner differs"):
            projection.intake(project, "foreign-intake", {"row_ids": ["ref-row"]})
        _, row = projection.load("media_intake_row", project, "ref-row")
        with self.assertRaisesRegex(Refusal, "media intake slot proof differs"):
            projection.intake_row(project, row | {"sha256": HEX})

    def test_every_destination_only_relation_starts_empty(self):
        tables = sorted(EMPTY_RELATIONS)
        observed = []
        empty = [False] * len(tables)
        def db(values, changed=None, allocator=None):
            return SimpleNamespace(one=lambda query: observed.append(query) or
                                   ((allocator if query.endswith(f".{changed}") else ["1", False])
                                    if "last_value" in query else values))
        verify_empty_state(db(empty))
        for index, table in enumerate(tables):
            counts = [i == index for i in range(len(tables))]
            with self.subTest(table=table), self.assertRaisesRegex(Refusal, table):
                self.assertIn(f"checklist.{table})", observed[0])
                verify_empty_state(db(counts))
        for name in FRESH_SEQUENCES:
            for allocator in (["2", False], ["1", True]):
                with self.subTest(sequence=name, state=allocator), self.assertRaisesRegex(Refusal, name):
                    verify_empty_state(db(empty, name, allocator))
