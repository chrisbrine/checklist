# Recovery for claims, tokens and timeouts

Part of [recovery](recovery.md). Prefer live `recovery.next_action` and `reconciliation`. Omit `command_id` on new writes.

## Still-running writer

- **First read**: `recovery.next_action` (`task_context` on `CLAIM_CONFLICT`), `work_resume({"project_id":"<proj>","task_id":"EX-12"})`, `work_health_get({"project_id":"<proj>","task_id":"EX-12"})`.
- **Evidence**: `holder.current.session_id`, `resume_state`, `waiting_for_resource`, progress, host liveness (closed requires process and host registry gone).
- **Next action**:
  - Live/progressing or on `waiting_for_resource`: **wait**; never edit its files or auto-takeover.
  - Planned transfer: `message_send`, then **cooperative handoff**: `work_handoff_prepare` -> `work_handoff_offer` -> `work_handoff_accept({"project_id":"<proj>","offer_id":"<offer>","expected_revision":1})`.
  - Verified stopped/stalled (coordinator/owner basis): **reasoned takeover** via `work_takeover` (`expected_revision`, `reason`); `expired_attempt` uses `work_recover` (`confirm_stopped_revoke`, `observation_refs`, `file_state_refs`, `reason`).
- **Stop/escalate**: `work_claim` -> `CLAIM_CONFLICT`; writable children/active capture block transfer. Silence, delivery, or timeout never authorizes takeover—escalate if unverified.
- **Rules**: [claims](claims.md), [health](coordinate-health.md), [wakes](coordinate-wakes.md), [submit](submission.md).

## Lost claim token

- **First read**: on `STALE_CLAIM`/`CLAIM_RECOVERY_REQUIRED`, run `recovery.next_action.next_read`: `work_resume({"project_id":"<proj>","task_id":"EX-12"})`.
- **Evidence**: `resume_state` (`valid_continuation`/`changed_generation`/`returned_claim`/`different_holder`/`expired_attempt`), `claim_state.holder_is_caller`, `target.revision`, `pending_policy_revision`. Never echo `claim_token` in notes, checkpoints, or handoffs.
- **Next action**:
  - Own `valid_continuation`/`changed_generation`: `work_takeover` (omit `command_id`, keep scopes):

```json
{"project_id":"<proj>","task_id":"EX-12","expected_revision":6,"reason":"Recover lost claim token."}
```

  - On `pending_policy_revision`, run `work_checkpoint` then `policy_acknowledge`; re-run `work_source_capture` before `work_submit`.
  - `returned_claim`: `work_claim` at `expected_revision` **without `file_scopes`**; `different_holder`: [still-running writer](recovery-claims.md#still-running-writer).
- **Stop/escalate**: holder `work_claim` -> `CLAIM_RECOVERY_REQUIRED`; scope edit on self-takeover -> `SCOPE_CONFLICT`; `POLICY_DENIED`/`FORBIDDEN` -> `service_info`, escalate.
- **Rules**: [claims](claims.md), [MCP](mcp-usage.md), [submit](submission.md), [quick start](quick-start.md).

## Operation timeout or unknown outcome

- **First read**: `recovery.next_action` or `reconciliation.next_read`. On `accepted`, `operation_wait({"project_id":"<proj>","operation_id":"<op>"})` or `operation_get`; on `queued`/`unknown`/timeout/`OPERATION_NOT_FOUND`/`STORE_UNAVAILABLE` (`lock_contention`)/`EFFECT_REQUIRES_RECONCILIATION`, call `command_status`:

```json
{"project_id":"<proj>","command_id":"<cmd>"}
```

- **Evidence**: `command_outcome`, `data.state`, `retry_original`, `reconciliation.stop_condition`, target reads on `COMMAND_RESULT_EXPIRED`/non-retryable `RECEIPT_UNAVAILABLE`.
- **Next action**:
  - `queued`/`running`/`wait.finished:false`: **wait** (bounded reads; no duplicate write or loop).
  - `applied`/`succeeded`: stop (`retry_original:true` -> **replay once** with exact `command_id` + identical args).
  - Recoverable `OPERATION_INTERRUPTED` (`reuse_original_intent`): **replay once** with exact `command_id` + identical args.
  - Terminal failure or verified non-application after expiry: refresh revisions, omit `command_id`.
- **Stop/escalate**: changed args + old `command_id` -> `IDEMPOTENCY_CONFLICT`; client UUID -> `COMMAND_ADMISSION_REQUIRED`; `authority_changed`/`STORE_FENCED` -> `service_info`, escalate.
- **Rules**: [MCP](mcp-usage.md), [messages](messages.md), [submit](submission.md), [diagnose](diagnose.md).
