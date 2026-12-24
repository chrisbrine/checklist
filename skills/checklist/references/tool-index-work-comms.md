# Work: attachments, notes, requests and operations

Generated from maintained catalog (`Work`, 21 tools). Back: [tool index](tool-index.md) · [lookup guide](tool-index-lookup.md).
Confirm live presence and schema via current discovery; omit `command_id` on new writes. Grants no authority.

| Tool | Required selectors | Purpose | Route |
| --- | --- | --- | --- |
| `attachment_add` | `project_id`, `task_id` | Attach a file or report to the ticket named by task_id | [reports](reports.md) |
| `attachment_list` | `project_id`, `task_id` | List the attachment metadata of the ticket named by task_id | [work](work.md) |
| `attachment_read` | `project_id`, `attachment_id` | Read an attachment by attachment_id | [work](work.md) |
| `attachment_read_release` | `project_id`, `read_hold_id` | Close your own reader lease by read_hold_id | [work](work.md) |
| `attachment_update` | `project_id`, `attachment_id` | Change one attachment by attachment_id at its revision | [work](work.md) |
| `command_status` | `project_id`, `command_id` | Read your durable command receipt by its original command_id | [driven-helpers](driven-helpers.md) |
| `history_list` | `project_id` | Read ordered events, notes and provenance | [messages](messages.md) |
| `human_request_cancel` | `project_id`, `expected_revision`, `request_id` | Withdraw a pending owner request with an optional reason | [requests](requests.md) |
| `human_request_create` | `project_id`, `task_id` | Ask the owner on a ticket in short plain English | [requests](requests.md) |
| `human_request_get` | `project_id`, `request_id` | Read one Human Request of this project | [requests](requests.md) |
| `human_request_revise` | `project_id`, `expected_revision`, `patch`, `request_id` | Revise your pending owner request in short plain English | [requests](requests.md) |
| `human_request_snooze` | `project_id`, `expected_revision`, `request_id` | Set or clear the snoozed state of a pending owner request | [requests](requests.md) |
| `message_ack` | `project_id`, `delivery_id` | Acknowledge one delivery addressed to you, optionally | [messages-workflow](messages-workflow.md) |
| `message_delivery_list` | `project_id`, `message_id` | Read the delivery metadata and readable timeline of one note | [messages-workflow](messages-workflow.md) |
| `message_mentions_prepare` | `project_id`, `body` | Preview scoped recipients, exclusions, deduplication | [messages-workflow](messages-workflow.md) |
| `message_send` | `project_id`, `body` | Save a note on a ticket, Triage, Epic or explicit | [messages-workflow](messages-workflow.md) |
| `operation_get` | `operation_id` | Read your durable operation by operation_id without waiting | [driven-helpers](driven-helpers.md) |
| `operation_wait` | `operation_id` | Wait up to timeout_seconds for your operation by operation_id | [driven-helpers](driven-helpers.md) |
| `session_attach_task` | `project_id`, `task_id` | Attach your own conversation to an open ticket so you receive | [messages](messages.md) |
| `session_inbox` | — | Read your own current deliveries and messages, paged | [messages-workflow](messages-workflow.md) |
| `session_update` | `project_id`, `expected_revision` | Update your verified session at its expected_revision | [messages](messages.md) |
