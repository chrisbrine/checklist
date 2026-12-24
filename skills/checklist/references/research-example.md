# Read-only research example: current cost vs superseded query

Worked walkthrough for [read-only research and recommendations](research.md). Synthetic project `Demo` (`EX-`); request: audit slow ticket-list loads and recommend next steps while leaving code and the board untouched.

## 1. Scoped read-only calls

1. Check discovered tools with `service_info({})` and resolve project scope with `project_resolve({})`. If unregistered or cross-project, list authorized projects with `project_list`:

```json
{"include_archived": true}
```

2. Page current (`archived: false`) and archived (`archived: true`) tickets using `task_list`:

```json
{"project_id": "<proj>", "limit": 50}
```

   Filter narrowed searches by `text`, `triage_id`, `epic_id`, `keys` or `status_ids`, and request compact rows or named `fields`.
3. Check active and archived Triages (`triage_list` with `include_archived: true`), Epics (`epic_list`) and links (`relation_list`).
4. Inspect each candidate ticket with `task_context`:

```json
{"project_id": "<proj>", "task_id": "EX-41", "detail_level": "summary"}
```

5. Confirm timeline and evidence with `history_list`, `changes_list`, `attachment_list`, workspace source files and `/evidence/<topic>/` logs. Perform no ticket write, claim, acknowledgment, note, dispatch, build, deployment or live load test.

## 2. Overlap and evidence check

- Open `EX-41 "Index ticket comments by task_id"` (`Queued`, in `EX-T4 "Pass 4 · List speed"`, `EX-E2 "Query layer"`) matches the live comment-count subquery at `src/queries/ticket_list.sql:42-58`.
- Archived `EX-19 "Avoid full-table tag join on ticket list"` (`Done`, `archived: true`, `EX-E2 "Query layer"`) plus its `history_list` closeout, `attachment_list` metadata and current `src/queries/ticket_list.sql:14-26` confirm that the full-table tag join noted in an older `/evidence/<topic>/` report was replaced by an indexed lateral lookup.

## 3. Recommendation report

### Observed behavior

- `src/queries/ticket_list.sql:42-58` (`fetch_ticket_page`) runs a correlated `SELECT COUNT(*)` subquery over `ticket_comments` for every returned row.
- Overlap check: open `EX-41 "Index ticket comments by task_id"` (`Queued`, `EX-T4 "Pass 4 · List speed"`) already tracks adding an index for this path.

### Historical data

- An older `/evidence/<topic>/` performance note cited a full-table scan on `ticket_tags` during list loads.
- Archived `EX-19 "Avoid full-table tag join on ticket list"` (`Done`, verified via `history_list`) and current `src/queries/ticket_list.sql:14-26` show that query was **superseded** by an indexed lateral lookup; it is no longer a current performance cost.

### Assumptions

- Comment rows per ticket grow with project age, so the correlated subquery degrades on older boards.
- No live load test, production `EXPLAIN (ANALYZE)` or runtime latency probe was executed under this read-only request.

### Proposed changes (no action taken)

- Prioritize existing `EX-41 "Index ticket comments by task_id"` rather than opening a duplicate ticket.
- If requested separately, benchmark `fetch_ticket_page` on a disposable fixture before deciding whether a cached comment count is also needed.
- No ticket write, claim, acknowledgment, note, dispatch, build, deployment or live load test was performed or initiated.

### Coverage & gaps

- **Pagination**: open `task_list` finished in 1 page (`has_more: false`); archived `task_list` stopped after page 1 (`has_more: true`, `next_cursor` unfollowed), so older archived overlaps beyond row 50 were not checked.
- **Tools & grants**: `task_find_related` was absent from session discovery, so overlap checks used `task_list` (`text`), `triage_list` (`include_archived: true`) and `relation_list`; `diagnostics_summary` returned `FORBIDDEN`.
- **Evidence**: attachment bytes were not read (`attachment_list` metadata only), and host DB stats were not queried because host diagnostics were not requested.
