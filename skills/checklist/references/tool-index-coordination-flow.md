# Coordination: handoffs, delegation, waits, health and recovery

Generated from maintained catalog (`Coordination`, 17 tools). Back: [tool index](tool-index.md) · [lookup guide](tool-index-lookup.md).
Confirm live presence and schema via current discovery; omit `command_id` on new writes. Grants no authority.

| Tool | Required selectors | Purpose | Route |
| --- | --- | --- | --- |
| `codex_thread_start` | `project_id`, `task_id` | Prepare the exact open ticket for a new conversation | [driven-sessions](driven-sessions.md) |
| `direction_waive` | `project_id`, `expected_revision`, `message_id`, `reason` | Record a reasoned agent waiver of one owner direction | [coordinate-policy](coordinate-policy.md) |
| `orchestrator_designation_apply_answer` | `project_id`, `request_id`, `response_id` | Apply the owner's Grant on a designation request you created | [coordinate-policy](coordinate-policy.md) |
| `session_list` | `project_id` | List the project's sessions by ID, optionally for one ticket | [coordinate-contact](coordinate-contact.md) |
| `wait_notice_prepare` | `project_id`, `event_kind` | Preview one scoped coordination notice per affected waiting | [coordinate-waiters](coordinate-waiters.md) |
| `wait_notice_send` | `project_id`, `notice_plan_id` | Send prepared scoped coordination notices | [coordinate-waiters](coordinate-waiters.md) |
| `work_child_accept` | `project_id`, `delegation_id` | Accept a delegation offered to your session and get | [orchestration-handover](orchestration-handover.md) |
| `work_delegate` | `project_id`, `attempt_id`, `child_session_id`, `claim_token` | Offer bounded authority within your claim to an already | [orchestration-handover](orchestration-handover.md) |
| `work_handoff` | `project_id`, `action`, `expected_revision`, `offer_id`, `reason` | Withdraw your offered handoff | [orchestration-handover](orchestration-handover.md) |
| `work_handoff_accept` | `project_id`, `offer_id` | Accept a handoff offered to your session | [orchestration-handover](orchestration-handover.md) |
| `work_handoff_offer` | `project_id`, `attempt_id`, `claim_token`, `summary`, `target_session_id` | Offer your implementation claim to another enrolled eligible | [orchestration-handover](orchestration-handover.md) |
| `work_handoff_prepare` | `project_id` | Build a read-only, editable, credential-free handoff preview | [orchestration-handover](orchestration-handover.md) |
| `work_health_get` | `project_id`, `task_id` | Read a ticket's advisory work health | [coordinate-health](coordinate-health.md) |
| `work_recover` | `project_id`, `expected_revision`, `task_id` | Revoke a stopped attempt of a ticket | [claims](claims.md) |
| `work_reservations_preview` | `project_id` | Preview overlapping file scopes, lane reservations, and shared | [coordinate-batches](coordinate-batches.md) |
| `work_wait_list` | `project_id` | List active outgoing and incoming coordination waits | [coordinate-waiters](coordinate-waiters.md) |
| `work_wait_record` | `project_id`, `action` | Register, update, withdraw, or release a coordination wait | [coordinate-waiters](coordinate-waiters.md) |
