# Scratch cleanup and cache settings

Part of [driven sessions](driven-sessions.md).

Legacy Mac Swift scope: `script/clean_scratch.py` and persistent SwiftPM `.build/` slot rules below apply to the retired root Swift package on macOS; in active container/server workflows, write ticket output outside the repository and move retired temporary files to `/workspaces/.trash/` (never permanently delete).

CL-202 applies at the end of each check-runner and rework step, and at each combined-round boundary. Reviewer steps run no scratch cleanup preview or apply; the orchestrator covers review scratch at the next round boundary. Check-runner and rework steps clean only their own session's disposable scratch. Mark every persistent implementation, integration, build or review workspace **when it is created, before syncing sources or building**: `python3 <project folder>/script/clean_scratch.py --mark <scratch folder> --purpose "persistent review/build slot" --ticket <KEY> --session-id <own session ID>`. Keep the marker at the workspace root beside `src/` and `.build/`, outside source-sync deletion. Names such as `rv1`, `rv2`, `rv3`, `rw-current` or any other name have the same protection. The owning session marks existing assigned slots before reuse too. Do not release a workspace between tasks while it remains assigned for reuse. Only its owning session releases it when retiring the assignment: `python3 <project folder>/script/clean_scratch.py --release <scratch folder> --session-id <own session ID>`. Re-mark a released slot before reusing it. Release changes eligibility and keeps the usual process, quiet-period and qualified-copy checks. A release preserves the marker file’s prior activity time while an exact observation of the owning session’s completed write is available, including a fresh release passed to install apply. A later marker edit invalidates that proof even if it preserves mtime. Directory and payload timestamps still govern the 45-minute quiet window. A torn marker keeps the folder for reconciliation.

## Parts

Read these in order:

1. [Markers and cleanup scope](driven-scratch-markers.md).
2. [Ticket binding and post-install cleanup](driven-scratch-tickets.md).
3. [Preview and apply](driven-scratch-apply.md).
4. [Containers and split rounds](driven-scratch-containers.md).
5. [Stage journal and recovery](driven-scratch-recovery.md).
6. [Trash final gate](driven-scratch-trash.md).
7. [Qualification runs and slot markers](driven-scratch-qualification.md).
8. [Retention, warm builds and cache settings](driven-scratch-cache.md).
