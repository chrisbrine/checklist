# Route Checklist work by intent

Use only discovered session tools (`service_info` reports `tool_catalog.current`, role/channel limits and `worker_skill`). Omit `command_id` on new writes; reuse only for retries after `command_status`. Cite `KEY "Title"`.

## Intent table

| Intent | First read (no write) | Write starts at | Guide |
|---|---|---|---|
| Named ticket | `project_resolve`, `task_context` (`context_versions`) | `work_claim` before exploring (honor gates), `work_scope_adjust`, `work_checkpoint` | [Start](quick-start.md), [Route](review-route.md) |
| Assigned work | `project_resolve`, `my_work`, `changes_list`, `task_list` | None until acting (`work_claim`, `work_checkpoint`, `message_ack`) | [Worker](worker-guide.md) |
| Resume | `service_info`, `work_resume`, `changes_list`, `command_status` | `work_claim`, `work_takeover`, `triage_orchestrate` (`resume`/`takeover`, `checkpoint`), `policy_acknowledge`, `message_ack` | [Claims](claims.md), [Handover](orchestration-handover.md) |
| Actionable inbox | `session_inbox` (`view:"actionable"`/`notification_ref`), `message_mentions_prepare`, `message_delivery_list` | `message_ack` (never satisfies `expects_reply`), `message_send` (`reply_to`/`mention_target`) | [Inbox](messages-workflow.md) |
| Parallel planning | `triage_parallel_suggest`, `work_reservations_preview`, `task_bulk_edit` (`preview:true`) | `triage_orchestrate` (`start`), `group_membership`/`task_bulk_edit` (`preview:false`), `batch_prepare` -> `batch_claim`, `work_claim`, `work_wait_record` | [Coord](coordinator-guide.md), [Triages](coordinate-triages.md) |
| Triage overview | `triage_overview`, `work_wait_list`, `work_health_get` | `triage_orchestrate` (`checkpoint`), `wait_notice_prepare` -> `wait_notice_send`, `message_send`, `work_takeover` | [Health](coordinate-health.md), [Waiters](coordinate-waiters.md) |
| Cooperative handoff | `work_handoff_prepare`, `session_list` | `work_handoff_offer` (`work_handoff` `withdraw`), target `work_handoff_accept` | [Handoffs](handoffs.md) |
| Delegation | `task_context`, `session_list`, `work_reservations_preview` | Parent `work_delegate` (launches nothing), child `work_child_accept` (`work_release` before close) | [Handoffs](handoffs.md) |
| Submission | `work_submit_prepare`, `work_validate`, `task_context` | `attachment_add`, `work_source_capture` (`operation_wait`), `work_submit`/`batch_submit` (to `Review`, not Done) | [Submission](submission.md), [Reports](reports.md) |
| Independent review | `task_context`/`review_batch_inputs`, pre-claim `review_context` (`review_prepare` starts nothing) | `work_claim` (`phase:"review"`)/`batch_claim`; post-claim `review_context`, `review_prepare_assessment`, `work_validate`; `review_evidence_add`, `review_record`/`batch_review_record` (`review_draft_save` -> `review_draft_submit`) | [Reviewer](reviewer-guide.md), [Review](review.md) |
| Triage outcome | `triage_outcome`, `wait_notice_prepare` | `wait_notice_send`, `batch_complete_passing`/`task_complete` (`passed_but_held`), `batch_retriage_remaining`, `triage_orchestrate` (`finish`) | [Closeout](closeout.md) |
| External intake | `integration_providers`, `integration_list`, `integration_status`, `external_item_get` | `integration_connect`, `integration_link_create`, `integration_check_start`, `external_item_link` | [Intake](external-intake.md) |

## Missing capabilities

- Never call an absent tool. Check `service_info`: `READ_ONLY_CLI_CHANNEL` needs an enrolled MCP session; missing set tools mean no grant (hand off or ask an authorized session).
- `Needs agent_rule_changes (else CODE)` means owner-only rules; do not retry, ask via `human_request_create` ([requests](requests.md)).
- If `tool_catalog.current` is `false`, start a new conversation. If a convenience read is absent, state the limit and use discovered primitives (`task_context`, `task_list`, `triage_list`, `session_inbox`), keeping rules intact.

## References

[Handoffs](handoffs.md) | [MCP](mcp-usage.md) | [Tool sets](tool-sets.md) | [Setup](setup.md) | [Diagnose](diagnose.md) | [Deploy](deploy.md)
