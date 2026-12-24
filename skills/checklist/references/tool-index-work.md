# Work: discovery, tickets, claims and submission

Generated from maintained catalog (`Work`, 24 tools). Back: [tool index](tool-index.md) · [lookup guide](tool-index-lookup.md).
Confirm live presence and schema via current discovery; omit `command_id` on new writes. Grants no authority.

| Tool | Required selectors | Purpose | Route |
| --- | --- | --- | --- |
| `changes_list` | — | Read meaningful changes | [quick-start](quick-start.md) |
| `my_work` | — | Read your prioritized start-of-turn assigned-work summary | [quick-start](quick-start.md) |
| `policy_acknowledge` | `project_id`, `attempt_id`, `claim_token`, `reason` | Acknowledge the pending project policy for your claim | [mcp-usage](mcp-usage.md) |
| `project_list` | — | List the projects you hold a grant for | [start-work](start-work.md) |
| `project_resolve` | — | Read this conversation's project resolution | [start-work](start-work.md) |
| `service_info` | — | Read this build's capabilities and your authenticated session | [quick-start](quick-start.md) |
| `task_context` | `project_id`, `task_id` | Read one ticket's working context by project_id and task_id | [start-work](start-work.md) |
| `task_create` | `project_id`, `epic_id`, `title` | Create a ticket with title and its primary epic_id | [start-work](start-work.md) |
| `task_edit` | `project_id`, `expected_revision`, `patch`, `task_id` | Edit a ticket's fields through patch at its expected_revision | [start-work](start-work.md) |
| `task_find_related` | `project_id` | Compare a proposed change against existing and completed work | [start-work](start-work.md) |
| `task_get` | `project_id` | Read one ticket's record | [start-work](start-work.md) |
| `task_list` | `project_id` | List project tickets | [start-work](start-work.md) |
| `work_checkpoint` | `project_id`, `attempt_id`, `claim_token`, `progress` | Record progress and optional structured handoff details | [claims](claims.md) |
| `work_claim` | `project_id`, `expected_revision`, `task_id` | Claim one Ready ticket or one exact review request | [claims](claims.md) |
| `work_health_respond` | `project_id`, `expected_revision`, `request_id`, `task_id` | Answer a work health request with progress, known_wait or both | [coordinate-health](coordinate-health.md) |
| `work_impact_preview` | `project_id`, `paths` | Preview the bounded, read-only impact of proposed file | [claims](claims.md) |
| `work_release` | `project_id`, `attempt_id`, `claim_token`, `reason` | Release your claim with a reason | [claims](claims.md) |
| `work_resume` | `project_id` | Return a read-only recovery summary for one ticket or Triage | [submission](submission.md) |
| `work_scope_adjust` | `project_id`, `attempt_id`, `claim_token` | Replace the complete file_scopes and lane_scopes reservation | [claims](claims.md) |
| `work_source_capture` | `project_id`, `attempt_id`, `attempt_revision`, `task_id`, `ticket_revision` | Capture the enrolled Git workspace | [submission](submission.md) |
| `work_submit` | `project_id`, `attempt_id`, `claim_token`, `evidence_manifest` | Submit your implementation claim | [submission](submission.md) |
| `work_submit_prepare` | `project_id`, `task_id` | Assemble a read-only, editable submission draft | [submission](submission.md) |
| `work_takeover` | `project_id`, `expected_revision`, `reason`, `task_id` | Take over another holder's live claim, or recover your own | [submission](submission.md) |
| `work_validate` | `project_id`, `operation`, `payload` | Run a read-only preflight | [submission](submission.md) |
