# Reviewer guide

Independent review example (non-contributor Claude, Codex or Gemini). Omit `command_id` on new writes. Exclude all contributors; changing name, role or model is not independence.

## Single-ticket exact review

1. **Read & `review_prepare`**: read `task_context` (`open_review_requests`: `review_request_id`, `target_manifest_id`, `gate`, `task.revision`). Call `review_prepare` (plus `project_id`, `task_id`, `provider`) only for a native prompt (no session/claim).
2. **Pre-claim `review_context` & `work_claim`**: call `review_context` (`project_id`, `task_id`, `review_request_id`, `target_manifest_id`, `gate`), then claim:

```json
{"project_id":"<proj>","task_id":"EX-12","expected_revision":7,"phase":"review","review_request_id":"<req>","target_manifest_id":"<man>","gate":"review"}
```

3. **Post-claim `review_context` & `review_evidence_add`**: re-read `review_context` for `review_contract.sha256`, `project_instruction_refs`, `source_relevance`, `eligible_evidence`, `direction_cursor` (else `task_context`). `attachment_list` works whenever `attachment_read` is authorized. Inspect captured inputs and attach your report (`artifact_id`, `sha256`). Direct `evidence_refs` accept only frozen target-manifest selectors or your `review_evidence_add` report; citing a post-submit `attachment_add` file directly fails with `REVIEW_TARGET_MISMATCH` — cite its ID/hash inside `review_evidence_add`, then cite that report:

```json
{"project_id":"<proj>","attempt_id":"<att>","claim_token":"<tok>","title":"EX-12 review","body":"Verified fix and tests."}
```

4. **Verdict (`review_record`) or draft (`review_draft_save`)**: pass top-level `direction_cursor`. On `pass`, send all 8 `review_assessment` keys (>=1 reviewer report; verbatim `instruction_coverage`; non-empty `additional_requirements` if instructions exist). Early stop: `review_draft_save` (keeps claim); coordinator/owner uses `review_draft_submit`:

```json
{"project_id":"<proj>","attempt_id":"<att>","claim_token":"<tok>","review_request_id":"<req>","target_manifest_id":"<man>","gate":"review","direction_cursor":"<cur>","verdict":"pass","review_assessment":{"target_manifest_id":"<man>","contract_sha256":"<sha>","acceptance":[{"requirement_id":"acceptance:0","result":"pass","rationale":"Verified.","evidence_refs":[{"artifact_id":"<art>","sha256":"<sha>"}]}],"project_requirements":[],"evidence_refs":[{"artifact_id":"<art>","sha256":"<sha>"}],"instruction_coverage":[],"all_applicable_project_requirements_assessed":true,"additional_requirements":[]}}
```

## Batched review (`batch_prepare`, `batch_claim`, `batch_review_record`)

Call `review_batch_inputs`, check `not_ready`, pass `tasks` + `triage_revision` as `batch_prepare.expected_revision` (`phase:"review"`), `batch_claim`, attach evidence, then `batch_review_record`:

```json
{"project_id":"<proj>","batch_id":"<batch>","expected_revision":1,"members":[{"attempt_id":"<att>","claim_token":"<tok>","review_request_id":"<req>","target_manifest_id":"<man>","gate":"review","direction_cursor":"<cur>","verdict":"reject","findings":[{"client_ref":"f-1","severity":"blocking","description":"Edge case fails.","evidence_refs":[{"artifact_id":"<art>","sha256":"<sha>"}]}]}]}
```

## Verdicts, rechecks & no-response

- **Returns**: every verdict ends your claim (owner, 19 Oct 2026). Last-gate `pass` marks Done (no `task_complete`); passing tickets complete independently. Never pass `NOT SHOWN`/`FAIL`. `reject` -> `Queued` (`blocking`/`advice`, `same_cause_as`). Implementation-side (`evidence_missing`+`reason`, `not_run`+`check`/`reason`, `blocked_on:"implementation"`, owner 24 Oct 2026) -> holder `Active`/`Queued`. Reviewer `blocked` keeps `Review`.
- **Failed-only rechecks**: rerun only failed/inconclusive/affected items; carry valid passes (producer, target, hash).
- **No-response**: silence never frees a claim; use `review_draft_save`/`work_release`, or `work_takeover` + `reason`.

[Review](review.md) | [Claim](review-claim.md) | [Evidence](review-evidence.md) | [Verdicts](review-verdicts.md) | [Batches](review-batches.md)
