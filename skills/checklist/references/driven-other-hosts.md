# Other hosts

Part of [driven sessions](driven-sessions.md).

Before a host (for example T3 Code) gets a section here, observe and record:

- How the host gives its session identity to MCP servers and to shell commands, and whether the Checklist bootstrap finds the host process.
- Which sandbox or permission mode lets `checklist call` or `checklist mcp` reach the service, and what else that mode allows.
- That `service_info` returns the host's own session, separate from the orchestrator, in the expected project.
- How a finished session continues: whether a continued session keeps its Checklist binding or is refused as a new process, and whether a queued note can wake it.

Until then, report the host as unsupported for this route. Do not fake identity variables or reuse another session's identity.
