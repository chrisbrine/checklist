# Scoped read and context-reuse examples

Part of [context reuse and scoped reads](context-reuse.md). Use discovered reads with current IDs and cursors.

## 1. Lightweight startup and named task reads

Resolve the bound project without loading project bodies (`project_resolve`):

```json
{"detail_level":"scope"}
```

Read prioritized assigned work in one project without unrelated suggestions (`my_work`):

```json
{"project_id":"<proj>","include_suggestions":false}
```

Read one named ticket's working context without bulk history (`task_context`):

```json
{"project_id":"<proj>","task_id":"EX-12","detail_level":"summary"}
```

Save `project.context_versions` and `changes_continuation.cursor` only after processing the reply.

## 2. Warm `context_versions` reuse

Reuse sealed versions only while the full prior `brief`, `pinned_decisions`, and `policy` text remain in this conversation (`task_context`):

```json
{"project_id":"<proj>","task_id":"EX-12","context_versions":{"brief":"<brief-ver>","pins":"<pins-ver>","policy":"<policy-ver>"}}
```

Reuse the same sealed versions on a same-session resume while prior blocks remain in context (`work_resume`):

```json
{"project_id":"<proj>","task_id":"EX-12","context_versions":{"brief":"<brief-ver>","pins":"<pins-ver>","policy":"<policy-ver>"}}
```

Unchanged blocks move into `project.unchanged`; owner directions, pending approvals/requests, review findings, and relevant evidence stay visible. Omit `context_versions` after compaction, permission changes, or whenever prior text is unavailable.

## 3. Selected list fields and unarchived Triages

For status alone batch up to 200 exact keys in one project (`task_list`):

```json
{"project_id":"<proj>","keys":["EX-12","EX-14"],"fields":["status_name"],"limit":2}
```

Match by key through all pages. Missing rows stay unknown. Check archive scope. Read fresh `task_context` before acting.

Request only needed row fields for a Triage's tickets; `id`, `key`, and `revision` are always included (`task_list`):

```json
{"project_id":"<proj>","triage_id":"EX-T4","archived":false,"fields":["title","status_name","pickup_eligible"],"limit":25}
```

Read active and plan Triages without archived history (`triage_list`):

```json
{"project_id":"<proj>","include_archived":false}
```

Add `fields` (for example `["name","member_count","task_ids"]`) for smaller rows, pass `triage_id` or `key` for one exact Triage (archived or active), or pass `include_archived:true` only for explicit history.

## 4. Changed-member reads with a valid cursor

Take one baseline Triage snapshot and retain its `snapshot_cursor` (`triage_overview`):

```json
{"project_id":"<proj>","triage_id":"EX-T4","limit":25}
```

Poll only members changed since that baseline (`triage_overview`):

```json
{"project_id":"<proj>","triage_id":"EX-T4","since_cursor":"<snapshot-cursor>","changed_only":true}
```

Read meaningful Triage changes since a saved continuation or previous `next_cursor` (`changes_list`):

```json
{"project_id":"<proj>","triage_id":"EX-T4","cursor":"<changes-cursor>","limit":50}
```

Read meaningful ticket changes from a retained continuation cursor (`changes_list`):

```json
{"project_id":"<proj>","task_id":"EX-12","cursor":"<changes-cursor>","start_from":"last_resume","limit":50}
```

On `CURSOR_RESET` or `ANCHOR_UNAVAILABLE`, discard the stale cursor and take a fresh snapshot.

## 5. Explicit history requests

Page complete ordered ticket history only when historical events or notes are needed (`history_list`):

```json
{"project_id":"<proj>","task_id":"EX-12","limit":50}
```

For scoped event history, pass `start_from: "beginning_of_history"` to `changes_list` (pre-creation project history stays excluded for tickets), or `detail_level: "full"` with `history_cursor` to `task_context`.

[Rules & fallbacks](context-reuse.md) | [Quick start](quick-start.md) | [Worker](worker-guide.md) | [Coordinator](coordinator-guide.md) | [MCP](mcp-usage.md)
