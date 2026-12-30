# Checklist Mac client templates

## Mac supervisor installation

The signed, hardened Checklist app stays user-owned. The installer copies the
digest-pinned CLI to `/Library/ChecklistMachine/checklist` and checks its
signature again before executing it as root. It saves the prior Checklist
entries and merges the new entries into the default Claude Desktop and Codex
profiles as the installing user. Python 3.11 or later parses TOML under that
user's account.

Supply public provisioning that identifies the approved server, incarnation,
desktop `project_id`, the installing account and the exact workspace grants.
The root installer emits the installation's attestor fingerprint and
provisioning digest. Once staging and initialization succeed, it publishes
the daemon plist and bootstraps launchd. The daemon keeps the provisioning
lease while it receives the first approval and starts its workload listener.

The same command upgrades an installed Mac in place. When the supervisor is
loaded, the installer unloads it, replaces the protected CLI and daemon plist
when they differ, keeps the provisioning, attestor and pairing state, and
bootstraps the daemon again. A different provisioning file is refused, with
one exception: `--replace-provisioning` replaces it when only `ca_pem`
changes and the machine has no `credentials.json` and no
`pairing-pending.json`. The attestor key and lease stay. The installer prints
the new provisioning digest and the pinned root's SHA-256.

`ca_pem` is `null` (platform trust) or exactly one self-signed CA certificate
in PEM form. With a certificate, the root daemon trusts only that root
(`Trust::PemRoots`, which disables the built-in roots). Use the public Caddy
local root of the production origin: the root daemon does not use the owner
account's trust, and the owner does not allow Keychain trust changes. At
start, the daemon makes one credential-free `GET /healthz` and logs
`server check: reachable` or the failure kind (for example `TLS trust`). A
failed pairing exchange logs its kind (`timeout`, `network`, `HTTP <status>`,
`decode or protocol`), never the code or a token.
The daemon writes one reason line for each pairing or workload refusal to
`/Library/ChecklistMachine/supervisor.log` (root-owned, mode 0640, the
installing account's group). The log restarts empty above 1 MiB.

```sh
./deploy/clients/macos/install-mac-host.sh --dry-run \
  --provision "$approved_mac_provision" --cli-sha256 "$reviewed_cli_sha256"
sudo ./deploy/clients/macos/install-mac-host.sh \
  --provision "$approved_mac_provision" --cli-sha256 "$reviewed_cli_sha256"
```

Use `--candidate-cli` only on a dry run. It checks the uninstalled candidate
with the same signing and digest requirements. A build with an exec grant
also takes the pinned `--codex-binary` path. Standalone exec and the persistent
desktop daemon share one lease and socket. This install does not qualify
running exec alongside the daemon.

The orchestrator computes the signed approval intent from the exact root
receipt and the approved project. After the installed app has the matching
signed permit and direct Mac pairing entry point, the same command accepts
`--pair --owner-issuer "$owner_issuer" --authority-epoch "$authority_epoch"`.
The app opens the root pairing socket directly and retains it for the
acknowledgment. The launcher never reads the one-use code.

```sh
/usr/bin/python3 -IB deploy/clients/macos/prepare-mac-host-pairing.py \
  --provision "$approved_mac_provision" --config-sha256 "$installed_config_sha256" \
  --fingerprint "$machine_fingerprint" --issuer "$approved_machine_issuer" \
  --project "$approved_project"
```

The currently installed app still needs the signed Mac approval entry point
and matching permit. If a finish is uncertain, reconcile the original approval
and command against persisted credentials before issuing another approval.

## Shim setup

Use these templates during the approved cutover in a disposable profile first.
For Claude Desktop, apply the `checklist` object under `mcpServers`. For Codex,
apply the `mcp_servers.checklist` table to the active TOML configuration.
Preserve other providers' entries. Save the existing Checklist entry or its
absence for rollback. Stop if the existing entry differs from the expected
configuration. Restore the saved entry or absence to roll back.

The default origin is `https://checklist.nalgrove.home.arpa:8443`. An override must
be a canonical HTTPS origin and must have its own enrollment. The account's
MCP entries use platform trust, which includes the owner account's Fleet CA;
the root daemon uses the `ca_pem` pin above. Keep bearer tokens, pairing codes
and private keys out of both configuration files.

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
A qualified launcher can provision a pending native proof on the same socket.
The shim advertises only `checklist_conversation_proof` until the supervisor
sends the admission byte and the broker confirms enrollment. The pending phase
lasts at most 60 seconds. Keep provider stdout under the native supervisor and
bind it to the one accepted shim. The bundled supervisor keeps unqualified
providers in diagnostics.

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

For workspace files, include `workspace_path` in the protected `serve`
provisioning action. Use the canonical directory verified for the workload,
with the enrolled `root_fingerprint` computed from the directory descriptor.
The host pins that directory and performs staging under the isolated channel
peer's effective UID and primary GID. The supervisor confirms the exact
binding again before staging, transfer and final dispatch. Omit `workspace_path`
for channels that have no local-file authority.
See [CLI workspace approval](../../../docs/server/auth.md#isolated-linux-cli-broker).

After a lost refresh reply, the host asks for verification again with
`"reenroll":true`. Include the supervisor's current machine credentials in
`machine_credentials` in that response. Use the same credential object as the
initial resume request. The host uses them for fresh enrollment and leaves
machine credential rotation with the supervisor.

## Recover a stopped Mac supervisor

First check the protected log and the original installation and server receipts.
An unreadable record, a different origin or a pending initial exchange without
saved credentials needs reconciliation of the original approval. Never repeat
an uncertain finish. A saved enrollment takes precedence over the original
pending receipt. A refresh challenge failure preserves that enrollment. Once
a refresh finish could have reached the server, an explicit empty credential
record prevents reuse, even across a restart.

For a confirmed empty refresh record, match the **used** initial approval,
machine issuer, computer ID, project and original configuration digest against
the owner records. With owner authorization, preview the exact inactive
installation and then add `--archive` to the same command.

```sh
sudo /usr/bin/python3 -IB deploy/clients/macos/retire-fenced-host.py \
  --computer "$computer_id" --project "$project_id" \
  --config-sha256 "$original_config_sha256" --used-approval "$used_approval_id"
```

The tool requires the exclusive lease and a stopped supervisor. It unloads
the inactive job and moves the entire installation to a new root-only
`/Library/ChecklistRecovery-<approval-id>/ChecklistMachine` directory. Preserve
that directory. Never copy a credential or key into the replacement.

Run the normal installer with the same signed computer identity, origin,
installation, project, account and approved providers. Give the new grants
fresh IDs and root references. A moved or recreated workspace needs a new
fingerprint and explicit approval. In server mode an approved, dedicated
empty directory can represent the project on this Mac. Keep the source on
the server. Check the emitted provisioning hash, new attestor, computer ID and
exact grants before signing one fresh approval for a new issuer. Confirm
pairing, restart and check the new enrollment before revoking only the old
machine issuer through the owner app. Reconcile an uncertain response before
taking another step. To abandon an attempt, preserve any new installation
separately under root protection and reconcile or revoke its specific issuer.
Restoring the original directory while unloaded restores the fenced state for
diagnosis only. It cannot make a spent approval or refresh usable again.

## Signed machine-host pull updates

After installing and enrolling the supervisor, follow the
[channel guide](../../../docs/auto-update.md) for `darwin-universal`.
Preinstall the reviewed operator relay beside the CLI in
`/Library/ChecklistMachine`. Use a protected Python installation with
cryptography, the root-owned updater tree and `update.json` paths in
[the LaunchDaemon template](com.checklist.channel-update.plist). Configure
the machine's workload sockets, admission and readiness hooks. The universal
CLI must also pass the installer's hardened runtime and Apple team and
identifier checks. A lipo build alone does not qualify. Pairing and
provisioning files stay in place.

Use the updater account's managed Trash on the same volume, such as
`/private/var/root/.Trash` for root. Verify a manual poll first. With schedule
authorization install the template as root:wheel, mode 0644 in
`/Library/LaunchDaemons`, then bootstrap that plist with `launchctl bootstrap
system`. Check `update.log`. Pause with `launchctl bootout
system/com.checklist.channel-update`. The updater unloads and bootstraps
the supervisor only inside the admission fence and waits for fresh sockets.
