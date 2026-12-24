# Tool lookup and discovery confirmation

Back: [tool index](tool-index.md) · [tool sets](tool-sets.md) · [MCP usage](mcp-usage.md).
**Grants no authority.** Contains no host credentials or private paths. Live MCP discovery is always authoritative.

## Names-only hosts vs searchable hosts

- **Names-only host** (lazy list with bare names and no description search): read [tool index](tool-index.md) or call `service_info` once for `tool_index.sets`, open only the 1 matching section file, then inspect schemas only for the 1–3 tools you will call. Never scan all 176 schemas.
- **Searchable host** (MCP tool search over names and descriptions): search by set prefix (`Work:`, `Coordination:`, `Review:`, `Admin:`) or exact name from the intent map, then inspect only the targeted schemas.

## Worked lookups without opening every schema

| Scenario | Names-only host path | Searchable host query | Target tools to inspect | Route |
| --- | --- | --- | --- | --- |
| Service status | `service_info` -> [work](tool-index-work.md), [storage](tool-index-admin-storage.md) | `Work: service_info` or `Admin: diagnostics` | `service_info`, `project_resolve`, `diagnostics_summary` | [diagnose](diagnose.md) |
| Handoffs | Intent map -> [coord-flow](tool-index-coordination-flow.md) | `Coordination: handoff` or `delegate` | `work_handoff_prepare`, `work_handoff_offer`, `work_handoff_accept`, `work_handoff`, `work_delegate`, `work_child_accept` | [handover](orchestration-handover.md) |
| Waits | Intent map -> [coord-flow](tool-index-coordination-flow.md) | `Coordination: wait` | `work_wait_list`, `work_wait_record`, `wait_notice_prepare`, `wait_notice_send` | [waiters](coordinate-waiters.md) |
| Preparation tools | Intent map -> [work](tool-index-work.md), [comms](tool-index-work-comms.md), [coord-flow](tool-index-coordination-flow.md), [batches](tool-index-coordination-batches.md), [review](tool-index-review.md) | `prepare`, `preview` or `validate` | `work_submit_prepare`, `work_validate`, `work_handoff_prepare`, `work_reservations_preview`, `wait_notice_prepare`, `message_mentions_prepare`, `review_prepare`, `review_prepare_assessment`, `batch_prepare` | [submission](submission.md) |
| Recovery | Intent map -> [work](tool-index-work.md), [comms](tool-index-work-comms.md), [coord-flow](tool-index-coordination-flow.md) | `Work: recovery` or `receipt` or `takeover` | `work_resume`, `command_status`, `operation_get`, `operation_wait`, `work_takeover`, `work_recover`, `policy_acknowledge` | [quick-start](quick-start.md) |

## Confirming tools and schemas via current discovery

1. Check live presence in current MCP discovery (`tools/list`, host search, or exact schema file) before calling any tool.
2. Call `service_info` to check `tool_catalog.current`, `changed_tools`, live `tool_index`, and `worker_skill`; if `tool_catalog.current` is `false`, start a new conversation to refresh schemas.
3. Read the live schema for exact optional fields, enums, and broker adaptations (`attachment_add`, `import_preview`, `import_commit`, `media_intake_preview`). Omit `command_id` on new writes; reuse it only for identical unknown-outcome retries.

## When a capability is absent

- **Tool omitted from discovery:** you lack that role or grant (reviewer verdicts, orchestrator `triage_orchestrate`, or broker-local `work_source_capture`/`project_workspace_bind` without workspace access). Do not guess arguments or retry.
- **Refused with `HUMAN_CHANNEL_REQUIRED`, `FORBIDDEN`, or `POLICY_DENIED`:** check `agent_rule_changes=owner_only` or revoked grants; ask the owner via `human_request_create` or report the gap.
- **Refused with `READ_ONLY_CLI_CHANNEL`:** use authenticated MCP rather than the read-only CLI for writes.
- **Missing required route:** report the exact missing tool or refusal code and stop instead of bypassing authority.
