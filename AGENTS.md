# Checklist project instructions

## Current phase

Read [README.md](README.md), [server plan](docs/server/plan.md) and [implementation status](docs/implementation-status.md) before work. Active production runs the Rust server (`server/`, PostgreSQL 19 + Garage 2.6 S3 + `checklist-transfer-edge` + `checklist-web-gateway`), the macOS client (`apps/macos/`, `ChecklistApp` + signed Rust `checklist` CLI), the private web client (`apps/web/`, `checklist-web-core` Wasm) and container/machine-host MCP brokers for Claude, Codex, and Gemini. On 28 December 2026 (owner decision, CL-1017/CL-1022), the Cutover-10B rollback window ended and the retired root local Swift/SQLite app (`Sources/`, `Tests/`, `Package.swift`), legacy helper scripts, and Cutover-10B move crates/gates were removed from the tree (preserved in git history). Use only discovered tools; omit `command_id` on new MCP writes. Personal-assistant/Dot integration is cancelled (owner, 22 October 2026; CL-3, CL-22): keep historical contracts/source only and assistant UI/grants disabled; never install or qualify it without a new explicit owner instruction.

Do not modify external source projects or migrate their checklists. Use the service for live changes; never edit PostgreSQL or any live store directly. Deploys, enrollments, subscriptions, model launches or schedules require authorization. Historical local receipts and installation-specific authorizations stay private and ignored; never distribute them as defaults or consent.

## Product boundaries

Each short rule below points to its authoritative full text, which keeps every owner decision word for word with its date. Source capture treats `AGENTS.md`, `CLAUDE.md` and `docs/agents/*.md` as project instructions ([rule](docs/source-evidence.md#which-files-are-project-instructions-cl-627)).

### Tickets, claims, review and Triages ([full rules](docs/agents/project-rules-work.md))

- Checklist is a ticketing system built for AI agents (owner decision, 18 October 2026). Agents make routine changes through MCP; only owner answers/approvals and the `agent_rule_changes` switch stay with the trusted app.
- Draft means a ticket needs refinement. Prerequisites gate claim, pickup and completion, never Ready or queueing; link ordering-only unless the dependent needs the prerequisite Done (owner, 24 October 2026).
- Independent review uses a genuinely separate non-contributor session; changing a name, role or parameter is not independence.
- Claim and review rules (owner decision, 19 October 2026; implementation-side return, owner decision of 24 October 2026): any eligible AI claims an unclaimed ticket after `task_context`, before exploring; every verdict ends the review claim, and `work_takeover` with a reason replaces a holder.
- Passing tickets complete independently. Rechecks cover only failed, inconclusive or materially affected tickets and cases.
- A Triage is the work list of one orchestrator conversation, or a plan (owner direction, 24 October 2026; CL-269). A ticket is in at most one Triage, and status changes keep membership. Add a ticket to your Triage, then hand it out.
- Combined rounds follow [combined build rounds](skills/checklist/references/coordinate-rounds.md) and the [fast round rules](skills/checklist/references/coordinate-fast-rounds.md) (owner direction, 24 October 2026); other Triage work follows [implementation and qualification](skills/checklist/references/coordinate-qualification.md).
- Active shows only tickets whose own status category is In progress (owner decision, 22 October 2026).
- An Epic is a stable subproject (one primary Epic per ticket); a Triage crosses Epics. Tabs are Tickets and Epics, plus the read-only Agents section (owner, 18 Nov & 1 Dec 2026; grants no authority); live browser readers derive full owner scope from `checklist.projects` up to 2,048 projects, with no separate `browser_reader` grants (owner, 13 & 29 Dec 2026; CL-591/592/1032).
- Write every "For You" item (Human Request titles, explanations, questions, options, follow-ups, summaries) in short plain English (owner, 24 December 2026; CL-838 `a0c720e2`): lead with the decision, recommendation and impact; drop hashes, IDs, paths, flags and jargon; skip redundant stacked approvals.

### Installation, cleanup and test data ([full rules](docs/agents/project-rules-cleanup.md))

- Before replacing a working installation after storage or migration changes, qualify staged code on an owned store copy or service gate; never repair a live database by hand.
- Server deploys use `/shared/bin/checklist-deploy <sha> --wait` (closes Checklist web until reopened; [deploy](skills/checklist/references/deploy.md)); Mac client deploys use `apps/macos/scripts/deploy_mac.sh <commit>`.
- Do not let old app bundles accumulate (owner decision, 19 October 2026). Retire them to Trash (`/workspaces/.trash/` in containers, `~/.Trash` on Mac), never by permanent delete.
- Keep synthetic projects isolated in disposable test fixtures; never create them in a live installation.
- In a shared checkout work on `main`; use an isolated branch/worktree only when asked or assigned one.

### Sessions, identity and messages ([full rules](docs/agents/project-rules-sessions.md))

- Keep product invariants separate from editable project workflow policy.
- Use stable internal IDs and project-scoped display keys (`KEY-123`, `KEY-E1`, `KEY-T1`); resolve scope/ambiguity before a mutation or send.
- Workspace agents resolve their bound workspace via `project_resolve` (refuses `workspace_path`); container workers use `project_create` (CL-585) and `project_workspace_bind` (CL-586). Never fabricate a workspace.
- Named identities are verified host-owned personal assistants; workers are actual Codex, Claude, or Gemini (Antigravity) sessions. Assistants never become assignees, coordinators, reviewers or trusted answerers.
- Primary connection comes from container/machine-host CLI/MCP bootstrap, not manual Settings pairing. Never claim a draft started a turn without a host result.
- Routine coordination between enrolled sessions of the same project, task or Triage needs no per-message permission; a message never grants authority.
- Record waiters and notify each waiting ticket's handler through one scoped Checklist note.
- `message_send` recipients use `{"kind":"session","session_id":"<verified scoped session>"}`, or omit the field. Saved, queued and acknowledged are distinct.
- Named contact (cancelled 22 October 2026) stays historical; only the trusted owner channel mints human-origin notes/answers.
- Never infer completion, abandonment, review acceptance or acknowledgment from a timeout, session end or transport receipt.
- A closed conversation needs independent evidence that its native process and host registry are both gone ([work authority](docs/work-authority.md#confirmed-native-conversation-closure)).
- Keep internal global sequences private; external cursors bind to caller scope, grant generation and store incarnation.

### Started turns and runtimes ([full rules](docs/agents/project-rules-runtimes.md))

- Do not introduce hidden CLI/API runtimes, scheduled pickup or model polling. Approved routes: Mac Codex app queue route (CL-413, owner direction, 2 November 2026) and T3 container wake for live enrolled Claude threads (owner, 8 December 2026: “yes, build the T3 wake route”). Start/Open in T3 stay off (`T3_START_UNAVAILABLE`).
- An enrolled macOS agent may start a visible Codex ticket conversation with `codex_thread_start` (owner direction, 22 October 2026: "honestly you should be able to send stuff without me to codex"). Record only the host-returned thread identity.
- The orchestrator resumes an idle subagent through the host's supported operation. A queued note starts no turn except through approved native relay routes. Silence never releases a claim.
- [External integrations](docs/external-integrations.md) (owner, 28 December 2026): automatic global (48 h default, 0.1–720 h/off) and AI/owner checks are approved non-model routes; retrieved GitHub/Sentry/Gitea items start Draft with all data.

## Build and check efficiency (owner direction, 29 November 2026; [full rules](docs/agents/project-rules-cleanup.md#build-and-check-efficiency-owner-direction-29-november-2026))

Choose the fastest route that keeps quality; take a longer route only when the short one would lower quality, and say why.

- Always use modular, incremental builds: Rust `cd server && ./scripts/check.sh` / `./scripts/affected.sh` (warm `server/target/`), macOS `./apps/macos/scripts/check.sh` (fixed warm `apps/macos/.build`, updated in place via `rsync -rlc --delete`; never clone a Swift build path), web `./apps/web/build.sh` and `node --test apps/web/*.test.js`.
- Avoid cold builds (owner, 16 December 2026); parallel work never justifies one. Build in an existing warm tree (`git checkout` in place), queue builds while doing non-build work in parallel, or reuse another warm tree (park as WIP commit); never create a new worktree, `/tmp` checkout or Cargo target for speed. Build cold only when no warm route exists (toolchain or `Cargo.*`/`Package.*` change, or no warm tree can be parked) and state why before building and in the report.
- Run heavy disposable jobs (large fixture loads, rehearsals, Garage stress, multi-GB copies) through `server/scripts/heavy-job` in capped containers with bulk data on the HDD; record active caps beside performance numbers and repeat them in an isolated window ([rule](docs/agents/project-rules-cleanup.md#build-and-check-efficiency-owner-direction-29-november-2026)).
- Run only affected tests (`server/scripts/affected.sh`, `apps/macos/scripts/affected_checks.py`); a full suite is not a routine check. Use disposable PostgreSQL/Garage fixtures; run no full live backup in checks unless testing backups.
- Every implementation package passes Checklist `Review` (`work_source_capture` + `work_submit`, then independent `review_record`) before push/deploy; fix blocking findings first. Push `origin/main` only when every net change in `origin/main..HEAD` passed review; never rebase/reset shared `main`. Verify installed/native rows in In progress, then submit ([route](skills/checklist/references/review-route.md)). Measure repeated steps and remove bottlenecks.

## Code quality limits (owner direction, 2 December 2026)

Limits apply to all `server/` and `apps/macos/` code (file size, complexity, crate limits, dead code, reuse); builds fail on any violation, and a run never hands one in. See [code quality limits](docs/agents/code-quality-limits.md) and the [SQL plan build guard](docs/agents/code-quality-limits.md#sql-plan-build-guard-cl-691). Never skip `quality` or `fleet-quality`, and never edit limits, baseline or exceptions to pass.

## Authoritative documents

Server/clients: [architecture](docs/server/architecture.md), [api](docs/server/api.md), [auth](docs/server/auth.md), [ui](docs/server/ui.md), [web-client](docs/server/web-client.md), [dev-setup](docs/server/dev-setup.md). Domain/contracts: [domain](docs/domain.md), [mcp-contract](docs/mcp-contract.md), [project-customization](docs/project-customization.md), [integrations](docs/integrations.md), [acceptance](docs/acceptance.md). Legacy/cancelled: [database-storage](docs/database-storage.md), [agent-profiles](docs/agent-profiles.md), [assistant-plugin](docs/assistant-plugin.md).

Changes to one contract must update related docs, examples and validation. Run checks proving changed behavior; prepared schemas and simulated adapters do not qualify native routes. Never run ignored historical message probes routinely. See [public source](docs/public-source.md) before preparing any public bundle.

## Read before working in

| Read before working in | File |
| --- | --- |
| `server/**` | [code-quality-limits.md](docs/agents/code-quality-limits.md), [architecture.md](docs/server/architecture.md) |
| `apps/macos/**` | [code-quality-limits.md](docs/agents/code-quality-limits.md), [ui.md](docs/server/ui.md) |
| `apps/web/**` | [web-client.md](docs/server/web-client.md) |
| `skills/checklist/**` | [SKILL.md](skills/checklist/SKILL.md) |
| `script/**`, `scripts/**` | [project-rules-cleanup.md](docs/agents/project-rules-cleanup.md) |
