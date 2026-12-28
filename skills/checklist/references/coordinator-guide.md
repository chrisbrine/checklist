# Coordinator guide

[Reuse workers, group progress and refresh changes once](efficient-rounds.md). Omit `command_id` on new writes. One conversation orchestrates at most one Triage per project; each ticket joins at most one Triage, status changes keep membership, Active shows only In progress tickets.

1. **Start Triage & bulk preview/apply (`triage_orchestrate`, `task_bulk_edit`)**: `triage_orchestrate` (`action:"start"`, plan `triage_id` + `expected_revision`, or `name:"Pass 1"`). Preview up to 200 tickets (`task_bulk_edit`, `preview:true` default):

```json
{"project_id":"<proj>","preview":true,"tasks":[{"task_id":"EX-12","expected_revision":5},{"task_id":"EX-13","expected_revision":3}],"changes":{"kind":"triage","triage_id":"EX-T4","action":"add"}}
```

Check `rows[]` for blockers and `current_membership`. Apply atomically (`preview:false`) echoing each `current_membership` as `expected_membership` (drift fails `MEMBERSHIP_CONFLICT` in `BULK_CONFLICT`, zero writes; single adds: `group_membership`; undo: `task_bulk_undo`):

```json
{"project_id":"<proj>","preview":false,"tasks":[{"task_id":"EX-12","expected_revision":5,"expected_membership":"<mem-0>"},{"task_id":"EX-13","expected_revision":3,"expected_membership":"<mem-1>"}],"changes":{"kind":"triage","triage_id":"EX-T4","action":"add"}}
```

2. **Helpers or frozen batch (`batch_prepare`, `batch_claim`, `batch_submit`)**:
   - **Helpers**: reuse eligible holders for fixes. Add tickets to your Triage first so helper `work_claim` keeps membership. Checkpoint via `triage_orchestrate` (`action:"checkpoint"`, `triage_id`, `expected_revision`, `progress`).
   - **Batch** (one session): `batch_prepare` (`phase:"implementation"`, `triage_id`, Triage `expected_revision`, `tasks:[{"task_id","expected_revision","file_scopes"}]`; unused -> `batch_discard` + `reason`) -> `batch_claim` (`batch_id`, `policy_revision`; partial -> `batch_release` + `reason`) -> `batch_submit` (live claims once; uncovered items refuse all):

```json
{"project_id":"<proj>","batch_id":"<batch>","expected_revision":1,"members":[{"attempt_id":"<att>","claim_token":"<tok>","expected_revision":6,"acceptance_revision":1,"direction_cursor":"<cur>","evidence_manifest":{"kind":"source","source_capture":{"capture_id":"<cap>","sha256":"<sha>"},"checks":[{"name":"tests","result":"passed"}]},"acceptance_evidence":[{"item":0,"evidence_refs":[{"kind":"check","name":"tests"}]}]}]}
```

3. **No-response & waiter notes**:
   - **Silence never releases a claim**, proves abandonment, completes work or counts as ack. Check `work_health_get`/`task_context` (`waiting_for_resource`) and host status first.
   - **Waiters**: on completion, handoff or blocker change, send one `message_send` in each waiter's ticket context (omit `recipient` for handlers, or `recipient:{"kind":"session","session_id":"<id>"}` from `session_list`); check `deliveries` (`queued` != `message_ack`). Resume idle subagents via host resume — no hidden loop.
   - **Takeover**: any eligible agent calls `work_takeover` (`project_id`, `task_id`, `expected_revision`, `reason`) without permission (owner, 19 Oct 2026); ends old claim/children, notifies holder, returns `takeover_context`.

4. **Review, failed-only rechecks & close**: route to non-contributor reviewer(s) ([reviewer](reviewer-guide.md)); submit a stopped reviewer's draft via `review_draft_submit` (`project_id`, `task_id`, `attempt_id`, `direction_cursor`). **Passing tickets complete independently**. **Failed-only rechecks**: rework only failed/returned tickets, re-run only failed/inconclusive/affected items; carry valid passes (producer, target, hash). Archive ticket-only threads on Done/Cancel ([work](work.md)), then `triage_orchestrate` (`action:"finish"`, `triage_id`, `expected_revision`).

[Coordinate](coordinate.md) | [Triages](coordinate-triages.md) | [Batches](coordinate-batches.md) | [Waiters](coordinate-waiters.md) | [Health](coordinate-health.md) | [Orchestrate](orchestration.md) | [Admin](administration.md)
