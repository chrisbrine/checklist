# Read-only research and recommendations

Use to investigate a problem, audit performance, compare designs or identify work outside the backlog while leaving implementation and the board untouched. Example: [current cost vs superseded query](research-example.md).

## Read-only boundary

- Call only discovered read-only tools (`readOnlyHint: true`; [tool sets](tool-sets.md)); check `service_info({})` if `tool_catalog.current` is false or grants seem missing.
- Without a separate request, neither perform nor suggest running any ticket write, claim, checkpoint, handoff, takeover, note, acknowledgment, agent dispatch, build, deployment, config/schema edit or live load test.
- Container CLI `/shared/bin/checklist` (`/shared/run/checklist-host-ro.sock`) refuses writes (`READ_ONLY_CLI_CHANNEL`); enforce the same rule in MCP sessions.

## 1. Select project

- Call `project_resolve({})` first (never `workspace_path`). On `"ambiguous"`, confirm `project_id` from `candidates`.
- On `"unregistered"` or cross-project scope, call `project_list({"include_archived": true})` (omit flag for active projects only).

## 2. Search current and archived work

Pass `project_id`, prefer compact rows or `fields`, and page with `cursor` and `limit`.

- **Tickets**: `task_list` for open (`archived: false`) and archived (`archived: true`) tickets (`text`, `triage_id`, `epic_id`, `keys`, `status_ids`).
- **Triages, Epics & links**: `triage_list` (`include_archived: true`; `detail_level: "full"` or `fields`), `triage_overview`/`triage_outcome`, `epic_list` (at most one of `epic_id`, `key`, `cursor`) and `relation_list`.
- **Details, history & deltas**: `task_context` (`"summary"` first, `"full"` + `history_cursor` if needed; reuse `context_versions`), `task_get`, `history_list` (one subject: `task_id`, `triage_id`, `epic_id`, `conversation_id` or `entity`) and `changes_list` (`scope: "task"` or `"triage"`, `start_from`; never acknowledges deliveries).
- **Overlap helpers (when discovered)**: `task_find_related` (`include_archived: true`, `keywords`, `paths`) or `work_impact_preview` (`paths`, `include_completed: true`).

## 3. Check overlaps, evidence and citations

- Check each finding against open tickets (Draft, Queued, In progress, Review), closed/archived tickets and active, planned or archived Triages. Label it **already tracked**, **overlap/regression** or **outside the backlog**; never suggest duplicating an open ticket.
- Consult authorized sources only: workspace files, `/evidence/<topic>/`, read-only shared memory, `policy_get`, `taxonomy_get`, `project_settings_get`, `human_request_get`, `diagnostics_summary` (if granted) and `attachment_list`.
- For verified attachment bytes without changing flags or uploading, see [reports](reports.md#verify-before-cleanup) (note read-only CLI limits). For authorized Nalgrove probes, logs or `db-inspect`, see [diagnose](diagnose.md) and [measurements](recommended-practices-checks.md#measurements).
- Cite tickets, Triages and Epics as `KEY "Title"` and code as `path/to/file.ext:line` (plus symbol/query and revision or date). Never expose secrets or private paths.

## 4. Separate claims and report gaps

Label five sections:

- **Observed behavior**: directly verified in current source, tool replies or current logs (`path:line`, command or time).
- **Historical data**: closed/archived tickets (`KEY "Title"`), `history_list` records or older notes; verify against current source before calling a past issue active.
- **Assumptions**: unverified workload estimates, hypotheses or unmeasured conditions.
- **Proposed changes**: optional follow-up options awaiting a separate request (never executed).
- **Coverage & gaps**: note pagination truncation (`has_more: true`, `truncated: true`, unfollowed `next_cursor`/`history_cursor`, pages read), unsearched archives, missing grants (`FORBIDDEN`/`NOT_AUTHORIZED`, omitted projects), unavailable/stale tools, unreadable attachments and unrequested host diagnostics.
