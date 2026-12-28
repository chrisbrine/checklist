# Context reuse and scoped reads

Keep routine reads small and project-scoped on worker and coordinator paths. See [scoped read examples](context-reuse-examples.md) for valid JSON calls.

Use one result body (`structuredContent` or parsed text). [Refresh a burst once](efficient-rounds.md).

## Small-read paths

- **Worker**: cold `project_resolve({})` (`scope` default) -> `my_work` (`project_id`, `include_suggestions:false`) -> named `task_context` (`summary` default); save `context_versions` and `changes_continuation.cursor` after reading. Warm: pass `context_versions` (`task_context`/`work_resume`) or use `changes_list` (`cursor`).
- **Coordinator**: cold `project_resolve({})` -> `triage_list` (`include_archived:false`) -> `triage_overview` (save `snapshot_cursor`) or `task_list` (`triage_id` + `fields`). Warm: `triage_overview` (`since_cursor`, `changed_only:true`) or `changes_list` (`triage_id`, `cursor`), then `task_context` with `context_versions` for changed members.
- **Opt-in broad reads**: `my_work` with `include_suggestions:true` (queue) or no `project_id` (cross-project); `detail_level:"full"` only for whole bodies or history.

## Safe reuse vs re-fetch

Reuse `context_versions` or a cursor only when session, project, permissions, `kind`, and `tag_ids` match and every reused block (`brief`, `pinned_decisions`, `policy`) or snapshot is **still verbatim in this conversation**.

**Never reuse a version when the corresponding content is unavailable.** If unsure, omit `context_versions` and fetch fresh context. Versions only shorten reads, never authorize writes. Unchanged blocks move to `project.unchanged`; owner directions (`unresolved_directions`/`new_directions`), pending approvals (`pending_requests`), findings (`unresolved_findings`), review requests, and relevant evidence stay visible.

Shortened ticket history alone is safe with `project.blocks_complete=true` and verbatim blocks.

Re-fetch without versions or cursor when needed.

- **Cold starts**: first read in a conversation or project — take a fresh snapshot.
- **Lost content after compaction**: compaction, summarization, or truncated/offloaded output drops prior context; re-read full `task_context`/`work_resume`.
- **Expired cursors**: on `CURSOR_RESET`, `ANCHOR_UNAVAILABLE`, or a lost cursor, take a fresh snapshot (`task_context`, `work_resume`, `my_work`, or `triage_overview` without `since_cursor`).
- **Changed permissions**: grant changes, re-enrollment, or caller/project switches invalidate versions and cursors; re-fetch cold and recheck `service_info`/schemas.
- **Policy or tag changes**: policy, brief, decision, `kind`, or tag edits refresh changed blocks; re-fetch cold if unchanged blocks were dropped.
- **Explicit history requests**: opt in via `triage_list` (`include_archived:true`, or exact `triage_id`/`key`), `task_list` (`archived:true`), `task_context` (`detail_level:"full"` + `history_cursor`), `changes_list` (`start_from:"beginning_of_history"`), or `history_list`.

## Fallbacks for unavailable tools

Check discovered schemas and `service_info` first; never call an unlisted tool or field.

- No `changes_list`, `changes_continuation`, or `start_from`: use `triage_overview` (`since_cursor`, `changed_only:true`), `task_context`, `history_list`, or `session_inbox`.
- No `triage_overview` (or `since_cursor`/`changed_only`): use `task_list` (`triage_id` + `fields` or compact rows) and `triage_list` (`triage_id`, `include_archived:false`).
- No `work_resume`: use `task_context` (cold when unsure) and `session_inbox`.
- No `context_versions` or `fields`: omit them; use `detail_level:"summary"` (`task_context`), compact rows + filters (`task_list`), and `project_resolve({})`, or `task_get` when no cursor/next action is needed.
- No `my_work`: use `project_resolve({})`, filtered `task_list`, and `session_inbox`.

[Examples](context-reuse-examples.md) | [Quick start](quick-start.md) | [Worker](worker-guide.md) | [Coordinator](coordinator-guide.md) | [MCP](mcp-usage.md) | [Tool sets](tool-sets.md)
