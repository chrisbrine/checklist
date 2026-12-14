# Container hosts (T3 Code) and other hosts

Part of [driven sessions](driven-sessions.md).

## T3 Code containers on Nalgrove (supported)

T3 Code container sessions running **Claude**, **Codex**, and **Gemini (Antigravity, issuer `t3code-gemini`)** connect through the Linux container host (`checklist-cli-container-host`), which proves container identity, provider parent, stdio holders and conversation ID.

- Use discovered MCP tools directly; omit `command_id` on new writes (`COMMAND_ADMISSION_REQUIRED` on client UUIDs).
- Read-only scripts inside enrolled workspaces run `/shared/bin/checklist connect|tools|call <tool> '<json>'` over `/shared/run/checklist-host-ro.sock` for the 45 read-only tools (mutating calls refuse with `READ_ONLY_CLI_CHANNEL`).
- Live enrolled Claude threads in the pinned T3 container support the bounded pointer-only T3 container wake (owner direction, 8 December 2026); Codex and Gemini threads stay on MCP pickup. **Start in T3** (`T3_START_UNAVAILABLE`) and **Open in T3** stay off in this release.
- Never work around refusal codes such as `NO_SESSION_ID`; report the exact code.

## Other unrecorded hosts

Before another host gets a dedicated section here, observe and record:

- How the host gives its session identity to MCP servers and to shell commands, and whether Checklist bootstrap finds the host process.
- Which sandbox or permission mode lets `checklist call` or `checklist mcp` reach the service, and what else that mode allows.
- That `service_info` returns the host's own session, separate from the orchestrator, in the expected project.
- How a finished session continues: whether a continued session keeps its Checklist binding or is refused as a new process, and whether a queued note can wake it.

Until then, report an unrecorded host as unsupported for this route. Do not fake identity variables or reuse another session's identity.
