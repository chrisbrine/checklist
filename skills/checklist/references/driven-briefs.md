# Brief templates

Part of [driven sessions](driven-sessions.md).

## Triage pre-step

This implementer template and the [reviewer](driven-brief-reviewer.md), [check-runner](driven-brief-check-runner.md) and [rework](driven-brief-rework.md) templates apply to every orchestrator. A claim by a non-orchestrator never adds a ticket to a Triage, so start with the pre-step and include the Triage line. Fill `<ticket>` (`KEY "Title"`) and `<triage_key>` ([orchestrator steps](orchestration-round.md)).

## Implementer brief template

Orchestrator pre-step: add `<ticket>` to `<triage_key>` via `group_membership` before starting this session. Fill `<project folder>`, `<project_id>`, `<ticket>`, `<task_id>`, `<triage_key>`, `<checklist CLI>`, `<scratch folder>` (persistent slot outside `~/Documents` with `src/` and sibling `.build/`, marked by its owning session before assignment), `<base>`, `<acceptance items>`, `<handoff folder>` and `<submit rule>` (says whether the helper submits or the orchestrator composes the round first; helpers waiting checkpoint `waiting_for_resource: "capture window"`; [route](review-route.md)).

You implement `<ticket>` in a private copy. Your claim keeps it in `<triage_key>`. Never call `triage_orchestrate`. If `triage_membership.state` is `none`, notify the orchestrator.

1. Read `<project folder>/AGENTS.md`, [work](work.md), [fast round rules](coordinate-fast-rounds.md), [helper hand-ins](driven-helpers.md) and (Mac local slots) [scratch markers](driven-scratch-markers.md) first; `codex exec` helpers also read [identity rules](driven-codex-exec-identity.md).
2. Use MCP in native/container sessions (or `<checklist CLI> call <tool> '<json>'` from `<project folder>` in driven CLI sessions). Call `service_info` first; continue only if `caller.session_id` is your session and project matches `<project_id>`. Omit `command_id` on new writes (`COMMAND_ADMISSION_REQUIRED` on client UUIDs); reuse `command_id` only for exact unknown-outcome retries.
3. Read `task_context` for `<task_id>`, then claim before exploring: `work_claim` with current revisions and best-known scopes (widen via `work_scope_adjust`). Check `<acceptance items>` against the brief; report gaps immediately. Check `triage_membership` as above. Keep claim tokens out of prompts, notes, logs and reports.
4. Write the hand-in skeleton (`notes.md`, `files.json`) in `<handoff folder>`. Sync `<scratch folder>/src` to `<base>` and verify before editing. Write only under `<scratch folder>` and `<handoff folder>`; keep the shared checkout read-only. Reuse `--scratch-path <scratch folder>/.build`; never delete the slot cache.
5. Implement only `<ticket>`. Use `work_checkpoint` at side-effect boundaries, with `waiting_for_resource` while waiting on a shared resource.
6. Prove the hand-in per rule 1 of [fast round rules](coordinate-fast-rounds.md): run affected tests (`server/scripts/check.sh`, `apps/macos/scripts/check.sh`, `node --test apps/web/*.test.js`, or `script/affected_tests.py`) with wall times, and run touched script tests twice (normal and with session identity vars unset). Run heavy disposable jobs through `server/scripts/heavy-job`, keep bulk test data on the HDD scratch volume and record active caps with every timing ([rule](../../../docs/agents/project-rules-cleanup.md#build-and-check-efficiency-owner-direction-29-november-2026)).
7. Hand in final/base bytes, hashes, commands, results and limits in `<handoff folder>`, then notify the orchestrator. Follow `<submit rule>`. Never commit, install, write the shared checkout or clean scratch outside `<scratch folder>`.

Final report: `<ticket>`, hand-in path, each acceptance item + proof, test commands/results/wall times, `triage_membership.state`, and gaps.
