# Human requests and answers

Agents decide engineering, process and repo matters (commits, pushes, cadence, merge order, review routing, wording). Read earlier owner answers before creating a request; covered requests refuse without `supersedes_answer_id` and non-empty `supersede_reason`.

## Plain English for the owner (24 Dec 2026)

Write every owner-facing "For You" / "Needs You" item (title, explanation, questions, options, follow-ups, owner summaries) in short, everyday plain English for a non-technical owner:

- Lead with the decision needed, your recommendation, and what changes (impact and risk).
- Omit raw SHA-256 hashes, internal UUIDs/IDs, file paths, container/unit names, flags, and code jargon. Keep proof in ticket notes/attachments; include a command only when the owner must copy-paste and run it.
- Keep options short and distinct; do not stack an extra required approval checkbox on top of a single choice unless a separate approval is truly needed.
- **Bad:** "Approve systemd unit garage-tls-renew.timer (--on-calendar daily, sha256 a9f3...c2, /etc/caddy/Caddyfile) and confirm Q2 required approval?"
- **Good:** "Renew the storage certificate automatically? Recommended: Yes - keeps uploads working with no downtime (proof in ticket notes). Choices: 'Yes, renew automatically (Recommended)' / 'No, renew by hand'."

## Creating and revising requests

Put genuine owner questions in a Checklist Human Request on the ticket; check earlier requests/answers first. Prepare the concrete artifact before design approval. If the owner answers in chat (Codex, Claude, Gemini), record an attributed relay with its real source, never a fabricated `human_ui` answer. Use out-of-app clarification only if Checklist is unavailable or the owner asks.

Use `human_request_create` for real human dependencies (one active blocking request per task: questions/options/custom text, file/directory requests, manual commands); state why it blocks work. Image/build approval binds `review_request_id`, manifest, immutable attachment ID/checksum or build fingerprint, and request revision; agent reviewers block/release before human approval claims the verification slot. **Not checked** stays pending. Replacement candidates need a revised target, clearing Approve/I ran it/check selections while keeping the old draft.

Need clarification and Cannot do this keep the dependency open until revised/withdrawn/waived. Snooze is personal, not an answer or status change. A validated answer clears the dependency and notifies handlers without claiming a command ran or bypassing gates. Requester exit keeps answers for pickup.

## Receiving and reading answers (CL-709)

When tool data has `_checklist.pending_human_answers`, use its IDs to read the request/answer; read via `session_inbox` and ack only your copy. Refresh authority/dependencies and notify waiters once when the next action changes. Notices are pickup hints, never grants, claims, acks or wake proof (no polling). Live enrolled Claude/Gemini threads in the pinned T3 container or verified Claude Desktop endpoints may wake; other idle sessions use pickup ([the route that starts a turn](coordinate-wakes.md)).

Owner answers deliver chosen option(s) and verbatim text to each authorized handler's `session_inbox` (requester, active holder including after `work_takeover`, active Triage orchestrator including after `triage_orchestrate takeover`) in `message.body` and `message.human_response` (`answers[].options`, `option_ids`, `selected_options`, `custom_text`, `text`, `result`, `files`, `explanation`).

To read any request later, get `request_id` from `task_context(project_id, task_id, detail_level="full")` (`record_type="request"` or `pending_requests`) or `session_inbox` (`human_request_id`), then call `human_request_get(project_id, request_id)` (Work tool for `worker`, `reviewer`, `orchestrator`). It returns request, options, `form_history`, and responses with `selected_options` and verbatim text, omitting owner-only fields under project, capability, ticket-bound, and non-trashed scope.
