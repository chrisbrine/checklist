# Running-thread notes (CL-410)

Part of [driven sessions](driven-sessions.md).

**Mac host / legacy local service hook (CL-410).** A running exec worker's next successful `checklist call` prints `data._checklist.pending_notes` when its current recipient generation has pending ordinary notes. It names the project, message, delivery and ticket without a body. The same field reaches a native MCP Codex worker. Read `session_inbox` for the note and acknowledge only after reading. A note-query failure reports unavailable without replacing a successful command result. This reply route runs at the next Checklist call; it does not run between calls.

For between-call pickup, start a fresh run with the synchronous command hook. This exact form enables it for this run only (replace the project root and task prompt):

```sh
codex exec -C /absolute/registered/project -p sol -s danger-full-access \
  -c 'hooks.PostToolUse=[{matcher="*",hooks=[{type="command",command="/Applications/Checklist.app/Contents/MacOS/checklist codex-post-tool",timeout=3}]}]' \
  --dangerously-bypass-hook-trust \
  'First verify Checklist service_info identifies this actual thread and project. Hold your own ticket. Complete the assigned work. Read pending Checklist notes before the next main step; acknowledge only after reading. TASK PROMPT'
```

`-p luna` uses the same hook form. The bypass flag skips hook trust only for this invocation; it is not a permanent setup instruction. A normally reviewed and trusted current hook can omit that flag. In the measured untrusted no-flag run the hook did not run. Do not write config or trust files as a workaround (repo reference for proposed native TOML setup: `docs/integrations.md`, Codex note routes CL-410; the owner/orchestrator decides permanent installation).

The hook reads at most 1 MiB of stdin and uses a 1.5-second handler watchdog, plus executable launch time. After stdout, its confirmation has a separate 1.0-second limit. It prints pending note excerpts as additional context, or no stdout on an empty result or error. Errors log a reason and exit zero. The stdin `session_id` selects among the rollouts that the nearest native Codex process holds by kernel descriptor, so a run with subagents works, and the hook uses the ordinary authenticated bootstrap. A UUID that the process does not hold fails closed. It never trusts a supplied identity variable, stdin path or the app's selected project. Limit: a subprocess of one Codex process can select any rollout of that process, which gives it no more than `checklist call` there.
