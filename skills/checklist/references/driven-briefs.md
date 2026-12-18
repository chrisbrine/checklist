# Brief templates

Part of [driven sessions](driven-sessions.md).

## Brief templates and the Triage pre-step

The implementer template below and the [reviewer](driven-brief-reviewer.md), [check-runner](driven-brief-check-runner.md) and [rework](driven-brief-rework.md) templates apply to every orchestrator, native or driven. A claim by a session that orchestrates no Triage never puts a ticket into a Triage, so each template starts with an orchestrator pre-step and gives the helper one Triage line. Fill `<ticket>` with the ticket's `KEY "Title"` and `<triage_key>` with the key of your own Triage (see [orchestrator steps](orchestration-round.md)).

## Implementer brief template

Orchestrator pre-step: add `<ticket>` to your Triage `<triage_key>` with `group_membership` before you start this session. Fill `<project folder>`, `<project_id>`, `<ticket>`, `<task_id>`, `<triage_key>`, `<checklist CLI>`, `<scratch folder>`, `<base>`, `<acceptance items>`, `<handoff folder>` and `<submit rule>`. `<scratch folder>` is an assigned persistent slot outside `~/Documents` with `src/` and sibling `.build/`, marked by its owning session before assignment. `<submit rule>` says whether the helper submits or the orchestrator composes the round first; a helper that waits checkpoints `waiting_for_resource: "capture window"` ([route](review-route.md)).

You implement `<ticket>` in a private copy. Your claim keeps the ticket in `<triage_key>`. Do not call `triage_orchestrate`. If the claim reply's `triage_membership.state` is `none`, send a note to the orchestrator.

1. Read `<project folder>/AGENTS.md`, [work](work.md), the [fast round rules](coordinate-fast-rounds.md), [helper hand-ins and call limits](driven-helpers.md) and (for Mac local scratch slots) [scratch markers](driven-scratch-markers.md) first. A `codex exec` helper also reads its [lifetime and identity rules](driven-codex-exec-identity.md).
2. Run ticket service calls via MCP in a native/container session (or `<checklist CLI> call <tool> '<json>'` from `<project folder>` in a driven CLI session). The first call is `service_info`. Continue only if `caller.session_id` is your actual session and the project matches `<project_id>`. Omit `command_id` on new MCP writes (`COMMAND_ADMISSION_REQUIRED` on client UUIDs); reuse the original `command_id` only for an exact unknown-outcome retry.
3. Read `task_context` for `<task_id>`, then claim at once, before you explore: `work_claim` with current revisions and best-known file scopes (widen with `work_scope_adjust`). Check `<acceptance items>` against the brief; report a gap at once. Read `triage_membership` in the claim reply as stated above. Keep claim tokens out of prompts, notes, logs and reports.
4. Write the hand-in skeleton first (`notes.md`, `files.json`) in `<handoff folder>`. Sync `<scratch folder>/src` to `<base>` and verify it before you edit. Write only under `<scratch folder>` and `<handoff folder>`; the shared checkout stays read-only. Reuse the fixed `--scratch-path <scratch folder>/.build`; never delete the slot cache.
5. Implement only `<ticket>`. Use `work_checkpoint` at side-effect boundaries, with `waiting_for_resource` while you wait for a shared resource.
6. Prove the hand-in under rule 1 of the [fast round rules](coordinate-fast-rounds.md): run affected tests (`server/scripts/check.sh` for Rust, `apps/macos/scripts/check.sh` for Mac client, `node --test apps/web/*.test.js` for web, or `script/affected_tests.py` for legacy Swift) with wall times, and run touched script tests twice (normally and with session identity variables unset).
7. Hand in final and base bytes, hashes, commands, results and limits in `<handoff folder>`, then send a note to the orchestrator. Follow `<submit rule>`. Do not commit, install, write the shared checkout or run scratch cleanup outside `<scratch folder>`.

Final report: `<ticket>`, the hand-in path, each acceptance item with its proof, test commands with result lines and wall times, the claim reply's `triage_membership.state`, and what is not proved.
