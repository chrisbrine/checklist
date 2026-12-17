# Messaging: inbox, semantics, preview, timeline and replies

Use these messaging features during work without polling or enabling new runtimes.

## Actionable inbox and exact pointers (CL-646, CL-650)

- Call `session_inbox(view="actionable")` with optional `project_id`, `task_id`, `triage_id`, `attempt_id`, `action_types` (`unread`, `expects_reply`, `owner_direction`, `human_answer`, `changes`, or any `purpose`), `since_cursor`, `cursor`, and `limit`.
- Actionable mode returns `items[]` with each message body **once** (`items[].message`) plus all of your delivery references (`items[].deliveries`), `action_reasons`, `next_actions`, `pending_counts` (exact or explicitly bounded at 200), and a fresh `since_cursor`.
- Use `view="history"` or `view="all"` to inspect acknowledged history. An expired or mismatched cursor returns `CURSOR_RESET` preserving filters.
- Open one exact pending note directly from `_checklist.pending_notes[].read_route` or a wake pointer using `session_inbox(notification_ref=...)` or `session_inbox(project_id=..., delivery_id=...)` without downloading the full inbox. Reading never acknowledges a delivery; call `message_ack` explicitly.

## Structured message semantics (CL-647)

- Ordinary `message_send` accepts optional `purpose` (`status_update`, `question`, `blocker`, `handoff`, `dependency_ready`, `review_ready`, `decision`, `action_required`), `action_requested`, `related_task_ids` (IDs or keys), and `evidence_refs` (`{kind, id?, name?, sha256?}`).
- The service projects `purpose_label`, `text_fallback`, `related_tickets`, and `provenance` (`grants_authority: false`) across MCP, ticket history, Triage view, macOS, and web while keeping plain `body` readable on older clients.
- Agent-authored `decision`, `action_required`, or `handoff` notes never become owner approval, owner direction (`requires_action` stays owner-proof gated), assignment, or claim.

## Recipient preview and delivery timeline (CL-648, CL-440)

- Call `message_mentions_prepare` with `body` and `task_id`, `triage_id`, or `recipient` (optional `audience`, `reply_to`, `selections`) to preview exact resolved `recipients` (roles, inclusion reasons, deduplication, `delivery_capability`: `pickup_only`, `native_notification_possible`, `unavailable`, `unknown`), `exclusions`, `no_current_recipient`, and `expected_delivery_status` without sending or starting a turn.
- Pass the returned `mention_target` to `message_send` to guard against drift (`RECIPIENT_CHANGED` if recipients, generations, grants, or body change).
- Call `message_delivery_list` to read each recipient's preserved `route_receipts` history (retries/refusals/relays deduplicated on replay) and readable `timeline` milestones, or zero-copy `saved_for_pickup`/`history_only` timeline. Transport acceptance or session fencing never proves receipt (`explicitly_received` is true only after explicit `message_ack`).

## Expected responses (CL-649)

- Set `expects_reply: true` (optional `expected_reply_from`: `{"kind":"session","session_id":...}` or `{"kind":"role","role":"handler|triage_orchestrator|recipient|all_recipients"}`) on `message_send`.
- Plain `message_ack` (with or without a reaction), transport, or silence never satisfies `expected_response`.
- Answer with `message_send(reply_to=<message_id>, body=...)` (tracked per recipient across multiple recipients and handoffs). Resolve or withdraw explicitly via `expected_reply_action: "resolve" | "withdraw"` with `reply_to` (only the sender may withdraw). Reply loops (`expects_reply: true` on a reply) are refused.
- Outstanding replies appear in the sender's `my_work.outstanding_replies` and the recipient's `my_work.attention` and `session_inbox(view="actionable", action_types=["expects_reply"])`.
