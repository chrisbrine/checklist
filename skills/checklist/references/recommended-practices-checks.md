# Recommended practices: checks, diagnosis and storage

Part of [recommended practices](recommended-practices.md). Next: [reviews and rework](recommended-practices-rounds.md).

## Measurements

**Do not measure timing beside heavy work.** Disk-heavy copies (backups, store seeds, migrations) and other builds change timing results. Run a latency or traffic check alone, and record the load average and disk activity at each check's start and end. Do not wait for a perfectly idle machine; record the conditions instead. *Why:* a timing taken beside a large copy can be several times slower and proves nothing about the change. *Example:* a note-latency median measured beside a multi-gigabyte backup was about three times the median measured alone.

**Prove a bound with a measure that can prove it.** Use a measure whose own cost is well below the limit. *Why:* if the probe takes longer than the target, it cannot show that the target was met. *Example:* a UI-automation probe on a large screen took longer than a 300 ms target, so the team added an in-app timing log and used the probes only as a cross-check.

**Compare base and final runs under the same conditions.** Alternate the base and the final run of each target, repeat them, compare medians, and record the time spent waiting for a shared resource apart from the run itself. *Why:* runs taken at different times or loads differ for reasons that are not the change. *Example:* a target that gained tests between base and final takes longer for a reason that is not a regression; count the tests on both sides.

## Diagnosis

**Read the evidence before you name a cause.** Compare the history times of the service with the times of the report, and read the client's and the operating system's own logs. *Why:* a cause named from memory is often wrong, and its fix does not hold. *Example:* for a screen that showed old data, the logs showed that the client kept requesting updates and that the screen changed only after the user's first click; that ruled out a stopped update loop.

**When a problem does not reproduce, fix the proven paths and add a guard.** Fix each code path that can produce the symptom, add a check that enforces the limit whatever the cause, and add a log that names the path if the symptom returns. *Why:* an unreproduced symptom can return, and a guard bounds its effect while the log finds its cause. *Example:* a client that could show old rows got a re-read whenever its display fell more than two seconds behind the applied changes, plus a log line for each such re-read.

## Stores and backups

**Watch the project's storage against its limits.** Check the project's storage status and backup results after each round, and act at about 80% of a limit. Keep captures and attachments to what reviews need. *Why:* a store that passes a backup limit can no longer be backed up, and every later check that needs a fresh backup stops. *Example:* exclude build output and vendored dependencies from source captures, so each submission adds only the project's own files.

## Tests

**Keep test levels apart.** Unit tests use fakes and prepared templates. Real-size, timing and soak cases run in a separate qualification group. End-to-end checks run at round commits or on purpose. Each change runs only the tests that its changed paths select. *Why:* mixing levels makes every build slow and makes timing cases fail under parallel load. *Example:* moving 22 real-size and soak cases out of the default suite cut it from about 18 minutes to under 3.

**Keep margin on suite time limits.** Aim well below the limit. *Why:* a suite that passes only on a quiet machine fails when reviewers build at the same time. *Example:* a suite measured at 140 s alone took 200 s under review load against a 180 s limit; after the margin work it took about 110 s even beside a second build.
