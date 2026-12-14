# Codex CLI (`codex exec`)

Part of [driven sessions](driven-sessions.md).

**Historical local Mac Swift service observation (19 October 2026, codex-cli 0.159.0, legacy Checklist build 47 — retired at cutover 10B).** On the deployed Rust server / Nalgrove containers, Claude, Codex, and Gemini (Antigravity) use container-host MCP directly (see [container hosts](driven-other-hosts.md)), while read-only scripts use `/shared/bin/checklist` over `/shared/run/checklist-host-ro.sock` (`READ_ONLY_CLI_CHANNEL` on writes). On macOS `codex exec`, the historical observation was:

- `codex exec` starts stdio MCP servers with a filtered environment that has no `CODEX_THREAD_ID`. The legacy bundled `checklist mcp` server could not find the native thread, so no Checklist tools appeared and no error was shown.
- Shell commands that Codex ran had `CODEX_THREAD_ID` and a `codex` ancestor process. From that shell, `/Applications/Checklist.app/Contents/MacOS/checklist call` bootstrapped the actual Codex thread as its own session.
- The `read-only` and `workspace-write` sandboxes blocked the local XPC service connection; only `danger-full-access` reached the legacy local Mac service.

## Procedure (macOS `codex exec`)

1. Decide which threads need Checklist. A helper that only edits files and reports back does not need it: the orchestrator keeps the claim, and the helper can stay in `workspace-write`. A thread that claims, reviews or sends notes needs the route below.
2. Start that thread in the registered project folder (`codex exec -C <project root> -s danger-full-access ...`). `danger-full-access` removes the sandbox for every shell command of the thread. Give such a thread a narrow task (for example, review only, no file edits), and do not use it for unrelated work.
3. Make the first command `checklist call service_info '{}'`. Continue only if `caller.session_id` equals the thread ID and `project_ids` (or `caller.project_id`) matches the project.
4. Call tools as `checklist call <tool> '<json arguments>'`. The names and arguments match the MCP tools; `checklist tools` lists the catalog. On the current Rust server/broker, **omit `command_id` on new writes** (`COMMAND_ADMISSION_REQUIRED` on client UUIDs) and reuse the original `command_id` only to retry an unknown outcome with identical input (legacy local Swift CLI calls supplied a random UUID). Use `checklist call --wait <tool> '<json arguments>'` for commands that can return an operation (`attachment_add`, `work_submit`, `backup_create`): it prints the final reply, exits 1 on failure and 124 on wait timeout.
5. Keep claim tokens out of prompts, notes, logs and reports that another agent reads. The thread obtains and uses its own tokens.
6. Finish all Checklist work in the same `codex exec` run that made the first call: connect, read context, claim, check, add evidence and record the verdict, submission or release before the run ends. Write the prompt so that the thread does not stop early to ask a question.
7. Do not use `codex exec resume` for more Checklist work. A resumed run is a new Codex process. Checklist binds a Codex thread to the process that first connected it (provider, PID and kernel start identity), and it lets only a verified Claude session resume after its process closes. On 19 October 2026 (build 47) a resumed reviewer thread got `NATIVE_SESSION_MISMATCH` on its first call. For later Checklist work, start a fresh thread. A resumed thread can still edit files or report without Checklist.
