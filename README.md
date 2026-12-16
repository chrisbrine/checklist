# Checklist

A single-owner production ticketing and review system for independent game and app work, built for coordinated AI agents with a deployed Rust service, native macOS and private web clients, and authenticated CLI/MCP brokers.

**Status: deployed Rust server and remote clients.** The active production stack consists of:

- **Rust server (`server/`)**: `checklist-server` (HTTPS API, Streamable HTTP MCP, SSE events, domain rules and background workers over PostgreSQL 19), `checklist-transfer-edge` (exact-hash object serving over S3-compatible Garage 2.6), `checklist-web-gateway` (private browser session proxy) and the `checklist` CLI/MCP/container-host broker.
- **macOS client (`apps/macos/`)**: `ChecklistApp` (`ChecklistRemoteMac`, SwiftUI front end with Secure Enclave signing and no local SQLite database) bundled with the signed Rust `checklist` CLI and machine host.
- **Private web client (`apps/web/`)**: static frontend + `checklist-web-core` WebAssembly decoder behind Authelia, Caddy and `checklist-web-gateway`.
- **Retained legacy local Swift app (`Sources/`, `Tests/`, `Package.swift` at repo root)**: the pre-cutover local macOS/SQLite `ChecklistService` + SMAppService Mach XPC bundle. It retired at cutover 10B and stays frozen under `quality/baseline.toml` for differential parity and rollback only.

See [implementation status](docs/implementation-status.md) for current deployed capabilities, observed verification and the separated historical October–November 2026 local-Swift record. Repository instructions do not authorize installation, external messages, source-board migration or automatic builds for another user.

## Active connection, workspace and evidence paths

- **Supported work providers**: **Claude**, **Codex**, and **Gemini (Antigravity)**. Conversations connect through the Rust `checklist` CLI/MCP broker (`checklist-cli-container-host` in containers or the bundled `checklist` machine host on macOS) using observed host/session/workspace provenance. In enrolled containers, read-only scripts also reach the 45 read-only tools through `/shared/bin/checklist` over `/shared/run/checklist-host-ro.sock` (mutating calls refuse with `READ_ONLY_CLI_CHANNEL`).
- **Project binding**: `project_resolve` resolves the caller's actual bound workspace and refuses `workspace_path`. Enrolled workers create projects with `project_create` (no `project_id` or `root_path`; CL-585) and bind their top-level `/workspaces/<slug>` folder with `project_workspace_bind` (CL-586).
- **Commands and keys**: Omit `command_id` on new MCP writes so the broker obtains a server-issued ID (`COMMAND_ADMISSION_REQUIRED` on client-generated UUIDs); reuse an existing `command_id` only for exact unknown-outcome retries. Project-scoped tools accept canonical UUIDs or project-scoped keys (`KEY-123`, `KEY-E1`, `KEY-T1`), returning `NOT_FOUND` with `details.field` on unknown keys.
- **Evidence**: Write ticket output (reports, logs, screenshots, captures) outside the repository and attach cited files via `attachment_add` (`report_text` for bounded UTF-8 reports or managed copies). Move retired temporary files to `/workspaces/.trash/` in containers or `~/.Trash` on macOS, never by permanent delete.

## Work model and boundaries

Triages coordinate one orchestrator conversation's work list across Claude, Codex, or Gemini (Antigravity) sessions, or hold an unstarted plan. A ticket is in at most one Triage, status changes keep membership, and Active shows only tickets whose own status category is In progress. Submission routes a ticket to independent non-contributor review. Passing tickets complete independently, and only failed or remaining tickets return for rework unless an explicit project policy overrides the default. Ticket claims and exact review gates remain per ticket.

Projects keep separate tickets, statuses, tags, rules and history. Epics are stable subprojects by task type (one primary Epic per ticket); temporary Triages handle tickets across Epics. The current Mac and web clients expose **Tickets**, **Epics**, **Needs You**, **Media** and the read-only **Agents** section (showing each agent, machine, state, ticket/Triage and received messages without granting authority); there is no Orchestrators tab and no manual worker pairing catalog. Checklist is single-owner, not a multi-tenant team system.

Personal-assistant integration, including Dot access, named contact and notifications, was **cancelled by the owner on 22 October 2026**. CL-3 "Revisit local personal-assistant access" and CL-22 "Revisit direct assistant identity and ticket notifications" are Canceled after the investigation did not qualify a supported, terms-compliant direct route under the required local-only constraints. Generic contracts, preparatory source and prior component evidence remain as historical reference, not planned work or release requirements. The app exposes no assistant settings/sidebar/grant controls; assistant grants remain disabled and the assistant plugin uninstalled. See the [cancellation record](docs/assistant-plugin.md#cancellation-decision).

Active host wake/start boundaries: container Claude and Gemini (Antigravity) threads in the pinned T3 container support the bounded T3 wake route with structured, sanitized note context (owner directions, 8 and 16 December 2026, CL-711; non-instruction framing with `session_inbox`/`message_ack` authority and `checklist-hint-wake-context: 1` opt-in for rolling-upgrade compatibility); Codex container threads use MCP pickup/inbox/ack. **Start in T3** (`T3_START_UNAVAILABLE`) and **Open in T3** remain off in this release. On macOS hosts, the versioned [bundled provider-plugin boundary](docs/provider-plugins.md) and historical local-mode Codex composer / `codex_thread_start` / `CodexQueueRelay` behavior remain documented with their exact limits in [integrations](docs/integrations.md).

## Start here

### Current server and clients
1. [Server plan and status](docs/server/plan.md) and [stack decisions](docs/server/decisions.md)
2. [Server architecture](docs/server/architecture.md), [API & MCP](docs/server/api.md) and [auth & container binding](docs/server/auth.md)
3. [Local server development](docs/server/dev-setup.md), [macOS client](docs/server/ui.md) and [private web client](docs/server/web-client.md)
4. [Implementation status](docs/implementation-status.md) and [project instructions](AGENTS.md)

### Domain, contracts and retained reference
1. [Product brief](docs/brief.md) and [interface](docs/interface.md)
2. [Domain](docs/domain.md), [MCP contract](docs/mcp-contract.md) and [Triage orchestrators](docs/triage-orchestrators.md)
3. [Project setup](docs/project-setup.md), [customization](docs/project-customization.md) and [workflow rules](docs/policies.md)
4. [Task operations](docs/operations.md), [statuses/tags/live updates](docs/statuses-tags-live.md) and [attachments](docs/attachments.md)
5. [Worker skill](skills/checklist/SKILL.md), [full workflow reference](docs/agents/checklist-workflow.md) and [code quality limits](docs/agents/code-quality-limits.md)
6. [Cancelled assistant integration](docs/assistant-plugin.md) and [retained package](plugins/checklist/README.md)
7. [Retained legacy local Swift workspace](docs/monorepo-workspace.md), [database/storage](docs/database-storage.md), [test instances](docs/test-instances.md) and [build plan](docs/build-plan.md)
8. [Integration evidence and limits](docs/integrations.md), [acceptance scenarios](docs/acceptance.md), [validation status](docs/preparation-review.md) and [public source boundaries](docs/public-source.md)

Private source-project audits, native conversation receipts, old project-specific concepts and local authorization records are retained locally and excluded from the public source set. Public examples and screenshots use fictional projects.

## Project checks

### Active stack checks and deploys

| Component | Command |
| --- | --- |
| Rust server (affected Clippy, fmt, quality, tests) | `cd server && ./scripts/check.sh` |
| Rust server service gates (PostgreSQL / Garage) | `cd server && ./scripts/service-gates.sh` |
| Current macOS client (`apps/macos/`) | `./apps/macos/scripts/check.sh` |
| Private web client tests (`apps/web/`) | `node --test apps/web/*.test.js` |
| Private web / macOS WebApp bundle build | `./apps/web/build.sh --target web` (or `--target macos`) |
| Skill install and standalone package tests | `python3 -m unittest discover -s scripts -p 'test_install_skill*.py'` |
| Skill references and link check | `python3 scripts/skill_references.py` |
| Instruction and code quality ratchet | `/shared/quality/fleet-quality check --changed` |
| Whitespace errors | `git diff --check` |

Authorized deploys use `/shared/bin/checklist-deploy <40-char sha> --wait` for the Nalgrove Rust server (which closes Checklist web until reopened; see [deploy](skills/checklist/references/deploy.md)) and `apps/macos/scripts/deploy_mac.sh <commit>` for the macOS client on adama.

### Retained legacy local Swift checks (retired at cutover 10B)

The root SwiftPM package (`Package.swift`, `Sources/`, `Tests/`) and its local scripts (`./script/build_and_run.sh`, `./script/test_instances.py`) are frozen for parity and rollback only:

| Check | Command |
| --- | --- |
| Legacy root Swift products (macOS) | `swift build --cache-path "$HOME/Library/Caches/ChecklistSwiftPM" --enable-dependency-cache --target ChecklistProducts` |
| Legacy root Swift tests (macOS) | `CHECKLIST_STORAGE_PROBE="$(swift build --cache-path "$HOME/Library/Caches/ChecklistSwiftPM" --enable-dependency-cache --show-bin-path)/StorageCrashProbe" swift test --cache-path "$HOME/Library/Caches/ChecklistSwiftPM" --enable-dependency-cache` |
| Plan, schemas and examples | `uv run --no-project --with jsonschema --with pyyaml python scripts/validate-plan.py` |

## License

Checklist is pre-alpha software and is early in construction. Features, the store format and the MCP contract can change between versions.

The source is available under the [PolyForm Noncommercial License 1.0.0](LICENSE). You may use, change and fork it for any noncommercial purpose. Commercial use needs a separate written agreement with the copyright holder, chrisbrine; contact chrisbrine on GitHub. Dependencies keep their own MIT or Apache-2.0 licenses.
