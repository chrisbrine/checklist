# Compact MCP tool index

Generated deterministically from the maintained Checklist catalog (193 tools across 4 sets).
**Non-authority boundary:** grants no authority, holds no host credentials or private paths, and never replaces live discovery. Confirm via current MCP discovery before calling; omit `command_id` on new writes. See [lookup](tool-index-lookup.md), [tool sets](tool-sets.md).

## By tool set

| Set | Count | Sections |
| --- | ---: | --- |
| Work | 51 | [tickets](tool-index-work.md) (24), [comms/ops](tool-index-work-comms.md) (21), [intake](tool-index-work-integrations.md) (6) |
| Coordination | 49 | [Triages/Epics](tool-index-coordination.md) (15), [batches/bulk](tool-index-coordination-batches.md) (17), [handoffs/waits](tool-index-coordination-flow.md) (17) |
| Review | 12 | [context/verdicts](tool-index-review.md) (12) |
| Admin | 81 | [projects/policy](tool-index-admin.md) (19), [storage/backups](tool-index-admin-storage.md) (21), [media](tool-index-admin-media.md) (20), [media ops](tool-index-admin-media-ops.md) (10), [integrations](tool-index-admin-integrations.md) (11) |

## By intent

| Intent | Key tools | Section | Route |
| --- | --- | --- | --- |
| Startup & status | `service_info`, `project_resolve`, `project_list`, `my_work`, `changes_list` | [work](tool-index-work.md) | [quick-start](quick-start.md) |
| Tickets & claims | `task_context`, `task_list`, `task_create`, `task_edit`, `work_claim`, `work_checkpoint`, `work_scope_adjust` | [work](tool-index-work.md) | [claims](claims.md) |
| Preflight | `work_submit_prepare`, `work_validate`, `work_handoff_prepare`, `work_reservations_preview`, `wait_notice_prepare`, `message_mentions_prepare`, `review_prepare`, `review_prepare_assessment`, `batch_prepare` | [lookup](tool-index-lookup.md) | [submission](submission.md) |
| Capture & files | `work_source_capture`, `work_submit`, `attachment_add`, `attachment_list`, `attachment_read`, `attachment_read_release` | [work](tool-index-work.md), [comms](tool-index-work-comms.md) | [work](work.md) |
| Handoffs | `work_handoff_prepare`, `work_handoff_offer`, `work_handoff_accept`, `work_handoff`, `work_delegate`, `work_child_accept` | [flow](tool-index-coordination-flow.md) | [handover](orchestration-handover.md) |
| Waits & health | `work_wait_list`, `work_wait_record`, `wait_notice_prepare`, `wait_notice_send`, `work_health_get`, `work_health_respond` | [flow](tool-index-coordination-flow.md) | [waiters](coordinate-waiters.md) |
| Recovery & ops | `work_resume`, `command_status`, `operation_get`, `operation_wait`, `work_takeover`, `work_recover`, `policy_acknowledge` | [work](tool-index-work.md), [comms](tool-index-work-comms.md) | [quick-start](quick-start.md) |
| Notes & requests | `session_inbox`, `session_list`, `message_send`, `message_ack`, `history_list`, `human_request_create`, `human_request_get` | [comms](tool-index-work-comms.md) | [messages](messages-workflow.md) |
| Triages & batches | `triage_overview`, `triage_orchestrate`, `triage_parallel_suggest`, `triage_outcome`, `group_membership`, `batch_prepare`, `task_complete` | [coord](tool-index-coordination.md), [batches](tool-index-coordination-batches.md) | [orchestration](orchestration.md) |
| Review | `review_context`, `review_prepare_assessment`, `review_evidence_add`, `review_record`, `review_draft_save`, `finding_waive` | [review](tool-index-review.md) | [review](review.md) |
| Admin & media | `project_create`, `project_workspace_bind`, `policy_get`, `diagnostics_summary`, `backup_create`, `media_round_get`, `media_suggest` | [admin](tool-index-admin.md), [media](tool-index-admin-media.md) | [admin](administration.md) |
| External intake | `integration_providers`, `integration_connect`, `integration_link_create`, `integration_check_start`, `integration_status`, `external_item_get` | [intake](tool-index-work-integrations.md), [setup](tool-index-admin-integrations.md) | [intake](external-intake.md) |
