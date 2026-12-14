# Historical Swift catalog snapshot and live Rust server notes

Part of [orchestration](orchestration.md). Next: [remaining commands](orchestration-support-commands.md).

**Active deployed Rust server (`server/`, `checklist-api-registry`):** always inspect the live discovered MCP catalog (`tools/list` or `/shared/bin/checklist tools`). On the deployed server, omit `command_id` on new MCP writes (`COMMAND_ADMISSION_REQUIRED` on client UUIDs), project-scoped tools accept canonical UUIDs or keys (`KEY-123`, `KEY-E1`, `KEY-T1`), and the CL-125/CL-248 Triage orchestrator rules below remain in force.

**Historical local Swift snapshot (22 & 27 October 2026, retired at cutover 10B):** the table below originally audited the legacy local Mac Swift CLI catalog against `Catalog.swift`, `Groups.swift`, `Batches.swift`, `WorkAuthority.swift`, `TriageTransitions.swift` and `Communication.swift`, reflecting CL-125 membership and CL-248 routing in build 219 (repo contract: `docs/triage-orchestrators.md`). Re-discover on the live server used for a pass; some schemas leave nested member constraints to server validation.

| Discovered command | Supported use and boundary |
| --- | --- |
| `triage_create` | Creates a Triage, which is a plan until an orchestrator starts it; does not launch/assign workers. |
| `triage_orchestrate` | `start`, `checkpoint`, `finish`, reasoned `takeover` and verified same-conversation `resume`; identity comes from the caller. One current coordinator per Triage; no participant group or cross-Triage responsibility registry. |
| `triage_transition` | Exact group revision and per-member revisions; one status for every current member, all or none. Cannot enter Active or Review without their work workflows. Ordinary transitions retain memberships; Done or cancel removes those members; completion still needs exact gates. No worker dispatch. |
| `group_membership` | Revision-checked adds/removes. A ticket in any status, In progress included, can be added; the add follows the one-Triage-per-ticket and orchestrator rules, and an old `phase` input is ignored (a Triage has no phase). Later edits do not rewrite frozen batches or transfer claims. |
| `batch_prepare` | Freezes selected current members, phase, scopes, revisions/policy and review targets; rehearses claim guards without acquiring claims. |
| `batch_claim` | Claims the complete frozen selection for the actual caller; requires the preparation's positive `policy_revision`. Retains membership. No multi-recipient dispatch or token sharing. |
| `batch_submit` | Actual holder submits every remaining live implementation claim with its own evidence; atomic validation. Submission keeps each member in its implementing Triage and records that Triage as its return Triage. |
