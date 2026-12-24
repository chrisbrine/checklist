# Handoffs, takeover, delegation and Triage orchestration

Keep ticket claims, delegated scopes, reviewer independence, Triage coordination and owner approvals separate. Omit `command_id` on new writes and use only discovered tools.

## Compare the four routes

| Route | What changes | First read (no write) | Write sequence | Authority result |
| --- | --- | --- | --- | --- |
| Cooperative handoff | Moves one active implementation claim to a named enrolled session | `work_handoff_prepare` (`task_id` or `triage_id`), `session_list` | Holder `work_handoff_offer` (cancel: `work_handoff` `withdraw`), then target `work_handoff_accept` | Offer moves nothing; acceptance transfers the claim and ends the holder claim. Triage stays separate. |
| Reasoned takeover | Replaces another live claim (work or review) or recovers lost token / `CLAIM_RECOVERY_REQUIRED` | `work_resume`, `task_context`, `work_health_get` and host state | `work_takeover` (`project_id`, `task_id`, `expected_revision`, `reason`) | Ends prior claim and delegated children at once and notifies them (stop editing, never submit). Reconcile live writers; re-capture before submit. |
| Child delegation | Grants bounded sub-authority inside your claim to an enrolled child | `task_context`, `session_list`, `work_reservations_preview` | Parent `work_delegate` (bounded scopes, `brief`), then child `work_child_accept` | Parent keeps its claim; launches nothing. Child gets its own token and must `work_release` before parent submits, releases or hands off. |
| Triage orchestration | Transfers or manages coordination of one Triage work list | `triage_overview`, `work_resume` (`triage_id`), `work_handoff_prepare` (`triage_id`), `service_info` | Clean handover: `triage_orchestrate` `finish`, then successor `start`. Recovery/replace: `resume` or `takeover` + `reason`, then page `checkpoint` | Moves coordination only — never individual ticket claims (transfer claims via handoff, `batch_release` or `work_takeover`). |

## Cooperative handoff steps

1. **Prepare (`work_handoff_prepare`)**: read-only, editable, credential-free preview of progress, remaining steps, decisions, directions, findings, reservations, attachments, waits, dependents, unanswered messages, missing info and transfer history; never exposes `claim_token`.
2. **Offer (`work_handoff_offer`)**: passes `attempt_id`, `claim_token`, `target_session_id` and `summary` (optional `handoff_details`, expected revisions/generation). Notifies the target and Triage orchestrator; nothing moves until acceptance. Withdraw early via `work_handoff` (`action:"withdraw"`, `offer_id`, `expected_revision`, `reason`).
3. **Accept (`work_handoff_accept`)**: target passes `offer_id` (optional `expected_revision`) to receive a fresh attempt/token and close the prior holder claim.

## Invariants that never relax

- **Claims and silence**: silence, timeouts, unsent drafts or session end never free a claim, accept a handoff/delegation or prove closure.
- **Scopes and children**: edit only reserved `file_scopes` (`work_scope_adjust` expands atomically first); avoid overlapping child writes; every writable child must release or recover before parent submit, release or handoff.
- **Reviewer independence**: authors, handing-off holders, accepting implementers and contributing children stay contributors and cannot review the ticket; changing label, role or model is not independence ([review](review-claim.md)).
- **Owner approvals**: notes, handoffs and delegations never mint owner approval, owner direction or `agent_rule_changes` overrides; use `human_request_create` ([requests](requests.md)).
- **Missing capability**: if a handoff or delegation tool is absent from the discovered catalog, report the limit instead of guessing tool names or relaxing rules.

[Routing](routing.md) | [Claims](claims.md) | [Handover](orchestration-handover.md) | [Review claim](review-claim.md)
