# Checklist project instructions

## Current phase

Read [README.md](README.md), [server plan](docs/server/plan.md) and [implementation status](docs/implementation-status.md) before work. Active production runs the Rust server (`server/`, PostgreSQL 19 + Garage 2.6 S3 + `checklist-transfer-edge` + `checklist-web-gateway`), the macOS client (`apps/macos/`, `ChecklistApp` + signed Rust `checklist` CLI), the private web client (`apps/web/`, `checklist-web-core` Wasm) and container/machine-host MCP brokers for Claude, Codex, and Gemini. The root local Swift/SQLite app (`Sources/`, `Tests/`, `Package.swift`) retired at cutover 10B and stays frozen under `quality/baseline.toml` for parity/rollback only. Use only discovered tools; omit `command_id` on new MCP writes. Personal-assistant/Dot integration is cancelled (owner, 22 October 2026; CL-3, CL-22): keep historical contracts/source only and assistant UI/grants disabled; never install or qualify it without a new explicit owner instruction.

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
- An Epic is a stable subproject (one primary Epic per ticket); a Triage crosses Epics. Tabs are Tickets and Epics, plus the read-only Agents section (owner directions, 18 November and 1 December 2026; grants no authority); live browser readers mirror the Mac app up to 2,048 projects (owner direction, 13 December 2026; CL-591/CL-592).

### Installation, cleanup and test data ([full rules](docs/agents/project-rules-cleanup.md))

- Before replacing a working installation after storage or migration changes, qualify staged code on an owned store copy or service gate; never repair a live database by hand.
- Server deploys use `/shared/bin/checklist-deploy <sha> --wait` (closes Checklist web until reopened; [deploy](skills/checklist/references/deploy.md)); Mac client deploys use `apps/macos/scripts/deploy_mac.sh <commit>`.
- Do not let old app bundles accumulate (owner decision, 19 October 2026). Retire them to Trash (`/workspaces/.trash/` in containers, `~/.Trash` on Mac), never by permanent delete.
- At legacy Mac round/check boundaries, preview/apply scratch/build cleanup to Trash and mark persistent workspaces at creation; keep synthetic projects isolated from live data.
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

## Build and check efficiency (owner direction, 29 November 2026)

Owner: "Efficiency and quality are important in engineering. Both are important." and "THERE NEEDS TO BE A RULE TO MAKE SURE TO USE THE MODULAR BUILDS EVERYTIME". Choose the fastest route that keeps the quality; take a longer route only when the short one would lower the quality, and say why.

- Use the modular, incremental build every time: Rust `cd server && ./scripts/check.sh` / `./scripts/affected.sh` (warm `server/target/`), macOS `./apps/macos/scripts/check.sh` (fixed warm `apps/macos/.build`, updated in place with `rsync -rlc --delete`), web `./apps/web/build.sh` and `node --test apps/web/*.test.js`. Swift Build keys its graph by absolute path and `cp -R`/`rsync -a` reset mtimes, so never clone a Swift build to a new path.
- Avoid cold builds (owner, 16 December 2026: "do what one can to avoid cold builds unless they have to"); parallel work never justifies one. In order: build in an existing warm tree, switching branches in place with `git checkout`; run one build at a time per warm tree, queue builds and do non-build work (reading, design, reviews, docs, plan checks) in parallel; for parallel builds reuse other warm trees (park your work as a WIP commit), never a new worktree, /tmp checkout or Cargo target for speed; build cold only when no warm route exists (toolchain, `Cargo.toml`/`Cargo.lock`, `Package.swift`/`Package.resolved` change, or no warm tree can be parked), stating the reason before building and in the report.
- Run only affected tests (`server/scripts/affected.sh`, `apps/macos/scripts/affected_checks.py`, or `script/affected_tests.py` for legacy Swift); a whole suite is not a routine check.
- Use disposable fixtures for checks (PostgreSQL/Garage service gates; empty-seed slots for legacy Mac checks). Run no full live backup inside a check unless the ticket is about backups.
- Each implementation package passes Checklist `Review` (`work_source_capture` + `work_submit`, then independent `review_record`) before push and deploy; fix blocking findings first. Push `origin/main` only when every net change in `origin/main..HEAD` (wave integration commits and reviewed reject + `git revert` pairs included) passed review; never rebase or reset shared `main`. Installed/native rows verify in In progress, then submit ([route](skills/checklist/references/review-route.md)).
- Measure repeated steps; remove bottlenecks before repeating slow steps.

## Code quality limits (owner direction, 2 December 2026)

Owner: "maximum file sizes, maximum complexity, to avoid dead code, and reuse code where can while keeping things modular ... make them strict
for builds where exceptions can only be done where needed not just for easier adjustments" and "a crate should have proper limits too".
These limits apply to all code in `server/` and `apps/macos/`. The build fails on a violation; a run never hands in a violation.

The limits table and crate, dead-code, reuse, suppression, exception, baseline and check rules are in [code quality limits](docs/agents/code-quality-limits.md). Production SQL queries and schema functions are also gated by the [SQL plan build guard](docs/agents/code-quality-limits.md#sql-plan-build-guard-cl-691). Never skip `quality` or `fleet-quality`, and never edit limits, baseline or exceptions to make a change pass.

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
