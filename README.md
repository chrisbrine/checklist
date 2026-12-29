# Checklist

Checklist is a single-owner ticketing and review system built for AI agents. It coordinates independent game and app work across Claude, Codex and Gemini (Antigravity) sessions. Agents make routine changes through MCP. The owner watches the work, writes notes, answers requests and approves decisions in the macOS app or the private web client. Checklist is not a multi-tenant team system.

**Status (December 2026):** pre-alpha (`VERSION` 0.0.1). Production runs the Rust server with PostgreSQL 19 and Garage 2.6 on Nalgrove. The owner uses the native macOS client and the private web client, and agents connect through authenticated CLI/MCP brokers. The original local Swift/SQLite app retired at cutover 10B, and its rollback window ended on 28 December 2026 (owner decision, CL-1017/CL-1022); the retired root Swift package, legacy helper scripts, and Cutover-10B migration crates/gates are preserved in git history. [Implementation status](docs/implementation-status.md) lists the deployed capabilities and the work not yet deployed.

Repository instructions do not authorize installation, deploys, enrollments, external messages or source-board migration for any installation. Agents working in this repository follow [AGENTS.md](AGENTS.md).

## Product

- **Projects** keep separate tickets, statuses, tags, rules, policy and history. Tickets, Epics and Triages have stable internal IDs and project display keys (`KEY-123`, `KEY-E1`, `KEY-T1`) ([domain](docs/domain.md), [customization](docs/project-customization.md), [workflow policy](docs/policies.md)).
- **Tickets** move from Draft (needs refinement) to Ready, then through claim, checkpoints, source capture, submission, independent review and Done. Prerequisites gate claim, pickup and completion, but never Ready or queueing.
- **Epics** are stable subprojects (one primary Epic per ticket). A **Triage** is the work list of one orchestrator conversation, or an unstarted plan. A ticket is in at most one Triage, and status changes keep membership ([Triage orchestrators](docs/triage-orchestrators.md)).
- **Review gates**: every implementation package passes Checklist `Review` before push or deploy. A genuinely separate, non-contributor session reviews it. Passing tickets complete independently, and only failed or materially affected work returns for rework ([work rules](docs/agents/project-rules-work.md), [work authority](docs/work-authority.md)).
- **Communication**: scoped notes and messages, the owner's **Needs You** inbox for Human Requests, approvals and owner reviews, and media review rounds. A message never grants authority, and silence never releases a claim ([session rules](docs/agents/project-rules-sessions.md)).
- **Files and evidence** live outside the repository and attach to tickets as managed objects in the S3 store. Closed tickets get retention dates and cleanup, and the server publishes incremental, encrypted backups ([objects](docs/server/objects.md), [attachments](docs/attachments.md)).
- **Agents section** (Mac and web): each agent, its machine, state, current ticket or Triage and received notes. It is read-only and grants no authority.

## Architecture

```
 macOS app (SwiftUI) ───────────────────────────┐
 web browser ── Authelia/Caddy ── web gateway ──┼── HTTPS :8443 ── checklist-server ─┬─ PostgreSQL 19 (domain state)
 agent CLI/MCP brokers ─────────────────────────┘                                    └─ Garage 2.6 S3 (objects)
 file bytes: clients ── presigned URLs ── checklist-transfer-edge ── Garage 2.6 S3
```

The server owns records, policy, identity and authority. PostgreSQL holds domain state. The private S3 store holds immutable file bytes, which move through presigned URLs and the transfer edge rather than through the server process. Clients and brokers use the same HTTPS API, MCP endpoint and event stream. A connection failure never creates a local store. See [server architecture](docs/server/architecture.md), the [server plan](docs/server/plan.md) and [stack decisions](docs/server/decisions.md).

## Components

| Component | Where | What it is |
| --- | --- | --- |
| `checklist-server` | `server/crates/checklist-server` | HTTPS API, Streamable HTTP MCP, SSE events, domain rules and leased background workers over PostgreSQL 19 (SQLx). [API & MCP](docs/server/api.md), [schema](docs/server/schema.md) |
| `checklist-transfer-edge` | `server/crates/checklist-transfer-edge` | Exact-hash object serving over S3-compatible Garage 2.6. [Objects](docs/server/objects.md) |
| `checklist-web-gateway` | `server/crates/checklist-web-gateway` | Private browser session proxy between the Authelia-protected web origin and the server. [Web client](docs/server/web-client.md) |
| `checklist` CLI and brokers | `server/crates/checklist-cli*` | Command line, stdio MCP shim, macOS machine host and the Linux container host (`checklist-cli-container-host`) that proves container, provider and conversation identity. [Auth](docs/server/auth.md#machines-and-sessions) |
| Windows and Linux relay | `apps/relay/`, `deploy/clients/pennyford/` | [Headless agent host and optional native client](deploy/clients/pennyford/README.md). Windows runs the verified host in WSL2. The native command opens the private web app or queries the read-only channel. |
| macOS client | `apps/macos/` | `ChecklistApp` (SwiftUI, package `ChecklistRemoteMac`, macOS 14+). The bundle ships the signed Rust `checklist` CLI and machine host and no local database. Owner signing uses a device-only Secure Enclave key. [macOS client](docs/server/ui.md) |
| Private web client | `apps/web/`, `server/crates/checklist-web-core` | One static frontend plus the `checklist-web-core` WebAssembly decoder. It reads projects, tickets, Needs You, media and Agents, and follows live events. When enabled, it offers four basic owner writes (answer, snooze or cancel a Needs You request, and send a note or agent message). On the Mac, `ChecklistApp` can open a reviewed build of the same frontend for Media review with the Mac’s own decision controls below the page. Native is the default. [Web client](docs/server/web-client.md#shared-web-and-mac-interface) |
| Worker skill | `skills/checklist/` | The `checklist` agent skill: quick start, worker, coordinator and reviewer guides, deploy and diagnosis references. [SKILL.md](skills/checklist/SKILL.md) |
| Quality checker | `server/crates/checklist-quality*`, `quality/` | Enforces file size, complexity, crate, dead-code, SQL catalog and copy limits on `server/` and `apps/macos/`. [Code quality limits](docs/agents/code-quality-limits.md) |

## Agents and connections

- **Providers**: Claude, Codex and Gemini (Antigravity) each connect through the Rust `checklist` broker with verified host, session and workspace provenance. Agent containers on Nalgrove use the container host, and Macs use the bundled machine host ([client pre-setup](docs/server/ui.md#client-pre-setup)).
- **Read-only CLI**: in enrolled containers, scripts can call the read-only tools through the host-provided command `/shared/bin/checklist connect|tools|call` (not a repository path). Mutating calls refuse with `READ_ONLY_CLI_CHANNEL`.
- **Projects**: `project_resolve` resolves the caller's bound workspace and refuses `workspace_path`. Container workers create projects with `project_create` and bind their `/workspaces/<slug>` folder with `project_workspace_bind` ([setup](skills/checklist/references/setup.md)).
- **Tool sets**: every MCP tool belongs to Work, Coordination, Review or Admin. Agents use only discovered tools and omit `command_id` on new writes ([MCP usage](skills/checklist/references/mcp-usage.md), [tool sets](skills/checklist/references/tool-sets.md)).
- **Started turns**: live enrolled Claude and Gemini threads in the T3 container can be woken by the bounded T3 wake route. Codex container threads use MCP pickup, inbox and acknowledgement. On macOS, the Codex app queue route delivers notes, and an enrolled agent may start a visible Codex ticket conversation with `codex_thread_start`. **Start in T3** and **Open in T3** stay off. No hidden runtime, scheduled pickup or model polling exists ([runtime rules](docs/agents/project-rules-runtimes.md), [integrations](docs/integrations.md)).

## Agent workflow

1. Discover the project with `project_resolve` and `my_work`. Read the ticket with `task_context`.
2. Claim at once with `work_claim` (reserve `file_scopes`), before exploring the code.
3. Record progress with `work_checkpoint`. Keep reports and logs outside the repository and attach them with `attachment_add`.
4. Run the affected checks, then `work_source_capture` and `work_submit` into `Review`.
5. An independent reviewer claims the review and records a verdict with `review_record`. Push `origin/main` only when every net change in `origin/main..HEAD` passed review, then deploy the reviewed tip.

The [quick start](skills/checklist/references/quick-start.md) and the [review route](skills/checklist/references/review-route.md) give exact arguments. Orchestrators follow the [coordinator guide](skills/checklist/references/coordinator-guide.md) and [combined build rounds](skills/checklist/references/coordinate-rounds.md). The skill installs per host. `service_info` reports its version, and `python3 script/install_skill.py --status` checks the installed skill copies on the current host (a container or a Mac).

## Repository layout

| Path | Status | Contents |
| --- | --- | --- |
| `server/` | Active | Cargo workspace (`server/crates/`, Rust 1.96.0 pinned by `rust-toolchain.toml`), check scripts, SQL catalog and plan guard (`server/sql/`), Dockerfile |
| `apps/macos/` | Active | `ChecklistRemoteMac` Swift package, bundle files, tests and build, stage and deploy scripts |
| `apps/web/` | Active | Web frontend modules, `node --test` suites and `build.sh` |
| `skills/checklist/` | Active | Worker skill and references |
| `deploy/` | Active | `deploy/local/` Compose bundle (server, PostgreSQL, Garage) for one computer, `deploy/nalgrove/` source for the Fleet stack, `deploy/clients/` Mac and Linux client templates and release builders |
| `docs/` | Active and historical | `docs/server/` server, client and deployment contracts, `docs/agents/` project rules, and domain and MCP contracts at the top level. Some top-level pages describe the retired local app (see below) |
| `contracts/`, `examples/` | Active | Closed JSON Schemas and matching synthetic examples (assistant schemas are historical) |
| `quality/` | Active | Quality baseline, exceptions and inventory |
| `templates/project/` | Active | Instruction blocks merged during an authorized Checklist project setup |
| `scripts/`, `script/` | Active | Skill install/reference, bundle retirement, public-source, wire-contract and effort checks |
| `Resources/` | Active | App icon assets (`AppIcon.icns`, `AppIcon/`) packaged by `apps/macos/` |
| `plugins/checklist/` | Cancelled | Retained personal-assistant plugin package |

## Build and test

Use warm, incremental builds and run only the affected checks. Never create a fresh worktree, `/tmp` checkout or new Cargo target for speed ([build and check efficiency](docs/agents/project-rules-cleanup.md#build-and-check-efficiency-owner-direction-29-november-2026)).

| Check | Command |
| --- | --- |
| Rust server: quality, format, affected Clippy and tests | `cd server && ./scripts/check.sh` |
| Rust server: affected build or test plan | `cd server && ./scripts/affected.sh` |
| Rust service gates (disposable PostgreSQL 19 and Garage) | `cd server && ./scripts/service-gates.sh` |
| Static Linux binaries | `cd server && ./scripts/build-linux.sh` |
| macOS client (on a Mac, fixed warm build) | `./apps/macos/scripts/check.sh` |
| Web client tests | `node --test apps/web/*.test.js` |
| Web bundle or staged WebApp for ChecklistApp | `./apps/web/build.sh --target web` (or `--target macos`) |
| Skill references, repository links and private identifiers | `python3 scripts/skill_references.py` |
| Skill install and package tests | `python3 -m unittest discover -s scripts -p 'test_install_skill*.py'` |
| Code and instruction quality ratchet (Nalgrove hosts) | `/shared/quality/fleet-quality check --changed` |
| Whitespace errors | `git diff --check` |

[Local server development](docs/server/dev-setup.md) covers toolchains, the local HTTPS bundle in `deploy/local/` and the service gates. [Differential tests](docs/server/difftest.md) document the server contract and parity test suites.

## Deploy

- **Server (Nalgrove)**: the Nalgrove host command `/shared/bin/checklist-deploy <40-char sha> --wait` deploys a reviewed `origin/main` tip. A deploy closes Checklist web and is finished only when the web is open again (`web=open`) ([deploy](skills/checklist/references/deploy.md), [Fleet runbook](deploy/nalgrove/README.md)).
- **macOS client**: `apps/macos/scripts/deploy_mac.sh <commit>` builds, signs and installs `/Applications/Checklist.app` on the owner's Mac and retires old bundles to Trash. `--cli` also builds the Mac CLI ([Mac app flow](docs/mac-app-flow.md)).
- **Web client**: `./apps/web/build.sh --target web` packages the frontend, and the server deploy stages and qualifies the web release.
- **Pennyford** can use the [Linux broker under WSL2 and Fleet update hooks](deploy/clients/pennyford/README.md) after installation and enrollment.
- **Linux agent CLI**: [Linux client release](deploy/clients/linux/README.md). **Mac machine host**: [Mac client templates](deploy/clients/macos/README.md).

Deploys, enrollments and schedules need the owner's authorization. Never edit PostgreSQL or another live store by hand.

## Retired and cancelled parts

- **Local Swift/SQLite app and Cutover-10B migration tooling**: the root SwiftPM package (`Package.swift`, `Sources/`, `Tests/`, `Packages/ChecklistShared/`), its `ChecklistService` XPC bundle, legacy local helper scripts (`script/build_and_run.sh`, `script/test_instances.py`, `scripts/validate-plan.py`, etc.), and Cutover-10B SQLite-to-server migration crates/gates (`checklist-cli-move`, `checklist-move-json`, `move_export`, `move_import`, `move_verify`, `s5_move_and_catalog`) were retired from the active tree on 28 December 2026 when the owner ended the rollback window (CL-1017/CL-1022) and remain preserved in git history. Pages such as [monorepo workspace](docs/monorepo-workspace.md), [database storage](docs/database-storage.md), [test instances](docs/test-instances.md) and [build plan](docs/build-plan.md), and the historical half of [implementation status](docs/implementation-status.md), remain as historical documentation.
- **Personal-assistant integration** (Dot access, named contact and notifications): cancelled by the owner on 22 October 2026 (CL-3 and CL-22). Its contracts and source remain as history, and assistant UI and grants stay disabled. See the [cancellation decision](docs/assistant-plugin.md#cancellation-decision).

## Documentation

- Current system: [server plan](docs/server/plan.md), [architecture](docs/server/architecture.md), [API & MCP](docs/server/api.md), [auth](docs/server/auth.md), [macOS client](docs/server/ui.md), [web client](docs/server/web-client.md), [dev setup](docs/server/dev-setup.md), [implementation status](docs/implementation-status.md)
- Domain and contracts: [domain](docs/domain.md), [MCP contract](docs/mcp-contract.md), [project customization](docs/project-customization.md), [integrations](docs/integrations.md), [acceptance](docs/acceptance.md), [prepared contracts](contracts/README.md)
- Agent rules: [AGENTS.md](AGENTS.md), [work](docs/agents/project-rules-work.md), [sessions](docs/agents/project-rules-sessions.md), [runtimes](docs/agents/project-rules-runtimes.md), [cleanup and builds](docs/agents/project-rules-cleanup.md), [code quality limits](docs/agents/code-quality-limits.md), [worker skill](skills/checklist/SKILL.md)
- Publishing: [public source boundaries](docs/public-source.md)

## License

Checklist is pre-alpha software. Features, the store format and the MCP contract can change between versions.

The source is available under the [PolyForm Noncommercial License 1.0.0](LICENSE). You may use, change and fork it for any noncommercial purpose. Commercial use needs a separate written agreement with the copyright holder, chrisbrine; contact chrisbrine on GitHub. Dependencies keep their own MIT or Apache-2.0 licenses.
