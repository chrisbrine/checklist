# Combined round sequence, steps 1 and 2

Part of [coordination](coordinate.md). Next: [step 3](coordinate-sequence-checks.md).

Use this sequence for each authorized combined round, under the [fast round rules](coordinate-fast-rounds.md). Use the [reviewer and check-runner briefs](driven-brief-reviewer.md) for the independent sessions.

1. The implementation orchestrator integrates each round or names one integrator. That decision holds even when another note crosses it; note order never decides.
   Before anyone writes the shared checkout, every other participant that could build replies exactly: "agreed, I do not build".
   Only the integrator writes the shared checkout, and only in its announced write window.
2. Each hand-in contains `tree/`, `base/`, `files.json`, `base.txt` and `notes.md`.
   Each `files.json` entry has `path`, `sha256`, `base_sha256`, `mode` and `ticket`; `base.txt` identifies the starting revision. `notes.md` maps ticket hunks, checks, limitations and contributors.
   Verify hashes and modes. Compose in an assigned persistent build-slot workspace with a three-way merge per file using `base/`; stop on any conflict. Implementers, integrators and reviewers reuse fixed slot paths outside `~/Documents`, with `src/` and sibling `.build/`. When creating any persistent workspace, mark its root before source sync/build with `python3 script/clean_scratch.py --mark <slot> --purpose "persistent implementation/integration/review slot" --session-id <own session ID>`; migrate existing assigned slots the same way. Keep it marked across tasks and use `--release <slot> --session-id <own session ID>` only when the owning session retires its assignment. See the [marker and session-scope rules](driven-scratch.md). Sync sources with `rsync -a --delete --checksum --exclude .build --exclude .local <source>/ <slot>/src/`, verify the expected clean base (or the immutable capture fingerprint/files), and build with `--scratch-path <slot>/.build`. Never delete the slot cache or start a fresh cold build per task; only a new slot needs its initial build.
