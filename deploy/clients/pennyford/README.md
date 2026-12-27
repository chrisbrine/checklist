# Checklist on Windows and Linux

Pennyford's agents run inside the `t3code` container on Ubuntu under WSL2.
The same setup works on a Linux Docker host with Fleet's container layout.
No desktop session, local database, inbound listener or copy of Nalgrove's
machine credentials is required.

The Linux `checklist container-host` service verifies the provider process,
conversation and workspace locally. The provider starts the pinned
`checklist mcp --container` shim directly. Only the host holds its machine
credentials. It initiates HTTPS to Nalgrove on 8443 and uses the existing
transfer edge on 9443 for objects. Nalgrove remains the authority for
tickets, reservations, messages, review and permissions. A network failure
never starts an offline store or replays a write.

## Using Checklist in any project

Fleet registers Checklist for the whole agent container. The initial
workspace list pins known folders to their projects. It does not limit
where providers discover the tool. For worker access to all current and
future active projects, use the separate signed project grant in step 4.
It does not grant reviewer, coordinator or owner actions.

In each new folder, start a provider conversation and call `project_resolve`.
Verify the folder binding before selecting work. An unbound conversation
can use the first configured project for enrollment. That fallback does
not identify the local project. Find the intended project via `project_list`
or use `project_create` for a genuinely new project. Call
`project_workspace_bind` with its ID, then start a fresh conversation and
verify resolution before claiming files. Providers in the same container
can share a verified binding. Repeat the bind after a container or folder
replacement if its identity changes. No other project's files are edited.

## Optional native client

Build the [Rust client](../../../apps/relay/Cargo.toml) with Rust 1.85 or later.
These commands work in PowerShell and in a Linux shell from the repository root.

```sh
cargo test --locked --manifest-path apps/relay/Cargo.toml
cargo build --locked --release --manifest-path apps/relay/Cargo.toml
```

The executable is `apps/relay/target/release/checklist-relay` on Linux and
`apps/relay/target/release/checklist-relay.exe` on Windows. In the shared
Checklist build tree add `--target-dir server/target` to reuse the warm target.
For a visual client, `checklist-relay --web` opens the private Checklist
web app in the default browser. Supply another installation's DNS name with
`--web checklist.example.org`. Browser authentication and permissions apply.
This does not enable desktop signing, owner approvals or a native WebView.

Operators with local Docker access can run the following after setup.

```sh
checklist-relay example version
checklist-relay example connect
checklist-relay example tools
checklist-relay example call project_resolve
```

Replace `example` with an approved folder name. Set `CHECKLIST_WSL_DISTRO`
if the Windows distribution has a name other than `Ubuntu`. The client passes
arguments directly to Docker and preserves the CLI exit status and JSON.
The host enforces read-only queries. Each configured folder gets its own
executable link, so a typo cannot select the broker's fallback project.
For dynamically bound folders, use the provider MCP route. Never wrap a
provider's MCP session in this command, SSH or a TCP forward. The host needs
the original parent process and stdio descriptors.

## One-time setup after review and authorization

Use the reviewed files in this directory. Installing the units, enrolling
a new issuer and enabling automatic updates are separate operations.
Only the Linux host needs the broker. Building the optional native client is
independent of installation.

1. Confirm systemd, cgroup v2 with the systemd Docker driver, Python 3.11+,
   Fleet's CA and an up-to-date Fleet kit on the Linux host. Python 3.11+
   is also required in the container to verify JSON and TOML settings. Check that
   `t3code` runs as 1000:1000 in its own PID namespace. It needs the read-only
   `/shared` mount and the local project directory at `/workspaces`.
   Keep one trust domain per container. The [host policy](../../../docs/server/auth.md#container-host)
   applies. Verify provider executable paths against [the profile](profile_config.py)
   when the image changes.
2. Get the approved `client_sha256` from the **successful Nalgrove deployment**
   in `/opt/fleet/stacks/ai-agents/shared/run/checklist-deploy-status.json`.
   Check against the active Nalgrove release. Fleet's regular sync delivers
   the corresponding [Linux build](../linux/README.md). Never derive the
   approval pin solely from Pennyford's candidate.
3. On Pennyford's Ubuntu host, from this directory, run the following with
   the verified digest and actual registered project IDs. Repeat `--project`
   for each local folder, up to 32. The first is also the fallback enrollment.

   ```sh
   sudo bash install.sh receiver
   relay=/usr/local/lib/checklist-relay/relay.py
   sudo python3 -IB "$relay" prepare "$pin" --project "example=$project_id"
   ```

   Preparation checks the local folders and TLS installation identity and
   writes private provisioning inputs in `/etc/checklist-container-host`.
   By default it requests the worker actions listed in `profile_config.py`
   for Claude, Codex and Gemini. Repeat `--provider` to select a subset.
   Use `--full-agent` only for an explicitly approved request for all agent
   roles on those projects, including reviewer and orchestrator. The
   signed grant determines authority. No wildcard or folder scan is used.
4. For each selected provider use Fleet's container-mode
   `/opt/fleet/ai-agents/checklist-broker/provision.py` with its generated
   `/etc/checklist-container-host/<provider>.json`. Follow the Fleet broker
   guide for prepare, reviewed handoff, signed Mac `approve.py --container`
   and pair. Verify the provider, fingerprint, installation and project
   list. Keep approvals in the private pairing channel. The resulting
   `/var/lib/checklist-container-host/pennyford-t3code-<provider>/machine.json`
   stays on this host. Preserve mode 0600 and parent mode 0700.
   Never transfer an existing machine record. Re-pair only with the service
   stopped and the update hooks paused.

   With explicit permission for broad project access, apply a separate
   [signed project grant](../../../docs/server/auth.md#project-scope-for-a-container-worker)
   to each paired issuer. Use `--replace-grants ISSUER --all-projects` and
   exactly the sorted worker capabilities from the prepared profile. Use
   the same installation and owner authority as enrollment. The signed
   grant permit covers `issuer_id`, `capabilities` and `all_projects: true`.
   Verify the receipt before enabling the service. Omit this operation for
   an installation limited to configured projects and worker-created ones.
5. While idle, run `sudo python3 -IB "$relay" update "$pin"`. Verify the
   result is `updated` or `current` before running
   `sudo systemctl enable checklist-container-host.service`. The update
   merges Checklist into the local Fleet MCP registry, retains other tools
   and runs `fleet-agent sync-mcp` only if needed. Fleet regenerates Codex
   settings during that operation and can ask for project trust again.
   Use a fresh provider conversation. Run `service_info`, `project_resolve`
   and a scoped ticket read on two projects. Resolve an ambiguous home with
   the explicit project ID. Qualify a claim, message and source capture on
   a disposable project before relying on writes. For another authorized
   workspace, follow the [folder binding flow](../../../docs/server/auth.md#container-folder-binding-cl-586).
6. On Nalgrove, run `sudo bash install.sh sender` from this directory. Verify
   `systemctl cat fleet-align.service fleet-pc-updates.service` shows the
   post-update hook on both existing jobs. No new schedule or agent turn is
   created. Only install this sender after the receiver is ready.

## Updates, diagnostics and rollback

Fleet sync carries the static Linux binary every 15 minutes. The PC update
job refreshes the Ubuntu kit, including its MCP registry. Both jobs then
run [forward.py](forward.py) on Nalgrove. It checks the completed deploy
receipt against the active binary and sends only the digest through Fleet's
existing Pennyford SSH route. Offline or busy hosts retry at the next sync.
The receiver uses Fleet's own idle test and serializes activation. Other
Fleet jobs continue on failure. Inspect the two job journals on Nalgrove
and `journalctl -u checklist-container-host` on Pennyford for errors.

The active broker and shim use a hard link under `shared/run/checklist-relay`,
which Fleet excludes from sync. The source and run directory must share a
filesystem. Each activation keeps the previous admitted inode and atomically
switches the executable and configuration together. It checks the new
sockets, authenticated read-only connection, server ID, incarnation and
home project before accepting the release. It parses each provider's named
Checklist command and arguments before committing the update. Failed startup
or registration restores the previous release or stops a failed first
install. Recovery removes a registry entry added by the failed activation
and resyncs provider settings. An interrupted switch recovers at the next run. Retired
directories go to Fleet Trash. Sync repairs the MCP entry after kit updates.
An existing different Checklist entry is a conflict and stays untouched.
If the mounted registry is stale, reload the container during maintenance
and repeat the update. The optional operator executable and these installation
scripts are versioned separately from the automatically updated Linux runtime.

To pause updates, move only the installed `checklist-relay.conf` drop-ins
out of both units' drop-in directories and run `systemctl daemon-reload`.
To roll back, restore the reviewed release on Nalgrove and run its normal
sync and update with the matching pin. To retire the relay, pause updates,
disable and stop the broker, retire its managed MCP entry, sync provider
settings while idle and revoke the issuers through the owner channel.
Use managed Trash for retired files. Preserve private state until revocation
is confirmed. After any interrupted write use `command_status` before retry.

## Focused checks

Run the native tests above on both operating systems. From this directory
run `/shared/bin/fleet-task -- python3 -B -m unittest test_relay`. The tests
use disposable files and mock the operating system and service boundaries.
For host qualification, run the verified CLI with private sockets, a fresh
unpaired issuer and a network-disabled test container. Confirm configured
folders reach `DIAGNOSTICS_ONLY` and an unconfigured name has no query link.
This verifies admission and refusal only. Signed enrollment and a real
project operation remain separate deployment checks.
