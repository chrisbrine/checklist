# Messages and queued writes

Use `message_send` for attributed notes/replies and `session_list` for enrolled coworkers in scope (see [coworker contact](coordinate-contact.md)). Keep the current ticket as context where possible, omit `command_id` on new MCP writes, acknowledge your own deliveries with `message_ack`, and address requires-action directions before submission. Do not change assignment merely to send a note or send unrelated external communications.

### Scoped lookup and direct notes

Find active enrolled sessions with `session_list` (add `task_id` for one ticket; pass `next_cursor` as `cursor` to page):

```json
{"project_id": "<project-id>", "task_id": "CL-12"}
```

- **Current handlers**: omit `recipient` on `message_send` (`{"project_id": "<project-id>", "task_id": "CL-12", "body": "..."}`) to notify the ticket holder (with accepted subagents) and Triage orchestrator.
- **Unassigned ticket**: with no active holder or Triage orchestrator, omitting `recipient` saves history with `delivery_status: "saved_for_pickup"` and `deliveries: []`. To notify a coworker on an unassigned or Done ticket, pick their active `session_id` from `session_list` and pass `recipient` to `message_send`:

```json
{"project_id": "<project-id>", "task_id": "CL-12", "recipient": {"kind": "session", "session_id": "<session-id>"}, "body": "CL-12 \"Title\" is ready for pickup."}
```

- **Duplicate labels and missing recipients**: never guess from a display label. Disambiguate duplicate `session_list` labels by `id`, `provider`, `state`, `last_seen` or ticket attachment (or ask the human). If no active session matches, report it; unknown, ended or foreign `recipient.session_id` refuses with `FORBIDDEN`. Confirm returned `deliveries` names the intended `recipient_session_id` (`delivery_status: "queued"`).

### Ordinary comment mentions

Call `message_mentions_prepare` before sending a ticket note/reply containing `@` tags (`@CL-12`, `@<session-id>`, or `@{Worker label}`). Sending tags without `mention_target` refuses with `MENTION_PREPARATION_REQUIRED`. Tag only needed conversations; replying grants no subscription.

```json
{"project_id": "<project-id>", "task_id": "CL-12", "body": "Please check @{Worker label}"}
```

- **Prepared (`state: "prepared"`)**: call `message_send` with `mention_target`, the unchanged `body` (and same `reply_to`), and no `recipient`:

```json
{"project_id": "<project-id>", "task_id": "CL-12", "body": "Please check @{Worker label}", "mention_target": "<token>"}
```

- **Duplicate labels (`state: "needs_selection"`, token `state: "ambiguous"`)**: inspect `tokens[i].candidates` (cross-check `session_list` or ask the human), then re-call `message_mentions_prepare` with `selections`:

```json
{"project_id": "<project-id>", "task_id": "CL-12", "body": "Please check @{Worker label}", "selections": [{"start": 13, "end": 28, "target": {"kind": "session", "session_id": "<session-id>", "authorization_generation": "<gen>"}}]}
```

- **Missing recipient (`state: "needs_selection"`, token `state: "not_found"`, `candidates: []`)**: no token is issued; check `session_list` and fix/drop the tag or report the missing recipient.

Untagged comments notify current handlers (or `saved_for_pickup` when unassigned). Tagged top-level comments notify current handlers plus selected tags; tagged replies notify only selected tags. Refresh after `RECIPIENT_CHANGED`; `saved_for_pickup`, `queued` and a prepared token are not `message_ack`.

### Queued write receipts

When a write returns `command_outcome:"queued"`, retain its original method, parameters, UUID and inputs, and check `command_status` with that UUID and project scope. Queueing grants no claim, verdict, completion or delivery. For `state:"applied"`, read `result` as the outcome; if `retry_original:true`, replay the identical command once to refresh credentials. Handle `failed` errors; for `unknown` or expired results, retain intent and inspect current state. Use bounded checks with no background schedule or model runtime.
