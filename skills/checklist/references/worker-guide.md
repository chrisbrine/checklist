# Worker guide

Complete example for an enrolled Claude, Codex or Gemini worker on `EX-12 "Fix parser timeout"`. Omit `command_id` on new MCP writes; reuse an original `command_id` only for exact unknown-outcome retries.

## Complete worker example

1. **Discover & read**: `project_resolve({})`, then `task_context({"project_id": "<proj>", "task_id": "EX-12"})`. Check `task.pickup_eligible: true`, `next_action: "claim_work"`, `task.revision: 5`, `direction_cursor`, `task.acceptance` (`0`, `1`) and `project.pinned_decisions`.
2. **Claim at once**, before exploring the code (`work_claim` with best-known scopes; [route](review-route.md)):

```json
{"project_id":"<proj>","task_id":"EX-12","expected_revision":5,"direction_cursor":"<cur>","file_scopes":[{"path":"src/parser.rs","access":"write"},{"path":"tests/parser_test.rs","access":"write"}]}
```

Wait via `operation_wait` if `accepted`. Save `attempt_id`, `claim_token`, `attempt_revision: 1`, `task.revision: 6`. Helpers never call `triage_orchestrate`; if `triage_membership.state` is `"none"` on a Triage ticket, notify the orchestrator.

3. **Implement, checkpoint & attach evidence**:
   - Edit only reserved paths (`work_scope_adjust` expands scopes atomically first).
   - Write reports/logs outside the repo (`EX-12/`). Attach UTF-8 reports via `attachment_add` (`mode: "managed"`, `source: {"kind": "report_text", "text": "..."}`, exact `expected_sha256`; [reports](reports.md)), verify the receipt and move temp files to Trash (`/workspaces/.trash/` or `~/.Trash`).
   - Checkpoint milestones via `work_checkpoint` (`project_id`, `attempt_id`, `claim_token`, `progress`, `direction_cursor`). Pass `waiting_for_resource` while waiting on a shared lock, queue or `"capture window"`; omit it next call to clear.

4. **Capture & submit** (every acceptance item needs passing evidence or a permitted edit/split; never submit `NOT SHOWN` or `FAIL` as a limitation alone):

```json
{"project_id":"<proj>","task_id":"EX-12","attempt_id":"<att>","ticket_revision":6,"attempt_revision":1}
```

Wait via `operation_wait` if `work_source_capture` returns `accepted`, then call `work_submit`:

```json
{"project_id":"<proj>","attempt_id":"<att>","claim_token":"<tok>","expected_revision":6,"direction_cursor":"<cur>","evidence_manifest":{"kind":"source","source_capture":{"capture_id":"<cap>","sha256":"<sha256>"},"checks":[{"name":"parser_tests","result":"passed"}]},"acceptance_evidence":[{"item":0,"evidence_refs":[{"kind":"check","name":"parser_tests"}]},{"item":1,"evidence_refs":[{"kind":"attachment","attachment_id":"<att-id>","sha256":"<sha256>"}]}],"final_report":"EX-12 \"Fix parser timeout\": tests and trace attached."}
```

Submission releases your claim and moves `EX-12` to `Review` (not Done). Notify any waiting ticket once via `message_send` in that waiter's ticket context and inspect `deliveries`.

## Returns, failed-only rechecks & recovery

- **Implementation-side return** (`evidence_missing`, `not_run`, `blocked_on: "implementation"`, owner decision 24 October 2026): returns to the implementing holder as `Active` (or `Queued` if unavailable). Call `work_claim` at current revision **without scopes** for a fresh token, fix/attach, re-capture and submit.
- **Reject & failed-only rechecks** (`reject`, owner decision 19 October 2026): returns to `Queued`. Reclaim, keep open finding IDs and re-run **only failed, inconclusive or materially affected cases**; carry valid passes via `{"kind": "carried", "producer": "...", "target": "...", "sha256": "<sha256>"}`. Passing siblings complete independently.
- **No-response & takeover**: silence never releases a claim. Recover a lost token or `CLAIM_RECOVERY_REQUIRED` via `work_takeover` (`project_id`, `task_id`, current `expected_revision`, `reason`), then re-capture. If taken over, stop editing, do not submit and post a handoff note.

## Deeper references

[Work](work.md) | [Scope](start-work.md) | [Claims](claims.md) | [Submit](submission.md) | [Messages](messages.md) | [Requests](requests.md) | [Reports](reports.md) | [MCP](mcp-usage.md)
