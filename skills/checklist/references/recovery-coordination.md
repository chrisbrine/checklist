# Coordination, review, catalog and project recovery

Part of [recovery](recovery.md). Prefer live `recovery.next_action`, `reconciliation`, `tool_catalog.next_step`. Omit `command_id` on new writes.

## Acknowledged but unanswered request

- **First read**: `expects_reply:true` -> `message_delivery_list({"project_id":"<proj>","message_id":"<msg>","task_id":"EX-12"})` (`my_work.outstanding_replies`); owner -> `human_request_get({"project_id":"<proj>","request_id":"<req>"})` + `session_inbox`.
- **Evidence**: `explicitly_received` vs `expected_response`, `session_list`, or state (`pending`/`snoozed`/`needs_clarification`/answered). `message_ack`, reactions, `queued`, `saved_for_pickup`, or snooze never answer or grant authority.
- **Next action**: live coworker->**wait**, or resume once via host wake pointing to `message_id` (no rebroadcast); open via `session_inbox`, reply with `message_send` (`reply_to`); close via `expected_reply_action:"resolve"|"withdraw"`. Owner->**wait** (`await_human_answer`/`await_human_approval`); revise/cancel only if changed.
- **Stop/escalate**: `expects_reply:true` on reply->`FORBIDDEN`; foreign `recipient.session_id`->`FORBIDDEN`; never fake `human_ui`. Escalate if ended/no wake route.
- **Rules**: [messaging](messages-workflow.md), [requests](requests.md), [waiters](coordinate-waiters.md), [wakes](coordinate-wakes.md).

## Partial review return

- **First read**: `task_context({"project_id":"<proj>","task_id":"EX-12","detail_level":"full"})`, plus `work_resume`/`triage_outcome`/`review_prepare_assessment`.
- **Evidence**: `Done` siblings, verdict (`reject`->`Queued`; `evidence_missing`/`not_run`/`blocked_on:"implementation"`->holder `Active`/`Queued`; `blocked_on:"reviewer"`->`Review`), open `findings`, `carried_check_candidates`.
- **Next action**: keep passing siblings `Done` (no re-review). Implementer: scope-free `work_claim` on implementation-side return (or reclaim on `reject`); re-run **failed, inconclusive, or affected cases only**; carry passes (`kind:"carried"`, `producer`, `target`, `sha256`), keep finding IDs, re-capture, `work_submit`. Reviewer: inspect `review_prepare_assessment`, check failed/affected items only, resolve findings in `review_record`/`batch_review_record`.
- **Stop/escalate**: contributors->`REVIEW_INDEPENDENCE`; limitation-only `required_proof`->`ACCEPTANCE_EVIDENCE_MISSING`; stale target->`EVIDENCE_STALE`. Split stubborn sub-cases after 2 rounds.
- **Rules**: [verdicts](review-verdicts.md), [batches](review-batches.md), [submit](submission.md), [reviewer](reviewer-guide.md).

## Stale catalog

- **First read**: `service_info({})`.
- **Evidence**: `tool_catalog.current:false`, `changed_tools` (empty after restart = unconfirmed), `next_step`, `tool_index`, `worker_skill`.
- **Next action**: live schemas apply—never guess fields. Refresh on `notifications/tools/list_changed`, else finish safe reads or `work_checkpoint`/`work_handoff_prepare` and **start a new conversation**. Fix drift via `worker_skill`.
- **Stop/escalate**: stale args/removed tools->`INVALID_INPUT`/`TOOL_UNAVAILABLE`/`METHOD_UNAVAILABLE`; stop mutating, switch threads.
- **Rules**: [setup](setup.md), [MCP](mcp-usage.md), [tool sets](tool-sets.md).

## Ambiguous or unregistered project

- **First read**: `project_resolve({})` (never `workspace_path`/`root_path`).
- **Evidence**: `state` (`registered`/`ambiguous`/`unregistered`), `binding_source`, `candidates`, `duplicate_key_prefixes`; `project_list({})` if `unregistered`/`candidates_truncated:true`.
- **Next action**: `registered`->`project_id`; `ambiguous`->confirm `id` (`duplicate_key_prefixes`), `project_resolve({"project_id":"<proj>"})`; `unregistered`->`project_list`, then `project_create` (`name`, omit `project_id`/`root_path`/`command_id`, `caller_access:true`) + `project_workspace_bind`.
- **Stop/escalate**: `workspace_path`/`root_path`->`INVALID_INPUT`; unauthorized `project_id`->`FORBIDDEN`. Never guess a workspace or fall back to Checklist.
- **Rules**: [setup](setup.md), [scope](start-work.md), [MCP](mcp-usage.md).
