# Fewer interruptions during a round

Use the current host and granted Checklist tools. [Select only needed schemas](tool-sets.md). For mixed updates use the [coordinator plan](orchestration.md#one-plan-per-burst). For a single question take the narrow read directly. Never poll.

## Before dispatch

1. Check current claims, scope and contributor history. Leave active work with its holder. An unknown state requires a host check. Silence never releases work.
2. Keep related fixes with the same eligible worker if authority, context and scope still match. Steer running work once or resume an idle worker through a supported route. A follow-up to a finished child may start another task. Check the host result first.
3. For unavailable workers, incompatible scope or lost context, recover current context or choose a fresh eligible session when authorized. Resolve any old claim first. Always send review to an independent non-contributor. Keep passing cases unless inputs changed.
4. Handoff example — EX-12 "Repair paging", revision 8. Fix the last-page reset. Recheck the two failed paging cases. Carry the unchanged access checks and report the new evidence.

## At a progress boundary

- Gather **already available** routine updates. Send one concise note per project, waiting ticket, conversation and verified recipient. Include each distinct outcome, proof and next action. Flush even one final item before yielding. Never wait for a timer or another event.
- Skip optional commentary that T3 already delivers to that recipient. T3 can still produce its own completion messages. A completion notification does not replace a required [waiter notice](coordinate-waiters.md). Deliver blockers, decisions, urgent failures and required handoffs immediately.
- Use stable event identities across retries. A planned send is pending. On reconnect, reconcile unknown outcomes with the original command before retrying. Keep delivery, acknowledgment and evidence references separately. Late events remain history and cannot overwrite a newer revision.

## Status only

For counts use `triage_list` with the exact key and fields `member_count`, `member_counts_by_status`. For known tickets use one project-scoped [key lookup](context-reuse-examples.md) before opening details. Never claim or clear a blocker from a status alone.

## After a notice

Use the host completion result once. Avoid a parallel status check or another thread read for the same answer. Do not poll active delegates. Act on urgent information first.

1. Serialize refreshes. Discard a late response if its scope or starting cursor no longer matches. Keep one complete `triage_overview` with its `snapshot_cursor`. For a burst, refresh once with `since_cursor` and `changed_only:true`. Keep the original scope and filters through every page. Use `page.next_cursor` until `has_more` is false.
2. Merge by task ID. Remove exited members, apply additions and revisions, and inspect changed waits and owner decisions. An empty delta proves no completion or acknowledgment. Fetch [summary context](context-reuse.md) only for affected tickets or required claims.
3. Replace the saved snapshot only after all pages succeed. Drop it after compaction, lost content, changed grants, session or project. On a missing or reset cursor take a fresh scoped snapshot. If only cursor tracking is truncated, keep complete results and refresh cold next time. A refusal never authorizes another route.
4. On `members_truncated` the overview can omit members beyond 200 even when every page arrived. The helper raises `MEMBERS_TRUNCATED`. Discard the snapshot and cursor. Page `task_list` by the same project and Triage through the last cursor, including archived tickets if applicable. Check scoped `task_context` for outstanding blockers and owner decisions before dispatch. Keep unresolved coverage explicit until verified. Repeating the capped overview cannot fill the gap.
