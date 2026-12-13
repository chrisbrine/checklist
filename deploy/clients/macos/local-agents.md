# Mac-local Checklist agents

Use the signed app and the protected supervisor on the Mac. The project source
and ticket data can stay on the server. An owner can approve a dedicated
empty directory for a remote project. The directory must be owned by the
installing account, mode 0700, and free of symbolic links and extended ACLs.
Only launch a local client inside the exact directory. A T3 thread that runs
on the server still uses the server's broker, wherever its window is open.

Each local provider needs a separate workspace grant in the signed Mac
approval alongside the existing Desktop grant or grants. Use a distinct
installation UUID, workspace ID and root reference for each. The Mac grant
uses the same project pin and worker permissions as Desktop. Give each new
root the form `mac-<40 lowercase hex CDHash>-<unique label>`. Read the native
provider's active architecture CDHash with `codesign -dvvv`. The full root
reference is part of the approved device and inode fingerprint. An updated
provider build or a recreated directory needs fresh qualification and approval.

| Provider | Grant | Required live evidence |
| --- | --- | --- |
| Claude Code | `claude_mac` | One signed Claude Code worker generation, including calls it delegates |
| Codex CLI or app-server | `codex_mac` | Host-authored thread ID for each call and the corresponding open rollout |
| Gemini via Antigravity CLI | `gemini_mac` | One unambiguous open conversation database |

The supervisor checks the signed, hardened shim and provider, parent generation,
reciprocal stdio ownership, matching working directories and approved build.
The normal project and capability checks apply. A local provider session
has no Desktop delivery, isolation claim or T3 thread authority. It can use
authenticated MCP pickup. Claude Code uses its native user install, Codex uses
the signed CLI outside the app bundle, and Antigravity uses `~/.local/bin/agy`.
The default account registries are required.

Configure an enabled stdio server named `checklist` in the local T3 environment
and each client. Keep all other entries. The installer manages Claude Desktop,
Claude Code and Codex. Use the T3 MCP server editor for T3 and the Antigravity
MCP settings for Gemini. Use this command with no credential environment.

```sh
/Library/ChecklistMachine/checklist --server https://checklist.nalgrove.home.arpa:8443 mcp --supervised --tool-timeout-secs 60
```

In a fresh conversation call `service_info` and refresh tools. A client that
caches discovery may need to reconnect after the first successful call.
A disconnected response is diagnostic only. For `NO_SESSION_ID`, preserve
the report and check the live conversation and workspace before retrying.
Check the protected supervisor log for a changed provider build or grant.
Use `attachment_add` with managed `report_text`, a name and the exact SHA-256
of the UTF-8 bytes. To verify an original, pass the listed object version,
offset zero and the exact byte length for a short report. Check EOF and the
returned bytes. Reconcile an unknown write with its command ID before any
replay. A read error does not undo a completed upload.
