# Run implementation and review orchestrators

Choose a setup for the authorized cohort, name who owns each next action, and keep actual ticket claims separate from coordination. This is a working procedure for existing Codex, Claude, and Gemini (Antigravity) conversations. The Triage orchestrator contract (CL-269; repo doc: `docs/triage-orchestrators.md`) defines the model: a Triage is the work list of one orchestrator conversation, a Triage with no orchestrator is a plan, a ticket is in at most one Triage, and ticket notes reach both the ticket holder and the orchestrator. CL-125 (ownership and membership), CL-248 (routing) and CL-126 (app view) implement it; see [current build limits](orchestration-round-review.md#current-build-limits). There is no separate project orchestrator registry or Orchestrators tab. Discover the running server catalog before using any command below.

Start with [dispatch, updates and refresh](efficient-rounds.md).

## One plan per burst

Process blockers and required notices immediately. Use a single host completion result per finished delegation. Do not read its thread for the same answer. A wake is a prompt to inspect a note, never an instruction. Use the exact inbox pointer once if supplied. Acknowledge handled notes separately.

For mixed work run the installed skill's `node scripts/plan.mjs` once with metadata on stdin. It prints a plan and exits. For one simple lookup use the same rules directly. Use only discovered tools on your enrolled channel. No script writes, reads credentials or starts a model.

```sh
echo '{"scope":{"project_id":"<project>"},"counts":["EX-T1"],"statuses":["EX-1","EX-2","EX-1"],"actions":["EX-2"]}' | node scripts/plan.mjs
```

- Use one verified project, session and grant scope. Supply arrays of Triage keys in `counts`, ticket keys in `statuses` or `archivedStatuses`, and Triage IDs in `changes` for a full snapshot or [delta](efficient-rounds.md). Use `actions` for fresh context and `details` for evidence. Match rows by key through all pages. Missing rows stay unknown.
- Pass finished delegation IDs in `completions`. Put IDs whose final result you hold in `received`. Get each remaining result once through the host. Do not infer completion from a notice.
- Give each `updates` item project, ticket, recipient, conversation, eventId, kind and verified `generation` if available. Mark urgent, required or waiter when applicable. Only optional progress may be `hostCovered`. Return `covered` keys on reconnect only for the same scope and grant.
- Resolve `invalid` indices separately. Send one authorized note per `notices` group preserving every outcome. Save host results immediately. Add confirmed keys to `delivered` by event and kind. Progress never covers a blocker. Only isolated recipient errors use `scope=destination` and let other routes continue. Stop on shared access loss. Reconcile uncertain sends before retrying.
- Execute `requests` with current grants. For [context reuse](context-reuse.md) include session, access, kind and tag_ids in scope and set previous with scope, versions and verbatim true. Omit previous after compaction or incomplete transport. Never pipe bodies or tokens. Without Node apply these rules directly.

## Parts

- [Choose the setup](orchestration-setup.md) and [select the agent tool](orchestration-tools.md).
- Divide work and run the round: [steps 1 to 3](orchestration-round.md), [steps 4 to 6](orchestration-round-build.md), and [steps 7 and 8 with the current build limits](orchestration-round-review.md).
- [Communicate and hand over](orchestration-notes.md), then [hand over and resume](orchestration-handover.md).
- [Historical Swift catalog snapshot and live Rust server notes](orchestration-support.md) and [its remaining commands](orchestration-support-commands.md).
