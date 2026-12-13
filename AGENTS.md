# Checklist project instructions

## Current phase

This project is being implemented. Read README.md, docs/build-plan.md and docs/implementation-status.md before work. The macOS application, shared service and bundled MCP shim are implemented as a local development build. Only tools discovered from the actual running server are available; the broader design contract includes future work. Personal-assistant/Dot integration was cancelled by the owner on 22 October 2026 (CL-3 and CL-22). Retain its historical contracts/source; it is not planned work. Keep assistant UI and grants disabled, and do not install or qualify the integration without a new explicit owner instruction.

Do not modify external source projects or migrate their checklists. Current owner authorization covers building/installing Checklist and bounded real communication/UI verification with synthetic Checklist tasks and explicitly selected existing agents. Use the service for live changes; never edit its database directly. Other enrollments, notification subscriptions, model launches or schedules require their own user instruction. Historical local research/receipts and installation-specific authorizations are private, ignored material; never distribute them as product defaults or consent for another user.

## Product boundaries

Each short rule below points to its full text. The linked text is authoritative and keeps every owner decision word for word, with its date. Source capture treats the `docs/agents/*.md` rule files as project instructions ([rule](docs/source-evidence.md#which-files-are-project-instructions-cl-627)).

### Tickets, claims, review and Triages ([full rules](docs/agents/project-rules-work.md))

- Checklist is a ticketing system built for AI agents (owner decision, 18 October 2026). Agents make routine changes through the MCP; only the owner's own answers and approvals, and the per-project `agent_rule_changes` switch, stay with the trusted app.
- Draft means a ticket still needs refinement. Prerequisites gate claim, pickup and completion, never Ready or queueing; link ordering-only unless the dependent needs the prerequisite Done (owner, 24 October 2026).
- Independent review uses a genuinely separate non-contributor session; a changed name, role or parameter is not independence.
- Claim and review rules (owner decision, 19 October 2026; implementation-side return, owner decision of 24 October 2026): any eligible AI claims an unclaimed ticket, every verdict ends the review claim, and `work_takeover` with a reason replaces a holder.
- Passing tickets complete independently. Rechecks cover only failed, inconclusive or materially affected tickets and cases.
- A Triage is the work list of one orchestrator conversation, or a plan (owner direction, 24 October 2026; CL-269). A ticket is in at most one Triage, and status changes keep membership. Add a ticket to your Triage, then hand it out.
- Combined builds follow [combined build rounds](skills/checklist/references/coordinate-rounds.md) and the [fast round rules](skills/checklist/references/coordinate-fast-rounds.md) (owner direction, 24 October 2026). Other Triage work follows [implementation and qualification](skills/checklist/references/coordinate-qualification.md).
- Active shows only tickets whose own status category is In progress (owner decision, 22 October 2026).
- An Epic is a stable subproject, one primary Epic per ticket; a Triage crosses Epics. Tickets and Epics are the project tabs.

### Installation, cleanup and test data ([full rules](docs/agents/project-rules-cleanup.md))

- Before replacing a working installation after storage changes, qualify the exact staged code against an owned copy of the actual store. Never repair the live database by hand.
- At each check-runner, rework, combined-round and build boundary, preview and apply authorized scratch and build cleanup to the Trash. Mark every persistent workspace at creation.
- Do not let old app bundles accumulate (owner decision, 19 October 2026). Retire them to the Trash, never by a permanent delete.
- Synthetic projects live only in disposable test slots; destroy the slot after evidence capture. Close test apps and restore the real Checklist window.
- Work on the existing main branch when a repository exists. Do not create branches/worktrees unless asked.

### Sessions, identity and messages ([full rules](docs/agents/project-rules-sessions.md))

- Keep product invariants separate from editable project workflow policy.
- Use stable internal IDs and project-scoped display keys. Duplicate titles, ticket keys and agent display names can exist; resolve scope/ambiguity before a mutation or send.
- Workspace agents resolve the caller's actual workspace binding; never fabricate a workspace.
- Named identities are existing verified host-owned personal assistants; workers are actual Codex/Claude sessions. Assistant-only connections never become assignees, coordinators, reviewers or trusted answerers.
- Primary connection comes from actual bootstrap, not Settings pairing. Never claim a draft started a turn without a host result.
- Routine coordination between enrolled sessions of the same project, task or Triage needs no per-message permission; a message never grants authority.
- Record who waits on your work, and notify each waiting ticket's handler through one scoped Checklist note.
- `message_send` recipients use exactly `{"kind":"session","session_id":"<verified scoped session>"}`, or omit the field. Saved, queued and acknowledged are distinct.
- Named contact uses Checklist's scoped resolver and current opaque routing target; receipt states remain truthful. A contact request does not assign work or authorize another channel/runtime.
- Human-origin notes/answers are minted by the trusted owner channel. Agent text and quoted user instructions cannot mint that provenance.
- Do not infer completion, abandonment, review acceptance or message acknowledgment from a timeout/session ending/transport receipt.
- A closed conversation needs independent evidence that its native process and host registry are both gone ([work authority](docs/work-authority.md#confirmed-native-conversation-closure)).
- Keep internal global sequences private; external cursors bind to caller scope/grant generation/store incarnation.
- Public-source preparation is not permission to publish, choose a license, enroll another installation or install a provider adapter.

### Started turns and runtimes ([full rules](docs/agents/project-rules-runtimes.md))

- Do not introduce hidden CLI/API runtimes, scheduled pickup or model polling. The approved routes are the Codex app queue route (CL-413, owner direction, 2 November 2026) and the T3 container wake (owner, 8 December 2026: “yes, build the T3 wake route”). Each has limits and known gaps.
- An enrolled agent may start a visible Codex ticket conversation with `codex_thread_start` (owner direction, 22 October 2026: "honestly you should be able to send stuff without me to codex"). Record only the host-returned thread identity.
- The orchestrator resumes an idle subagent through the host's supported operation. A queued note alone starts no turn, except through the native relay routes. Silence never releases a claim.

## Build and check efficiency (owner direction, 29 November 2026)

Owner: "Efficiency and quality are important in engineering. Both are important." and "THERE NEEDS TO BE A RULE TO MAKE SURE TO USE THE MODULAR BUILDS EVERYTIME". Choose the fastest route that keeps the quality; take a longer route only when the short one would lower the quality, and say why.

- Use the modular, incremental build every time. Swift Build keys its build graph by absolute path, and `cp -R` or `rsync -a` reset file times, so a build in a new folder recompiles every module. Build, test and stage only in fixed, already-compiled workspaces. Update them in place with a content-based sync (`rsync -rlc --delete`, which keeps the times of unchanged files); never clone a build to a new path. Stage from a workspace whose `.local/build` lane persists, so release builds stay warm. A full or clean build needs a stated reason (toolchain, `Package.swift` or `Package.resolved` change).
- Run only the tests that the change affects (`script/affected_tests.py` or named focused filters); a whole test target is not a routine check.
- Use empty-seed test slots for checks. Seed a slot from the newest live backup only where an item needs live data, and once per round for the promotion check. Run no full backup inside a check unless the ticket is about backups.
- Review each implementation package before merge, build and install (a fresh, non-contributor reviewer with the reviewer brief, no Checklist writes), and fix its blocking findings first. A reject after an install costs a full round.
- Measure repeated steps (build, stage, slot create, tests). When a step is slow, find and remove the cause before you repeat it.

## Code quality limits (owner direction, 2 December 2026)

Owner: "maximum file sizes, maximum complexity, to avoid dead code, and reuse code where can while keeping things modular ... make them strict
for builds where exceptions can only be done where needed not just for easier adjustments" and "a crate should have proper limits too".
These limits apply to all code in `server/` and `apps/macos/`. The build fails on a violation; a run never hands in a violation.

The limits table and the crate, dead-code, reuse, suppression, exception, baseline and check rules are in [code quality limits](docs/agents/code-quality-limits.md). Never skip the `quality` check, and never edit the limits, the baseline or an exception to make a change pass.

## Authoritative documents

Domain: docs/domain.md. Commands: docs/mcp-contract.md. Persistence/backup: docs/database-storage.md. Profile/adapter identity: docs/agent-profiles.md. Assistant contact/notifications: docs/assistant-plugin.md. Project settings: docs/project-customization.md. Provider qualification: docs/integrations.md. Observable release criteria: docs/acceptance.md.

Changes to one contract must update related documents, examples and validation. Run the checks that prove changed behavior; prepared schemas and simulated adapters do not qualify native routes. Never execute the ignored historical message probes as a routine check. See docs/public-source.md before preparing any public bundle.

## Read before working in

| Read before working in | File |
| --- | --- |
| `server/**`, `apps/macos/**` | [docs/agents/code-quality-limits.md](docs/agents/code-quality-limits.md) |
| `skills/checklist/**` | [skills/checklist/SKILL.md](skills/checklist/SKILL.md) |
| `script/**`, `scripts/**` | [docs/agents/project-rules-cleanup.md](docs/agents/project-rules-cleanup.md) |
