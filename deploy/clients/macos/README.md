# Checklist Mac client templates

Use these templates during the approved cutover in a disposable profile first.
For Claude Desktop, apply the `checklist` object under `mcpServers`. For Codex,
apply the `mcp_servers.checklist` table to the active TOML configuration.
Preserve other providers' entries. Save the existing Checklist entry or its
absence for rollback. Stop if the existing entry differs from the expected
configuration. Restore the saved entry or absence to roll back.

The default origin is `https://checklist.nalgrove.home.arpa`. An override must
be a canonical HTTPS origin and must have its own enrollment. Install the
approved CA through system trust. Keep bearer tokens, pairing codes and private
keys out of both configuration files.

The machine host plist is disabled. The signed provider supervisor supplies
a peer-checked private Unix control socket and a separately verified workload
channel before a host can enroll a conversation. A bare launch of the template
has no supervisor socket and exits. The signed Mac supervisor and provider
isolation are qualified separately. Without a verified channel the shim offers
connection diagnostics and can report the still-unknown outcome of an explicit
write replay.

Deploy the shim and machine host from the same build. The templates give
the shim 60 seconds per stdio request. If you change the caller's tool
timeout, set its shim argument `--tool-timeout-secs` to the same value.
The deadline starts when the shim receives the request. The handshake,
catalog lookup, dispatch and reply share it. The shim reserves one second
for the reply. The host can stop earlier and requires the shim to
acknowledge dispatch before that cutoff. A cancellation received before
acknowledgment stops the call. After acknowledgment, the original request
receives its outcome. If a write outcome cannot be proved, the shim returns
the original command ID as unknown.

Keep the private control socket open for the lifetime of the channel. When the
host sends `{"verify_binding":true,"reenroll":false}`, verify that the original
workload channel still belongs to the same native conversation and workspace.
Reply with `{"verified_binding":<current BrokerBinding>}` after that check. The
host checks for the exact original binding and waits up to two seconds for the
reply. If verification fails, refuse the request or close the control socket.
Each renewal uses a fresh signed server challenge.

After a lost refresh reply, the host asks for verification again with
`"reenroll":true`. Include the supervisor's current machine credentials in
`machine_credentials` in that response. Use the same credential object as the
initial resume request. The host uses them for fresh enrollment and leaves
machine credential rotation with the supervisor.
