# Batched review and re-requests

Part of [review](review.md).

For review work in your Triage, call `review_batch_inputs` once and inspect its `not_ready` reasons. Pass its `tasks` unchanged and its `triage_revision` as `batch_prepare.expected_revision` with `phase:"review"`, then claim the prepared batch with `batch_claim`; file/lane scopes default empty (omit `command_id` on new writes). The read chooses the oldest ready open request per ticket and reports omitted requests; contributor IDs are informational and actual independence checks still apply.

While a ticket is already in Review, `review_request` keeps its current Triage memberships when returning a queued request or starting another round for the same target and gate. The CL-41 supplemental-evidence route remains only for retained legacy `evidence_requested` requests on an unchanged target: name `supersedes_request_id`, a reason and managed `supplemental_evidence_refs`. New verdicts use the fresh-submission flow in [verdicts](review-verdicts.md). Read `review_batch_inputs` for the available request without re-adding membership.

Use `batch_review_record` for grouped review: reviewer-side `blocked` and a pass that does not complete the ticket keep its Triage membership. Reject and implementation-side returns (`evidence_missing`, `not_run`, `blocked_on:"implementation"`) move the ticket back to its return Triage while that Triage has an orchestrator; a pass that marks the ticket Done removes it. Individual `review_record` applies the same moves (see [orchestration](orchestration.md)). Never label a reject's return move as accepted review.

Release selected live batch claims with `batch_release`, a non-empty reason and optional `final_report`; review stays in Review and returns its request for pickup. Later batch verdicts contain exactly the remaining live claims, once each. Archive/large-file cleanup follows retention policy; do not lose an original still required for another live review.
