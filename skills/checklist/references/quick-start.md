# Quick start

Use discovered MCP schemas only. Omit `command_id` on new MCP writes (`COMMAND_ADMISSION_REQUIRED` on client UUIDs); reuse an original `command_id` with identical input only for unknown-outcome retry. Cite `KEY "Title"` in text; pass UUIDs or keys (`EX-12`, `EX-E1`, `EX-T4`) to tools.

1. **Discover (`project_resolve`, `project_list`)**: `project_resolve({})` (refuses `workspace_path`); on `unregistered`/`ambiguous`, call `project_list({})` (optional `include_archived`).
   - Done/wait: `state:"registered"`, one `project_id`. Never guess: `project_create` + `project_workspace_bind` ([setup](setup.md)) or ask the human.
2. **Read (`task_context`)**: `{"project_id":"<proj>","task_id":"EX-12"}` (`detail_level` `"summary"` default, `"full"` for 50 records + `history_cursor`).
   - Done/wait: returns `task.revision`, `task.acceptance`, `source_revisions.acceptance_revision`, `direction_cursor`, `next_action`, `open_review_requests`, `pending_requests`, `project.pinned_decisions`. Wait before claiming on `wait_for_prerequisites`, `refine_draft`, `await_human_answer`/`await_human_approval`.
3. **Claim (`work_claim`)**: `project_id`, `task_id`, `expected_revision` (+ `direction_cursor`/`file_scopes`; review adds `phase:"review"`, `review_request_id`, `target_manifest_id`, `gate`).
   - Done/wait: `succeeded` returns `id` (`attempt_id`), `claim_token`, `revision`, `task.revision`, `triage_membership`. On `accepted`, `operation_wait({"operation_id","project_id"})`; on `queued`, `command_status`. Helpers with `triage_membership.state:"none"` on a Triage ticket notify the orchestrator.
4. **Checkpoint (`work_checkpoint`)**: `project_id`, `attempt_id`, `claim_token`, `progress` (+ `direction_cursor`; set `waiting_for_resource` while waiting on a lock/queue, omit it next call to clear).
   - Done/wait: returns `checkpoint_id`, fresh `direction_cursor`, directions or `pending_policy_revision` (`policy_acknowledge`); on `accepted`, call `operation_wait`.
5. **Note (`message_send`)**: `project_id`, `task_id`, `body` (omit `recipient` for handlers + orchestrator; for one coworker on an unassigned/Done ticket, look up `session_id` via `session_list` and pass `recipient:{"kind":"session","session_id":"<id>"}`; `@` tags need `message_mentions_prepare` + `mention_target`).
   - Done/wait: inspect `deliveries` for exact `recipient_session_id`. `saved_for_pickup` is history only; `queued` awaits pickup; only `message_ack` proves read.
6. **Submit (`work_source_capture` + `work_submit`)**: `work_source_capture` (`project_id`, `task_id`, `attempt_id`, `ticket_revision`, `attempt_revision`) -> `capture_id`, `sha256` (`operation_wait` if `accepted`). Then `work_submit` (`project_id`, `attempt_id`, `claim_token`, `expected_revision`, `direction_cursor`, `evidence_manifest` with `source_capture:{"capture_id","sha256"}` or `artifact_refs`, `acceptance_evidence` per 0-based item; `acceptance_revision` optional with current `expected_revision` + `source_capture.sha256`).
   - Done/wait: `operation_wait` if `accepted`. Moves to `Review`, releases claim and opens review request(s); wait for independent review (not Done).
7. **Recover (`recovery.next_action`, `command_status`, `work_takeover`)**:
   - `recovery.next_action`: replies carry `write_outcome` and `recovery` (`next_action:{"tool","arguments"}`, `retry`, `current_revision`); follow it (`task_context` on `REVISION_REQUIRED`, `operation_wait` on `accepted`, re-capture on `EVIDENCE_STALE`).
   - `command_status`: `{"project_id","command_id"}` -> wait on `queued`/`running`; `command_outcome:"succeeded"` -> `data` (legacy `state:"applied"` -> `result`, `retry_original:true` -> replay once with exact `command_id`/input); `failed`/`unknown` -> `task_context`.
   - `work_takeover`: `{"project_id","task_id","expected_revision","reason"}` -> fresh `attempt_id`/`claim_token` (`pending_policy_revision` -> `work_checkpoint` then `policy_acknowledge`; re-capture before submit).

[Worker](worker-guide.md) | [Coordinator](coordinator-guide.md) | [Reviewer](reviewer-guide.md) | [MCP](mcp-usage.md)
