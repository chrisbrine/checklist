# Messages and queued writes

Use `message_send` for attributed notes/replies and `session_list` for enrolled coworkers in scope ([coworker contact](coordinate-contact.md)). Keep the current ticket as context, omit `command_id` on new writes, ack deliveries with `message_ack`, and address requires-action directions before submit. Never change assignment just to send a note or send unrelated external communications.

### Scoped lookup and direct notes

Find active enrolled sessions via `session_list` (add `task_id` for one ticket; pass `next_cursor` as `cursor` to page):

```json
{"project_id": "<project-id>", "task_id": "CL-12"}
```

- **Current handlers**: omit `recipient` on `message_send` (`{"project_id":"<project-id>","task_id":"CL-12","body":"..."}`) to notify the holder (with accepted subagents) and Triage orchestrator.
- **Unassigned/Done ticket**: omitting `recipient` saves history (`delivery_status:"saved_for_pickup"`, `deliveries:[]`). To notify a coworker, pick their active `session_id` from `session_list` and pass `recipient` to `message_send`:

```json
{"project_id": "<project-id>", "task_id": "CL-12", "recipient": {"kind": "session", "session_id": "<session-id>"}, "body": "CL-12 \"Title\" is ready for pickup."}
```

- **Duplicates & missing recipients**: never guess from a label. Disambiguate `session_list` duplicates by `id`, `provider`, `state`, `last_seen` or attachment (or ask the human). Report missing sessions; unknown/ended/foreign `recipient.session_id` fails `FORBIDDEN`. Confirm `deliveries` names the exact `recipient_session_id` (`delivery_status:"queued"`).

### Ordinary comment mentions

Call `message_mentions_prepare` before sending a ticket note/reply with `@` tags (`@CL-12`, `@<session-id>`, `@{Worker label}`); untargeted tags fail `MENTION_PREPARATION_REQUIRED`. Tag only needed sessions; replying grants no subscription.

```json
{"project_id": "<project-id>", "task_id": "CL-12", "body": "Please check @{Worker label}"}
```

- **Prepared (`state:"prepared"`)**: call `message_send` with `mention_target`, unchanged `body` (and `reply_to`), and no `recipient`:

```json
{"project_id": "<project-id>", "task_id": "CL-12", "body": "Please check @{Worker label}", "mention_target": "<token>"}
```

- **Duplicate labels (`state:"needs_selection"`, `state:"ambiguous"`)**: inspect `tokens[i].candidates` (cross-check `session_list` or ask the human), then re-call `message_mentions_prepare` with `selections`:

```json
{"project_id": "<project-id>", "task_id": "CL-12", "body": "Please check @{Worker label}", "selections": [{"start": 13, "end": 28, "target": {"kind": "session", "session_id": "<session-id>", "authorization_generation": "<gen>"}}]}
```

- **Missing recipient (`state:"not_found"`, `candidates:[]`)**: no token issued; check `session_list` and fix/drop the tag or report it.

Untagged comments notify current handlers (`saved_for_pickup` if unassigned). Tagged top-level comments notify handlers + selected tags; tagged replies notify only selected tags. Refresh after `RECIPIENT_CHANGED`; `saved_for_pickup`, `queued` and a token are not `message_ack`.

### Queued write receipts

On `command_outcome:"queued"`, retain original method, args, UUID and inputs, and check `command_status` with that UUID and project scope. Queueing grants no claim, verdict, completion or delivery. For `state:"applied"`, read `result`; if `retry_original:true`, replay the identical command once to refresh credentials. Handle `failed`; for `unknown`/expired, inspect current state. Bounded checks only — no background schedule or model runtime.
