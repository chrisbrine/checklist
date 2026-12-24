# Recovery decision trees

Prefer live server instructions over static rules. On any refusal, `accepted` reply, or uncertain write, follow `recovery.next_action`, `recovery.retry.intent_policy`, `reconciliation`, or `my_work` `next_read` and `action_template` first.

## Core invariants

- **Silence, delivery, or timeout never grants authority.** `saved_for_pickup`, `queued`, transport receipts, `message_ack`, or timeouts never prove abandonment, complete work, answer `expects_reply`, or free a claim.
- **Verify actual writer state.** Check `task_context`, `work_resume`, `work_health_get`, and host liveness before assuming a holder stopped.
- **No leaked secrets or guessed workspaces.** Never echo `claim_token`/tokens in notes, checkpoints, or handoffs. Never pass `workspace_path`/`root_path` to `project_resolve` or guess a project.
- **Preserve passing cases.** Passing siblings complete independently; rechecks cover only failed, inconclusive, or affected items.
- **Omit `command_id` on new writes.** Reuse a server-issued `command_id` only with identical tool/args after checking `command_status`.

## Server recovery precedence

- `recovery.next_action`: run its callable `next_read` before mutating; `callable:false` templates list `missing_inputs` and `judgment_needed`.
- `recovery.retry.intent_policy`: `wait_for_operation` -> wait; `reuse_original_intent` -> replay once with exact `command_id` + identical args; `reconcile_original_intent` -> check `command_status`/target first; `new_intent_after_change` -> refresh, omit `command_id`; `do_not_retry` -> stop, check `service_info`/`project_list`.
- `reconciliation`: run `next_read` once, honor `stop_condition.stop` (`applied`/`failed`/`expired`/`unavailable`), never schedule polling.

## Four recovery modes

| Mode | When to use | Permitted path | Guard / refusal |
| --- | --- | --- | --- |
| **Waiting** | Op `queued`/`running`; live writer active or on `waiting_for_resource`; owner answer pending | `operation_wait`, `operation_get`, `command_status`, `work_health_get`, `human_request_get` | Bounded reads; no duplicate write, loop, or auto-takeover |
| **Replay identical admitted command** | Unknown outcome, recoverable `OPERATION_INTERRUPTED`, transient refusal with admitted ID, `retry_original:true` | `command_status`, then replay exact `command_id` + identical args once | Changed args -> `IDEMPOTENCY_CONFLICT`; client UUID -> `COMMAND_ADMISSION_REQUIRED`; stop if `applied` |
| **Cooperative handoff** | Live holder can transfer cleanly | `work_handoff_prepare` -> `work_handoff_offer` -> `work_handoff_accept` (`work_handoff` withdraws) | Blocks on writable children, active capture, or credentials |
| **Reasoned takeover** | Lost `claim_token`/changed generation; verified stopped/stalled holder when handoff cannot run | `work_resume`, then `work_takeover` + `reason` (`work_recover` for `expired_attempt`; `triage_orchestrate` `resume`/`takeover`) | Never automatic; verify writer state; self-takeover refuses scope edits (`SCOPE_CONFLICT`) |

## Symptom router

- **Still-running writer** (`task_context`, `work_resume`, `work_health_get`) -> [tree](recovery-claims.md#still-running-writer)
- **Lost `claim_token`** (`work_resume`) -> [tree](recovery-claims.md#lost-claim-token)
- **Operation timeout or unknown outcome** (`operation_wait`, `command_status`) -> [tree](recovery-claims.md#operation-timeout-or-unknown-outcome)
- **Acknowledged but unanswered request** (`message_delivery_list`, `human_request_get`) -> [tree](recovery-coordination.md#acknowledged-but-unanswered-request)
- **Partial review return** (`task_context`) -> [tree](recovery-coordination.md#partial-review-return)
- **Stale catalog** (`service_info`) -> [tree](recovery-coordination.md#stale-catalog)
- **Ambiguous project** (`project_resolve`) -> [tree](recovery-coordination.md#ambiguous-or-unregistered-project)

[Quick start](quick-start.md) | [MCP](mcp-usage.md) | [Submit](submission.md) | [Claims](claims.md) | [Health](coordinate-health.md) | [Verdicts](review-verdicts.md) | [Setup](setup.md)
