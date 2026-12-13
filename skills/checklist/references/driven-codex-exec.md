# Codex CLI (`codex exec`)

Part of [driven sessions](driven-sessions.md).

Observed on 19 October 2026 with codex-cli 0.159.0 and installed Checklist build 47:

- `codex exec` starts stdio MCP servers with a filtered environment that has no `CODEX_THREAD_ID`. The bundled `checklist mcp` server cannot find the native thread, so no Checklist tools appear in the thread and no error is shown. A `-c mcp_servers.checklist=...` override does not change this.
- Shell commands that Codex runs have `CODEX_THREAD_ID` and a `codex` ancestor process. From such a shell, `/Applications/Checklist.app/Contents/MacOS/checklist call` bootstraps the actual Codex thread as its own session. Its caller `session_id` is the thread ID, and its installation differs from the orchestrator's.
- The `read-only` and `workspace-write` sandboxes block the call. `workspace-write` cannot write the Checklist folder in `~/Library/Application Support`. With that folder added as a writable root, the call returns `OUTCOME_UNKNOWN` because the sandbox blocks the service connection. Only `danger-full-access` reached the service.

## Procedure

1. Decide which threads need Checklist. A helper that only edits files and reports back does not need it: the orchestrator keeps the claim, and the helper can stay in `workspace-write`. A thread that claims, reviews or sends notes needs the route below.
2. Start that thread in the registered project folder (`codex exec -C <project root> -s danger-full-access ...`). `danger-full-access` removes the sandbox for every shell command of the thread. Give such a thread a narrow task (for example, review only, no file edits), and do not use it for unrelated work.
3. Make the first command `checklist call service_info '{}'`. Continue only if `caller.session_id` equals the thread ID and `project_ids` contains the project.
4. Call tools as `checklist call <tool> '<json arguments>'`. The names and arguments are the same as the MCP tools; `checklist tools` lists the catalog. Each write needs a new random UUID `command_id`; reuse it only to retry the same command with the same input. Use `checklist call --wait <tool> '<json arguments>'` for any command that can return an operation (for example `attachment_add`, `work_submit`, `backup_create`): it prints the final reply, exits 1 when the command failed and 124 when the wait ended first.
5. Keep claim tokens out of prompts, notes, logs and reports that another agent reads. The thread obtains and uses its own tokens.
6. Finish all Checklist work in the same `codex exec` run that made the first call: connect, read context, claim, check, add evidence and record the verdict, submission or release before the run ends. Write the prompt so that the thread does not stop early to ask a question.
7. Do not use `codex exec resume` for more Checklist work. A resumed run is a new Codex process. Checklist binds a Codex thread to the process that first connected it (provider, PID and kernel start identity), and it lets only a verified Claude session resume after its process closes. On 19 October 2026 (build 47) a resumed reviewer thread got `NATIVE_SESSION_MISMATCH` on its first call. For later Checklist work, start a fresh thread. A resumed thread can still edit files or report without Checklist.
