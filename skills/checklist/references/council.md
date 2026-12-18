# Council evidence for one review round

Use Fleet’s shared `council` skill for a blind panel before [submission](submission.md). A council supplies evidence. The [independent reviewer](review.md) still assesses the exact submitted target and every gate.

## Choose and freeze

1. Read the ticket, instructions, approvals, rubric and `task_context` acceptance requirements. Use the exact required profile. An acceptance item can specify `{"text":"Assess the design","required_council":"mini"}`. Keep any `required_proof` too. Resolve conflicts before starting. Never reduce an explicit lineup, threshold, reviewer or owner decision to a preference.
2. Otherwise the orchestrator can choose `full`, `mini` or `small` (Small model). Choose `medium` for routine checks or `high` for complex design. The top-level implementation holder can record an unresolved request with `work_checkpoint` by adding `"council":{"profile":"mini"}` alongside progress. Ordinary tickets need no council.
3. Pin the source capture SHA-256 or the reviewed managed artifact SHA-256 as `targetRevision`. Follow Fleet’s `council/references/contract.md`. Give its offline resolver the request with profile, effort and targetRevision plus the trusted host capabilities. Keep its warnings. Stop on missing, duplicate or unavailable members. Never supply credentials or launch reviewers automatically.
4. Before dispatch, send the resolver’s complete v1 output as `work_checkpoint.council`. Save the returned `council.round_id`. A pending `request_id` cannot bind reports. Recover the pinned round with `work_submit_prepare`. Never re-resolve an active panel. To start a distinct recheck, include `supersedes_council` with the prior round ID (or pending request ID) alongside the new request or snapshot. Keep the earlier reports.

## Collect and submit

Give eligible independent non-contributors the same target and rubric in separate authorized sessions. Verify actual model, provider and effort with the host. Collect all blind responses before publishing. Then have each reviewer [publish their own managed report](reports.md) through `attachment_add` on this ticket with the exact original description `council <round_id> <role> <outcome>`. Use the saved round ID, exact role ID and a short single-line rubric result such as `9/10`. Include the target, actuals, scores, reasoning and findings in the report. Keep sessions enrolled through submit. Attach the merged findings and score sheet too.

If the host returns `executedModel`, copy it verbatim into the managed report alongside the pinned `model`, provider instance, effort option and value. Cite the host task or thread record and the trusted provider catalog or release evidence. A different execution ID needs explicit provider confirmation that it represents this family at this effort. Stop if the mapping is unverified. Never infer it from a suffix or overwrite the snapshot.

In `work_submit.evidence_manifest` include all reports in `artifact_refs`, the target itself and `council` with `round_id` and ordered `results`. Each result has `role`, `outcome`, `artifact_id` and `sha256`. Omit identity fields. Use explicit `acceptance_revision` after uploads and cite evidence per item. Run `work_validate` first. Apply the same process per batch member.

Inspect `review_context.target_manifest.evidence.council` and the original reports against the pinned rubric. Checklist verifies publishers and provider eligibility. The host must verify model and effort. No score or profile grants authority, proves approval or replaces `review_record`. Follow the ticket’s recheck rules.
