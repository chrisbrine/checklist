# Codex exec runs: lifetime, identity and stage scope

Part of [driven sessions](driven-sessions.md).

## Run lifetime

- A run that ends does not release its claim, prove native closure, complete work or acknowledge a message. A claim that a finished run still holds stays until an eligible session takes it over with `work_takeover` and a reason, or the owner recovers it.
- A queued Checklist note does not wake a finished `codex exec` thread, and a resumed thread cannot read that thread's inbox. Send the next step to a fresh thread in its prompt.
- A finished run does not wake its orchestrator. The orchestrator keeps its own bounded wake watcher; see [coordination](coordinate-wakes.md).

## Identity and review independence

- Each `codex exec` thread is a session separate from its orchestrator. Its Checklist authority belongs to the process of the run that connected it, not only to the thread ID.
- A fresh thread is a new session. It gets no claim, message or authority of an earlier thread, and it follows the ordinary claim and takeover rules.
- A thread that edited files for a ticket is an implementation contributor, even when the orchestrator held the claim and the thread never connected to Checklist. Record its thread ID in a note on the ticket. It never reviews that ticket.
- A fresh thread that did not contribute can review, under the ordinary review rules in [review](review.md).

## Stage scope in private copies and runner preparation (legacy local Swift builds)

For the retained legacy local Mac Swift build scripts (`script/build_and_run.sh`, retired at cutover 10B), an authorized private-copy stage uses `CHECKLIST_BUILD_SCOPE=private-copy ./script/build_and_run.sh --stage --ticket KEY` (stage modes refuse without ticket keys; CL-359); the orchestrator prepares a disposable runner-only stage with `CHECKLIST_BUILD_SCOPE=test`. The measurement helper always selects `measurement` for every measured build and warmup. These local stages record version `<VERSION>.0`, ordinal `0` and `installable:false`, without consuming the shared installation series. A private integration copy intended to produce the installed round instead uses `CHECKLIST_BUILD_SCOPE=install` from its first stage. Local captures cannot be installed or promoted: restage the same tree with `install` and qualify that new exact fingerprint. Runner permission limits in the [brief templates](driven-briefs.md) still apply; this scope choice does not authorize a runner to build or install (repo reference: `docs/self-hosting.md`, Build versions).

## Limitation

The MCP route for `codex exec` stays unavailable while Codex does not pass the thread identity to MCP servers. Do not set `CODEX_THREAD_ID` or another identity variable by hand: Checklist must observe the actual host, and a supplied value is not evidence.
