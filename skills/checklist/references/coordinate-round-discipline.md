# Round discipline: scripts, estimates, lanes and turns

Part of [coordination](coordinate.md).

## Gate and install scripts

- A gate script stops on the first failed step and reports that step. It does not continue to later steps and report a summary.
- An install script reads the post-install report and shows its failures. An exit code of 0 from the copy step does not prove the install.
- A hand-in that adds or gates a test, adds a timing assertion or makes a test read a repository file runs the project's selector test on its tree (`scripts/test_affected_tests.py` in the Checklist project). The compose step runs it again on the composed tree before any build.

## Measured estimates

An ETA comes from the measured step times of the current round: build, tests, store copy, install, backup, packets and reviews. Use the latest measured time of each step, not a worst case from an earlier round. Name every unproven item that can move the time, and do not assume that every review passes. For a step with no measurement in this round, give the earlier measurement with its round, or say that no measurement exists.

## Heavy-job lanes

A heavy job is a Swift build or test compile, a store copy, a live backup or a package run that compiles.

- Run no Swift build, store copy or package run beside a store copy or live backup. Each store copy and each live backup has its own lane.
- Run at most 2 heavy jobs at once. The round plan states this number, and a project can state another number. A check runner in an empty-seeded test slot is not a heavy job; creating a slot from a store copy is.
- Record `sysctl -n vm.loadavg` at the start and the end of each heavy job.
- Lanes decide which jobs run together. Do not wait for a low load value. When load affects a measured case, rerun that case once and record both results.

At host load 100, slot copies took 1,834 s against 867 s, and a live backup failed its 1,800 s deadline.

## Orchestrator turns

- At the start of each turn, check whether a session or subthread that you started has finished. Save its report, then close each finished one in that turn.
- Pick the reasoning effort for each task: lower for docs and small scripts, the highest only for root-cause, storage or concurrency work.
- When a project asks for a provider mix, record the provider per run in the hand-in or the ticket note.
- A helper can start its own subagents; see [helper hand-ins and call limits](driven-helpers.md#helper-hand-ins-and-call-limits).
- For a check of operation scheduling, choose a read from [reads that run as operations](driven-helpers.md#reads-that-run-as-operations).
