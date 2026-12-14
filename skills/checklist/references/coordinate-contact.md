# Routing and coworker contact

Part of [coordination](coordinate.md).

Route only to enrolled, eligible sessions in authorized roles. Planned provider preference and actual handling session are different. Display labels never grant a role, prove review independence or identify a routable endpoint; resolve stable session identity and current enrollment. Personal-assistant integration was cancelled on 22 October 2026 (CL-3 and CL-22); assistant grants stay disabled and its historical contracts remain in `docs/assistant-plugin.md` in the repository. Do not enable an unqualified future provider, guess native endpoints or start model runtimes/recurring pickup unless the user explicitly enabled that mode. Check path/resource conflicts before launch or delegation.

## Choosing the scoped tool

- **Find enrolled coworkers**: call `session_list` with `project_id` (add `task_id` to narrow to sessions linked to or claiming one ticket; pass `next_cursor` as `cursor` to page). Active sessions only are returned unless `include_ended: true`.
- **Notify a ticket's current handlers or Triage orchestrator**: call `message_send` with `project_id`, `task_id` (or `triage_id`) and `body`, and omit `recipient`. Optionally set `audience: "holder"` or `"orchestrator"` on ordinary ticket notes.
- **Contact one specific coworker session**: resolve the session via `session_list`, then call `message_send` with `recipient: {"kind":"session","session_id":"<verified-session-id>"}`. Prefer including `task_id` so the exchange builds ticket history; omit `task_id` for a project-scoped coworker message instead of creating a fake ticket.
- **Tag coworkers or tickets inside a ticket note**: call `message_mentions_prepare` first, then pass the returned `mention_target` and unchanged `body` to `message_send` (see [messages](messages.md)).

Contact creates neither assignment nor claim. Routine coordination between enrolled sessions of the same project, task or Triage needs no per-message human permission; inspect returned `deliveries` before claiming a recipient was notified (`queued` is not `message_ack`).

## Duplicate labels, missing recipients and unassigned tickets

- **Duplicate labels**: several active sessions in `session_list` can share the same `label`. Never pick the first or most recent match silently; compare `id`, `provider`, `state`, `last_seen` and `session_list(project_id, task_id)` / `task_context`, or ask the human which session they mean, then pass that exact `session_id` to `message_send` (or pass `selections` to `message_mentions_prepare` when tagging by label).
- **Missing recipients**: if `session_list` has no matching active session in project scope (ended, revoked or another project), report the missing recipient honestly. Do not invent a session ID, switch channels or launch a model. Passing a missing, ended or foreign session to `message_send` `recipient` refuses with `FORBIDDEN`.
- **Unassigned ticket**: calling `message_send` with `task_id` and no `recipient` on a ticket with no active holder or Triage orchestrator saves history with `delivery_status: "saved_for_pickup"` and `deliveries: []` (nobody was notified). To reach a specific coworker on an unassigned or Done ticket, look up their active `session_id` with `session_list` and send with `recipient: {"kind":"session","session_id":"<verified-session-id>"}` (or prepare a tagged note via `message_mentions_prepare` and `mention_target`), then confirm `deliveries` contains that `recipient_session_id`.
