# Claim, review and push route (CL-733)

Part of [work](work.md). The board shows where each ticket really is. There is no separate pre-merge review stage and no shadow review status.

## Claim at once

After the minimum eligibility read (`task_context`: `pickup_eligible`, `next_action`, prerequisites), call `work_claim` before you explore the code or plan, so the ticket moves from Queued to In progress. Reserve your best-known `file_scopes`; widen them with `work_scope_adjust` before you edit outside them.

## One Checklist Review before push and deploy

Each implementation package passes Checklist `Review` before push and deploy: `work_source_capture` + `work_submit`, then an independent `review_record` by a fresh non-contributor. Fix blocking findings first.

Native Rust `work_source_capture` has no `relevance` input. It archives the whole working tree, nonignored untracked files included, and `review_context.source_relevance` defaults to `{"mode":"whole"}`. Scoped freshness in [review evidence](review-evidence.md) applies only to legacy scoped captures.

- **One ticket in a clean checkout**: commit locally (do not push), capture and submit straight into `Review`.
- **Parallel wave in a shared checkout**: a finished worker stays In progress and checkpoints with `waiting_for_resource: "capture window"`. Report it as waiting, never as in review. The wave captures once the shared tree is a clean, compiling local commit candidate. Nobody changes the shared tree while a whole-tree review is open.
- Submit each ticket with `work_submit`. Use `batch_submit` only for an actual claimed batch.

## Push gate, rejects and the Done-then-push window

- Push `origin/main` only when every net change in `origin/main..HEAD`, including any wave integration commit, belongs to a passed review. A reviewed rejected commit with its `git revert` may stay in the range.
- On `reject`, fix forward with a new local commit, or `git revert` the change when its fix is deferred. Never rebase or reset shared `main`.
- Inside a round, ordinary source work may show Done shortly before its push. Push promptly; deploy only a reviewed `origin/main` tip ([deploy](deploy.md)).

## Installed and native observations

When an acceptance item needs an `installed` or `native` observation, stage the installation and run the checks while the ticket is In progress. Report it as verifying or staging, never as in review. Submit into `Review` once the installed evidence is attached ([submission](submission.md)). When only production can show an item, the independent source review still passes before `origin/main` deploys to production.
