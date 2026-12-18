# Combined round sequence, steps 4 to 9

Part of [coordination](coordinate.md).

4. While a submitted ticket waits for a verdict, nobody writes in its review target. Keep the captured source immutable.
   Native Rust `work_source_capture` archives the whole working tree, so nobody changes the shared tree while a whole-tree review is open; finished wave workers wait in a [capture window](review-route.md).
   Legacy scoped captures protected only their file scopes, `additional_paths` and every `AGENTS.md`, `CLAUDE.md` and `docs/agents/*.md` (CL-627); see [review evidence](review-evidence.md) (repo reference: `docs/source-evidence.md`).
5. Before any ticket owner submits, the implementation orchestrator opens the commit slot.
   Check the diff for private material, commit locally without pushing, record the receipts, then close the slot. Checkout writes in this slot affect only `.git`.
   Push and deploy to production only after the reviews pass, under the [push gate](review-route.md#push-gate-rejects-and-the-done-then-push-window).
6. Run installed checks in disposable fixtures or (for retained legacy local Mac builds) isolated test slots, up to four in parallel, seeded empty or with small synthetic fixtures unless an acceptance item or required storage gate needs a verified real-store backup. Keep legacy slot folders outside `~/Documents` (repo reference: `docs/test-instances.md`). The implementation orchestrator assigns fresh non-contributor check runners; keep the live app window available to the owner.
   Each acceptance item needing an installed/native observation has the runner's report attached with `attachment_add` before submission. Its description names the exact build ID. Until then the ticket stays In progress (verifying or staging, never in review).
   After each runner finishes and closes its test GUI, preserve its evidence and run the scratch cleanup step; record skips without waiting or polling.
   Supply `acceptance_evidence` on `work_submit` (or each `batch_submit` member), with `check_runner_report` references and matching `evidence_manifest.installed_build_id`; a limitation alone cannot cover an installed/native observation.
7. The review orchestrator starts a fresh non-contributor reviewer session (Claude, Codex, or Gemini per effective project policy — for example `gpt-6.1-sol` in observed Mac rounds) per review batch. The review orchestrator owns independent reviews and verdict routing only. The reviewer uses `review_batch_inputs`, `batch_prepare`, `batch_claim` and `batch_review_record` as the [reviewer brief](driven-brief-reviewer.md) specifies.
   After each rework step finishes, preserve its hand-in and run the same scratch cleanup step for its own scratch only. Reviewer steps run no scratch cleanup; the orchestrator covers review scratch at the next round boundary. Use `CHECKLIST_SWIFTPM_CACHE_PATH` for the shared dependency cache and `CHECKLIST_COMPILATION_CACHE_MAX_BYTES` for the documented CompilationCache budget in every brief; the measured round remains separate.
   Failed tickets go to the implementation orchestrator. It reworks each failed ticket itself or gives it to a session that it started for that Triage. The reworked ticket returns to the review orchestrator for a failed-only independent recheck. Recheck only failed, inconclusive or materially affected cases; preserve valid passes and their original producer, target and hash.
8. Agents decide engineering, process and repository questions themselves. Read earlier owner answers; ask the owner only for an uncovered decision that an agent cannot undo.
   Never ask a covered question twice. On `COVERED_BY_EARLIER_ANSWER`, use the cited answer instead of repeating the request.
9. Keep finished work moving through sequencing questions: choose the reversible option, record the decision and proceed within the authorized scope.
   Record genuine blockers with their next permitted step; a sequencing preference is no reason to park finished work.
