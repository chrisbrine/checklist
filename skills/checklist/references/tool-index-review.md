# Review: context, drafts, verdicts, evidence and findings

Generated from maintained catalog (`Review`, 12 tools). Back: [tool index](tool-index.md) · [lookup guide](tool-index-lookup.md).
Confirm live presence and schema via current discovery; omit `command_id` on new writes. Grants no authority.

| Tool | Required selectors | Purpose | Route |
| --- | --- | --- | --- |
| `batch_review_record` | `project_id`, `batch_id`, `members` | Record one verdict for each remaining live review claim | [review-batches](review-batches.md) |
| `finding_severity_set` | `project_id`, `expected_revision`, `finding_id`, `reason`, `severity` | Change an open finding's severity between blocking and advice | [review-verdicts](review-verdicts.md) |
| `finding_waive` | `project_id`, `expected_revision`, `finding_id`, `reason` | Record a reasoned agent waiver of one finding | [review-verdicts](review-verdicts.md) |
| `review_batch_inputs` | `project_id`, `triage_id` | Read the review-ready members of one Triage | [review-batches](review-batches.md) |
| `review_context` | `project_id`, `gate`, `review_request_id`, `target_manifest_id`, `task_id` | Read the exact review target | [review-claim](review-claim.md) |
| `review_draft_save` | `project_id`, `attempt_id`, `claim_token`, `gate`, `review_request_id`, `target_manifest_id`, `verdict` | Save a draft verdict on your active review claim | [review-verdicts](review-verdicts.md) |
| `review_draft_submit` | `project_id`, `attempt_id` | Submit another session's saved draft verdict | [review-verdicts](review-verdicts.md) |
| `review_evidence_add` | `project_id`, `attempt_id`, `body`, `claim_token`, `title` | Add your own managed, hashed report to your active review | [review-evidence](review-evidence.md) |
| `review_prepare` | `project_id`, `gate`, `provider`, `review_request_id`, `target_manifest_id`, `task_id` | Prepare a fresh independent reviewer composer or copy | [review-claim](review-claim.md) |
| `review_prepare_assessment` | `project_id`, `task_id` | Build a read-only typed review assessment template | [review-evidence](review-evidence.md) |
| `review_record` | `project_id`, `attempt_id`, `claim_token`, `gate`, `review_request_id`, `target_manifest_id`, `verdict` | Record your verdict on your review claim | [review-verdicts](review-verdicts.md) |
| `source_execution_get` | `project_id`, `execution_id` | Read one retained source execution of this project | [review-evidence](review-evidence.md) |
