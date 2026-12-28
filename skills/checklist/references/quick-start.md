# Quick start

Discover [needed schemas](tool-sets.md) only. Omit `command_id` on new writes (`COMMAND_ADMISSION_REQUIRED` on client UUIDs); reuse `command_id` with identical input only for unknown-outcome retries. Cite `KEY "Title"` in text; pass UUIDs or keys (`EX-12`, `EX-T4`).

1. **Discover (`project_resolve`, `my_work`)**: `project_resolve({})` (`ambiguous` -> pick `candidates` ID; `unregistered` -> `project_list({})`). For assigned work scope `my_work` to the project with `include_suggestions:false` or use `changes_list`.
   - Done: `state:"registered"`, one `project_id`; if unbound, `project_create` + `project_workspace_bind` ([setup](setup.md)).
2. **Read/Resume (`task_context`, `work_resume`)**: `task_context({"project_id":"<proj>","task_id":"EX-12"})` (`"summary"` default, `"full"` only for missing history, body or evidence, 50 records); `work_resume` after interruption. [Reuse verbatim blocks](context-reuse.md).
   - Done: `task.revision`, `task.acceptance`, `source_revisions.acceptance_revision`, `direction_cursor`, `next_action`, `open_review_requests`, `pending_requests`, `project.pinned_decisions`. Wait on `wait_for_prerequisites`, `refine_draft`, `await_human_answer`/`await_human_approval`.
3. **Claim (`work_claim`) at once**: `project_id`, `task_id`, `expected_revision` (+ `direction_cursor`/`file_scopes`; review adds `phase:"review"`, `review_request_id`, `target_manifest_id`, `gate`).
   - Done: `succeeded` -> `id` (`attempt_id`), `claim_token`, `revision`, `task.revision`, `triage_membership`. `accepted` -> `operation_wait({"operation_id","project_id"})`; `queued` -> `command_status`. Helpers seeing `triage_membership.state:"none"` on a Triage ticket notify the orchestrator.
4. **Checkpoint (`work_checkpoint`)**: `project_id`, `attempt_id`, `claim_token`, `progress` (+ `direction_cursor`; `waiting_for_resource` on a lock/queue, omitted to clear).
   - Done: `checkpoint_id`, fresh `direction_cursor`, directions or `pending_policy_revision` (`policy_acknowledge`); `accepted` -> `operation_wait`.
5. **Note (`message_send`)**: `project_id`, `task_id`, `body` (omit `recipient` for handlers + orchestrator; on unassigned/Done tickets pass `recipient:{"kind":"session","session_id":"<id>"}` from `session_list`; `@` tags need `message_mentions_prepare` + `mention_target`).
   - Done: check `deliveries` for exact `recipient_session_id`. `saved_for_pickup` is history; `queued` awaits pickup; only `message_ack` proves read.
6. **Submit (`work_source_capture` + `work_submit`)**: `work_source_capture` (`project_id`, `task_id`, `attempt_id`, `ticket_revision`, `attempt_revision`) -> `capture_id`, `sha256` (`operation_wait` if `accepted`). Then `work_submit` (`project_id`, `attempt_id`, `claim_token`, `expected_revision`, `direction_cursor`, `evidence_manifest` with `source_capture:{"capture_id","sha256"}` or `artifact_refs`, `acceptance_evidence` per 0-based item; `acceptance_revision` optional when `expected_revision` + `source_capture.sha256` are current).
   - Done: `operation_wait` if `accepted`. Moves to `Review`, frees claim, opens review (not Done; [route](review-route.md)).
7. **Recover (`recovery.next_action`, `command_status`, `work_takeover`)**:
   - `recovery.next_action`: follow `recovery.next_action:{"tool","arguments"}` (`task_context` on `REVISION_REQUIRED`, `operation_wait` on `accepted`, re-capture on `EVIDENCE_STALE`).
   - `command_status`: `{"project_id","command_id"}` -> wait on `queued`/`running`; `succeeded` -> `data` (`applied` -> `result`; `retry_original:true` -> replay once with exact `command_id`/input); `failed`/`unknown` -> `task_context`.
   - `work_takeover`: `{"project_id","task_id","expected_revision","reason"}` -> fresh `attempt_id`/`claim_token` (`pending_policy_revision` -> `work_checkpoint`, then `policy_acknowledge`; re-capture before submit).

[Routing](routing.md) | [Handoffs](handoffs.md) | [Worker](worker-guide.md) | [Coordinator](coordinator-guide.md) | [Reviewer](reviewer-guide.md) | [MCP](mcp-usage.md)
