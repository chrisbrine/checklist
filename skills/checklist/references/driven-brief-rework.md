# Rework brief template

Part of [driven sessions](driven-sessions.md).

Orchestrator pre-step: add each `<ticket>` to your Triage `<triage_key>` with `group_membership` before you start this session. A returned ticket usually comes back to its return Triage; check `triage_membership` first and add only a ticket that is not there.

Fill `<project folder>`, `<scratch folder>`, `<qualified round>`, `<ticket keys>`, `<triage_key>`, `<failed cases>` and `<handoff folder>`. Work only on the assigned failed/remaining tickets and preserve valid passing evidence with its original producer, target and hash. Your claim keeps each ticket in `<triage_key>`. Do not call `triage_orchestrate`. If the claim reply's `triage_membership.state` is `none`, send a note to the orchestrator.

1. Read the current tickets, findings and project instructions. Verify the assigned persistent workspace was marked by its owning session before source sync (including migration of existing assigned slots); keep it marked until that session retires it. Sync the assigned persistent slot's `src/` to the named rework base, preserving sibling `.build/`; verify the expected base before editing.
2. Use the [shared cache settings](driven-scratch-cache.md) for SwiftPM commands, including `--cache-path "$CHECKLIST_SWIFTPM_CACHE_PATH" --enable-dependency-cache` and the fixed `--scratch-path <scratch folder>/.build`. Follow the round's compiler slot cap. Never delete the warm slot cache.
3. Repair and check only `<failed cases>` and materially affected cases; name any invalidated inputs before broader rechecks. Hand in final/base bytes, hashes, new evidence, carried evidence and remaining observation limits in `<handoff folder>`, with the hand-in proof of the [fast round rules](coordinate.md#fast-round-rules) rule 1 (whole changed targets with wall times, a real-store copy run only when the change purposely targets storage or performance, and script tests with and without session identity variables).
4. At the end of the step, run the [scratch cleanup procedure](driven-scratch.md), preserving `<qualified round>` and `<scratch folder>`. Save its report, report skipped/kept bytes, and hand out-of-scope cleanup to the orchestrator. Do not install or drive the live app unless the task explicitly authorizes it.
