# Check-runner brief template, steps 6 to 9

Part of [driven sessions](driven-sessions.md).

6. For a live-update check, record the open synthetic ticket and scroll position before and after the change. For a badge/count check, record baseline, added-item count, in-app toggle off/on and return to zero where required. Restore app settings, remove synthetic records through supported commands and verify their final states. Record any incomplete cleanup.
7. Write a report in `<evidence folder>` naming the actual runner, build ID, slot/seed, each acceptance item, method, commands, observations, load values, limits and synthetic record final states. Hash the report and screenshots with SHA-256. Use `attachment_add` on `<task_id>` with an authorized managed source, `expected_sha256` and a description naming you as check runner and the exact `<build ID>`. Attach the report and key screenshots before the ticket owner submits; retain attachment IDs and hashes.
8. Close the clearly marked test GUI after the bounded check and restore the real Checklist window. Report slot cleanup to the implementation orchestrator, which destroys the owned slot with `script/test_instances.py destroy --slot <slot>` after evidence capture; do not destroy another runner's slot. Synthetic projects must leave no live installation records or enrollments. Archiving retains projects and is not cleanup; report the destroy receipt or incomplete removal. Finish evidence attachment in this run without asking the owner engineering or sequencing questions.

9. Finish with the [scratch cleanup and cache settings](driven-scratch.md) step after the test GUI closes and evidence is preserved. Include the preview/apply result and retained bytes in the report.

Final report: actual Claude, Codex, or Gemini conversation/session identity; build ID and slot; each acceptance item shown yes/no with the key observed values; report and screenshot attachment IDs with SHA-256; synthetic data final states; cleanup result; anything not checked and why. These are observations, not review verdicts.
