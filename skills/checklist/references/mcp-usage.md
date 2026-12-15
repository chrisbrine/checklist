# MCP usage and Nalgrove updates

Argument rules, [tool sets](tool-sets.md), error recovery and Nalgrove changes.

## Command IDs and retries

- Omit `command_id` on new MCP writes (broker gets a server ID); client UUIDs fail with `COMMAND_ADMISSION_REQUIRED`.
- Reuse an existing `command_id` with identical input only for unknown-outcome retries; check `command_status` first.
- On `EFFECT_REQUIRES_RECONCILIATION`, read `command_status` or task/review state before a new write.
- On `REVISION_REQUIRED`, read `task_context` (or list tool) and pass its `expected_revision`.

## Project binding and keys

- `project_resolve` resolves the bound workspace and refuses `workspace_path`.
- Enrolled workers create projects with `project_create` (no `project_id`/`root_path`; CL-585) and bind `/workspaces/<slug>` with `project_workspace_bind` (CL-586).
- Project-scoped tools accept a UUID or key (`HEIR-835`, `HEIR-E20`, `HEIR-T16`); unknown keys return `NOT_FOUND` with `details.field`.

## Work submission (`work_submit`)

- `acceptance_revision` is optional when `expected_revision` is current and `evidence_manifest.source_capture.sha256` is present; required without source capture.
- `evidence_manifest.source_capture` requires exact `{"capture_id","sha256"}` from `work_source_capture`.
- Automatic `work_source_capture` skips root `.checklist-attachment-<uuid>` only when `user.checklist.broker_attachment` xattr matches; user files and `additional_paths` stay included.

## `EVIDENCE_STALE` reasons

Each `EVIDENCE_STALE` error returns `reason`, `expected`, `actual` and `next_step`:

- `acceptance_revision_changed`: `acceptance_revision` differed; read `task_context` and resubmit.
- `acceptance_changed` or `capture_ticket_revision_changed`: ticket changed after capture; re-run `work_source_capture`.
- `capture_record_changed`, `manifest_target_invalid` or `digest_mismatch`: capture/manifest digest changed; re-run `work_source_capture`.
- `attachment_unavailable`: cited attachment ID/SHA-256 unavailable; check `attachment_list`.
- `finding_refs_missing`: finding resolution had empty `evidence_refs`; cite current target evidence.
- `verdict_ids_changed`: `accepted_verdict_ids` differed from current passing verdicts.
- `inspection_changed`: human-request attachment changed; inspect the current attachment.
- `playtest_build_changed`: reused playtest evidence belongs to another build SHA-256; attach fresh run evidence.
- `source_targets_limit`: over 1000 source targets in one call.

## Reviews (`review_context` and `review_record`)

- `review_context` needs 5 fields: `project_id`, `task_id`, `review_request_id`, `target_manifest_id`, `gate`.
- Claim via `work_claim` (`phase:"review"`, `review_request_id`, `target_manifest_id`, `gate`, `expected_revision`), then re-read `review_context` for post-claim `contract_sha256`, `direction_cursor` and `project_instruction_refs` (`AGENTS.md`, `CLAUDE.md`, `docs/agents/*.md`, CL-627).
- On `review_record`, pass that `direction_cursor` at top level. A `pass` `review_assessment` needs 8 exact keys: `target_manifest_id`, `contract_sha256`, `acceptance`, `project_requirements`, `evidence_refs` (`{"artifact_id","sha256"}` or `{"source_capture_id","sha256"}`, >=1 reviewer-owned), `instruction_coverage` (verbatim per `project_instruction_refs`), `all_applicable_project_requirements_assessed: true`, `additional_requirements` (non-empty when `project_instruction_refs` is non-empty).

## Recovery, attachments, providers and deploys

- Stale/lost token: recover via `work_takeover` (`project_id`, `task_id`, current `expected_revision`, `reason`); if `pending_policy_revision` is set, run `work_checkpoint` then `policy_acknowledge`.
- `attachment_read`: lease-bound `chunk_sha256` ranges and streaming whole reads via transfer-edge.
- Providers: Claude, Codex, Gemini (`t3code-gemini`). Container read-only CLI: `/shared/bin/checklist` over `/shared/run/checklist-host-ro.sock` (`READ_ONLY_CLI_CHANNEL` on writes).
- Deploy per [deploy](deploy.md) (closes web until reopened); Mac: `apps/macos/scripts/deploy_mac.sh <commit>`.
