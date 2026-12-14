# Select the agent tool

Part of [orchestration](orchestration.md).

Active container and T3 Code rounds run Claude, Codex, and Gemini (Antigravity) sessions through authenticated container-host MCP brokers (`checklist-cli-container-host`), with `/shared/bin/checklist` for read-only container scripts. Historical 22 October 2026 local Mac rounds used Claude IMPLEMENTATION and REVIEWS conversations with Codex `gpt-6.1-sol` sessions. Observed choices are not universal provider defaults or permission to start new runtimes in another project.

| Tool | Recommended work | Limits to put in the brief |
| --- | --- | --- |
| T3 / container MCP sessions (Claude, Codex, Gemini) | Isolated worktree implementers, reviewers and coordinators on the deployed Rust server. | Each session proves its own identity through container-host MCP (`service_info`). Omit `command_id` on new MCP writes. Live enrolled Claude threads in T3 support the bounded T3 container wake (8 December 2026); Start/Open in T3 stay off (`T3_START_UNAVAILABLE`). Add each ticket to your Triage with `group_membership` before handing it out. |
| `codex exec` (historical Mac local-host pattern) | One bounded implementer per ticket in a fixed private workspace; fresh non-contributor check runners and reviewers. | Follow [driven sessions](driven-codex-exec.md). File-only helpers work without Checklist while parent holds the claim. For service work on macOS, run the installed CLI from the enrolled project folder and verify `service_info`. Historical Mac build 47 needed `danger-full-access` and lacked `codex exec` MCP bootstrap; `codex exec resume` did not preserve legacy Checklist authority. Add the ticket to your Triage before the helper claims it. |
| Claude subagents | Bounded analysis, planning, source inspection or disjoint file work sharing Claude context. | Record actual identity and contribution; use delegation/acceptance only with a verified enrolled child and bounded scopes. A fresh non-contributor can review when native identity and eligibility hold. Add the ticket to your Triage before the helper claims it. |
| Claude Desktop `start_session` | Deliberately selected native test subject when acceptance needs a real Claude Desktop session. | Observed `start_session` works only in owner turns; not an agent worker pool. Session start, delivery, ack and observation are separate evidence. |
| Codex app threads (macOS) | Owner-visible longer-lived coordination or interactive work through a native macOS thread. | Use in Codex prepares a composer; owner Send and actual thread connect/attach are separate receipts. Explicit native creation (`codex_thread_start`) needs a supported host result. Add the ticket to your Triage before the helper claims it. |

Use only launches already authorized for this task. Existing scoped coordination does not authorize enrollment, a provider adapter, a schedule or a hidden model runtime.
