# Ticket closeout and host cleanup

When a ticket reaches **Done** or **Canceled** (`task_transition`, `task_complete`, completing `review_record`, or `task_context` on a closed ticket), the reply includes a compact `closeout` object (`automatic_host_deletion: false`). Follow only the items it lists; Checklist never deletes host files or conversations automatically.

## Review the `closeout` obligations

1. **`outstanding_evidence_receipts`**: verify or finish unready attachments (`attachment_list`) and active/stop-unverified source executions before retiring local ticket files. Never upload again to clear an `upload` item: the service publishes a `service_reconciliation` item (an interrupted commit) after an exact read-back or quarantines it; an `issuer_commit` item (a reservation) is committed by its issuer or lapses at `expires_at`. Re-read `task_context` (`settle_upload_receipts`).
2. **`remaining_notices`**: dispatch unnotified released waits (`wait_notice_prepare` then `wait_notice_send`, using `event_kind: "completion"` on Done or `"blocker_change"` on Canceled), notify affected open dependents (`message_send`), and clear open expected replies or unacknowledged deliveries.
3. **`ticket_specific_sessions` vs `uncertain_sessions` / `excluded_sessions`**:
   - Act only on verified `ticket_specific_sessions` (ticket-only helper, check-runner, rework, reviewer, `codex exec`, and subagent conversations).
   - Never archive or delete `excluded_sessions`: owner conversations, conversations started by the owner, active Triage or designated orchestrators, or any session holding another live claim or open ticket.
   - Do not guess on `uncertain_sessions` (missing native conversation ID, unconfirmed end, or shared parent conversation with subagents); confirm host scope first or leave them untouched.

## Local ticket folder and scratch cleanup

1. After verifying managed attachment receipts and any required readback, move temporary source files to Trash (`/workspaces/.trash/` in containers, `~/.Trash` on macOS). Never delete managed Checklist storage, project files, or owner files.
2. When the ticket is Done or Canceled, move the rest of its private ticket folder (files no evidence cites) to Trash. Keep a file only while another open ticket cites it.

## Provider conversation cleanup

The Triage orchestrator (or, with no orchestrator, the session that recorded the final verdict or cancel) cleans up verified ticket-only conversations before finishing its turn, after final reports and cited evidence are attached:

1. **Codex**: run `codex archive <thread_id>`. A `codex exec` thread used only for a check, runner, or review step may be removed with `codex delete <thread_id>` after evidence is attached.
2. **Claude Desktop / T3 / Gemini**: archive the ticket-only session through the host's supported command (for example `archive_session` or `t3_thread_organize`) after moving any local token files to Trash.
3. For a short check or probe that needs no conversation record and makes no Checklist call, start Codex with `codex exec --ephemeral -o <ticket folder>/<name>.md`. Never use `--ephemeral` for implementation, review, or any run that claims work, because claim recovery reads the session file.

## Recording closeout step results

Record one ticket note via `message_send` (optionally with `"purpose": "status_update"`) listing each handled conversation ID and outcome, prefixed with `[closeout] <step>: <outcome>` so `closeout.closeout_step_results` projects it:

- Example success: `[closeout] host_archive: archived thread <id>; moved ticket folder to Trash.`
- Example failure: `[closeout] host_archive: failed to archive thread <id> (host command unavailable).`

A failed or unavailable host archive never blocks Done, never undoes a valid verdict (`undoes_verdict: false`), and never implies a native process stopped (`implies_native_process_stopped: false`). For linked external issues or Sentry errors, check write-back receipts per [external intake](external-intake.md#finishing-and-write-back).
