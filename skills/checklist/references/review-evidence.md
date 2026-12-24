# Review evidence, assessment and source freshness

Part of [review](review.md). Next: [verdicts and completion](review-verdicts.md).

## Failed-only rework rechecks

After rework, rerun only failed, inconclusive or materially affected cases. Carry a passing case only after verifying its source, requirements, fixture/harness and environment inputs still apply. A locator fix confined to one fixture case does not require unaffected controls or an all-green suite to rerun. Before any broader rerun, name the affected cases and invalidating inputs or cite an explicit effective project instruction; Triage membership or a sibling failure is no override. In your reviewer-owned report, separate carried results from new checks and preserve original producer, target and hash. Never relabel another actor's run as your own; carrying evidence never transfers an old verdict or approval.

## Reviewer evidence, later attachments and assessment

`attachment_list` is authorized for reviewers whenever `attachment_read` is authorized on the project (metadata only). `review_evidence_add` creates a bounded managed `reviewer_report` bound to your active claim and target manifest without changing source inputs; `attachment_add` imports general ticket files (including `report_text`).

**Frozen target manifest vs later evidence (`REVIEW_TARGET_MISMATCH`)**: `review_record`, `review_draft_save`, `batch_review_record` and `work_validate` accept direct `evidence_refs` only from: (1) the frozen target manifest (`target_manifest.evidence.artifact_refs`, `source_capture`, `decision`, or manifest-cited `acceptance_evidence` attachments — listed in `review_context.review_evidence_requirements.eligible_evidence`), or (2) your own target-bound `reviewer_report` added via `review_evidence_add`. Directly citing a post-submit or general `attachment_add` file (such as a later XML, log or patch) fails with `REVIEW_TARGET_MISMATCH` on findings/resolutions (or `REVIEW_EVIDENCE_MISSING` `unbound_to_manifest` in assessments). To cite post-submit evidence, record its `attachment_id` and `sha256` inside a `review_evidence_add` report for your active claim, then cite that report's `artifact_id` and `sha256`.

On `review_record`, pass fresh top-level `direction_cursor`. A `pass` sends `review_assessment` with all 8 keys: `target_manifest_id`, fresh `contract_sha256`, `acceptance` (one reasoned evidence-backed result per item), `project_requirements`, `evidence_refs` (`{"artifact_id","sha256"}`, `{"source_capture_id","sha256"}` or `{"decision_sha256"}`, >=1 reviewer-owned), `instruction_coverage` (verbatim per `project_instruction_refs` item), `all_applicable_project_requirements_assessed: true` and `additional_requirements` (non-empty when `project_instruction_refs` is non-empty). Never use an author's report as your observed result. Changed requirements need a fresh assessment.

## Installed-build verification and scoped source freshness

For applicable Checklist server, Mac or web changes, `installed_build_verified` binds to the deployed commit/release or installed bundle (Nalgrove: deployed SHA and `web=open` per [deploy](deploy.md); macOS: `ChecklistApp` build from `apps/macos/scripts/deploy_mac.sh` or legacy `/Applications/Checklist.app`). Record observed behavior; Built/Installed alone is not Verified. Failed jobs need a deliberate linked Retry receipt.

Native Rust `work_source_capture` archives the whole working tree (nonignored untracked files included); `source_relevance` defaults to `{"mode":"whole"}`. Judge captured bytes, not live files; keep the shared tree unchanged while review is open ([route](review-route.md)). Legacy scoped captures kept out-of-scope paths fresh, treated every `AGENTS.md`, `CLAUDE.md` and `docs/agents/*.md` as relevant (CL-627), and staled on relevant path changes; unscoped legacy captures kept whole-project staleness.
