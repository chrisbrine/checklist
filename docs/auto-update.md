# Checklist channel updates

[One poll](../deploy/updater/update.py) runs as the installation owner.
Use **testing** for qualified promotions or **nightly** for reviewed daily
builds. These are the only streams. Change `stream` in the protected local
config and keep the same state file. Each stream must advance beyond its own
last installed sequence, including after a switch back. To return to testing
when its last installed version is still current, wait for a newer promotion.

This is an opt-in installation layout. Review, qualify the exact host gates,
and get deployment and scheduling authorization before enabling it. The
existing Nalgrove production route remains `checklist-deploy`. Do not point
a channel timer at a live Fleet slot or run two deployment owners on one root.
No part of a feed may select a command, destination root, trust key or timer.

## Trust and setup

Install the reviewed repository tree (including `scripts/release`,
`deploy/updater`, the host adapter and preparation scripts) under a protected
prefix. Use Python 3.11+ with `cryptography` installed for that interpreter.
Linux can also use the shared verifier's OpenSSL 3, memfd and procfs fallback.
Use the host trust store for HTTPS and a separately authenticated, canonical
public pin file. Follow [the v1 contract](release-pipelines.md) for pin format
and rotation. Never use fixture pins. For private releases supply
`GITEA_TOKEN` and `GITHUB_RELEASE_TOKEN` independently via the approved
secret launcher. Keep credentials out of config, task arguments and logs.

Each poll starts with the fixed Gitea release download URL and tries the
GitHub mirror independently if necessary. Private GitHub assets use its
release API. Download redirects require HTTPS and lose authentication.
Only in-process tests can inject loopback HTTP. The updater verifies
`channel-STREAM.json` and its detached signature under the rolling tag,
then the entire `SHA256SUMS` and each selected archive under the immutable
versioned tag. It checks canonical bytes, the trusted Ed25519 fingerprint,
the publication and expiry window (at most 30 days), version, sequence,
size, digest, inventory and executable headers. Failed provider attempts
never share staged files. An exact authenticated repeat of the active
manifest returns `unchanged` without activation. Conflicts, lower versions,
expired releases and replays against an inactive floor fail closed.

Example relay configuration for a dedicated Linux installation:

```json
{
  "stream": "testing",
  "target": "linux-amd64-musl",
  "root": "/srv/checklist/relay",
  "trash": "/srv/checklist/Trash",
  "pins": "/etc/checklist-updater/release-keys.json",
  "hook": ["/usr/local/libexec/checklist-host-gate"],
  "sockets": ["/run/checklist-host.sock", "/run/checklist-host-ro.sock", "/run/checklist-host-integration.sock"],
  "busy_files": ["/run/checklist-turn.active"]
}
```

Use real canonical absolute paths and the host's actual socket names.
Precreate an administrator-controlled installation root and a managed Trash
directory on the same filesystem. Protect all ancestors, state, trusted code,
receipt files and hooks from modification by clients or other users.
Servers use target `linux-amd64` and require `stack` pointing at the reviewed
Fleet Checklist stack. They omit sockets. The dedicated server and Linux
client roots each have a relative `current -> release-NAME` link to a
working, qualified baseline. Mac and Windows use fixed names in the root.
Preinstall both tools before enabling updates on those platforms.

Seed `ROOT/.channel.json` once from trusted installed release history. Only
a host that has never used either stream may start with this example.
Match `target` to the config. Create an empty `ROOT/.sessions.lock` readable
by the session launcher. Missing or damaged channel state stops the poll.

```json
{
  "target": "linux-amd64-musl",
  "floors": {
    "testing": {"sequence": 0, "version": "0.0.0-testing.00000000.0"},
    "nightly": {"sequence": 0, "version": "0.0.0-nightly.00000000.0"}
  }
}
```

Run `python3 -IB deploy/updater/update.py CONFIG.json`. A successful poll
reports `updated`, `restored`, `unchanged` or `deferred` as JSON. Deferred hosts retry
on the next tick. A nonzero exit needs investigation. Check the local
gate logs without exposing credentials. Keep one persistent state per
installation across provider, channel, tool and config changes.

## Fleet server adapter

Use [server_adapter.py](../deploy/updater/server_adapter.py) for an installation
with dedicated systemd services. Supply this `server` section alongside the
common `root`, `trash`, `pins`, `stream` and `target` fields. Omit `hook`.
These unit names and internal probe addresses are examples. The stock
Nalgrove deployment uses Compose and Fleet slots. It still requires the
authorized deployment route until a separate channel layout is provisioned.

```json
{
  "target": "linux-amd64",
  "stack": "/opt/fleet/stacks/checklist",
  "server": {
    "deploy": "/opt/checklist/deploy",
    "state": "/var/lib/checklist-deploy",
    "slots": "/var/lib/checklist-channel/qualified",
    "ingress": "checklist-channel-admission.service",
    "probe_unit": "checklist-channel-probe@.service",
    "probe_url": "http://127.0.0.1:8281",
    "units": {
      "checklist-server": "checklist-channel-server.service",
      "checklist-web-gateway": "checklist-channel-web.service",
      "checklist-transfer-edge": "checklist-channel-transfer.service",
      "checklist-integration-edge": "checklist-channel-integration.service"
    },
    "ready_url": "http://127.0.0.1:8081/readyz",
    "web_url": "http://127.0.0.1:8181/"
  }
}
```

Each of the four serving units executes its binary directly under `ROOT/current`. Point
the gateway's private assets listener at `current/web-bundle`. Keep
`current/slot` bound to the matching protected settings and owned store.
The admission unit must drain writers and streams on stop, keep them
fenced through service restarts, and reopen idempotently on start.
Keep its control and the probe listeners private.

1. Prepare a trusted directory under `slots` named for the full signed commit.
   Give it the Fleet `migration-plan.json` with `before_sha`, `target_sha`,
   `applied_rows` and `upcoming_rows`, plus `server.toml` for a separately
   restored candidate database. The backup operator supplies
   `qualification.json` with `commit`, `forward` and `prior` (server binary
   SHA-256 values), Fleet settings `slot`, absolute protected `backup` path
   and independently verified `backup_sha256`. Keep credentials in private
   mounts. Never point the candidate at the active database. The operator
   must ensure the prepared store reflects the fenced source, including
   writes since the snapshot. Do not enable the timer without that guarantee.
2. Before closing admission, the adapter runs the extracted
   `checklist-server --transfer-edge-sha256`. Its output must equal the
   SHA-256 of the extracted `checklist-transfer-edge` in that same signed
   archive. A missing pin, failed command or mismatch stops preparation
   before any service action. The adapter validates both web inventories
   and retains the full SHA-256 of each `asset-manifest.json`.
   [Release staging](../scripts/release/stage.py) builds the host Cargo
   programs together and does not set `CHECKLIST_TRANSFER_EDGE_SHA256`
   itself. The publisher must supply the digest of the final edge bytes
   when compiling the server and verify the pair before signing. The
   updater never rebuilds binaries or compares them with a Fleet build.
3. Under the fence the adapter runs `manage.sh check-backup`, hashes the
   protected backup and invokes `deploy_migrate.py protect` for ledger
   transitions. It runs the staged server with `--migrate-only` and
   `CHECKLIST_SERVER_CONFIG` pointing into the new slot. An optional
   `migration_prefix` argv array can enter the installation's private
   migration context. The exact ledger must hash to the qualified target
   and meet the signed schema floor.
4. Start a private instance of the candidate server against an isolated
   qualification store. Run the page probes below and stop that instance.
   Check the returned answers with the installed Mac reader, the installed
   web reader and the downloaded web reader. Any missing, unreadable,
   unjudged or incompatible result stops the switch. A failed qualification
   leaves the original services selected and the sequence floor unchanged.
5. One pointer rename selects all four executables, web files and slot.
   The adapter verifies each systemd MainPID's executable inode, HTTP
   readiness and the length and SHA-256 of every served web asset.
   A failure before the durable decision restores the prior selection,
   including its unmigrated store, and checks it before reopening.

### Private answer probes

Provision the systemd template `probe_unit` with `Type=exec`,
`ExecStart=ROOT/%i/checklist-server` and
`Environment=CHECKLIST_SERVER_CONFIG=ROOT/%i/slot/probe.toml`. Substitute
the absolute root. The adapter supplies the staged release directory name
as the instance. Use the local HTTP profile on a dedicated IPv4 loopback
port with a disposable, schema-matched fixture store and no production
egress, workers or live writes. Keep the probe account and data separate
from the serving installation. The updater needs procfs visibility of this
unit's executable and sockets. Each GET checks the accepted connection
against the candidate MainPID before sending anything. For authenticated
reads provision a short-lived fixture-only bearer through the updater
unit's systemd credential named `page-probe`. No redirect is followed.

The protected slot's `page-probes.json` is a nonempty array. Each row
supplies `suite`, `address` (the path and query after `/v1/`), `decoder`
and `scope` from a matching browser suite. Use synthetic IDs and cover
every suite in `apps/macos/Tests/Shared/page-names.json` and every installed
Mac read. The adapter collects fresh answers from the candidate. Only the
probe plan comes from the slot. Keep Fleet's Mac identity and cached
reader current under `state`. The adapter requires Fleet's `mac_app` and
`page_check` modules in `deploy`, its closed runner image, and the trusted
updater tree's `apps/web/testing/answers` and page names.

The closed runner runs Checklist's `read.js` with copies of the two explicit
web directories and the Mac reader. Each web reader must decode every
answer and the Mac must report positive coverage. The adapter verifies
each copy's inventory and matches its full manifest digest to the
corresponding package under `current/web-bundle` or the staged release.
It rechecks both packages before switching. A general Fleet preparation
status, a short release ID or a separate `web-intent` cannot satisfy this
gate.

The [isolated installation test](../deploy/updater/test_server_installed.py)
needs Linux x86-64, a C compiler and Node.js. It packages an ELF fixture
with a compiled edge pin, serves loopback answers and runs the real
Checklist answer reader with fixture decoders. It uses a local supervisor,
a disposable SQLite migration and substitutes for Fleet's private commands
and container. It never starts the production stack or touches production
data.

## Custom host gate contract

A host administrator supplies the protected `hook` command array. The
updater appends four arguments, `ACTION CANDIDATE PREVIOUS MANIFEST`.
On fixed-path installations PREVIOUS is the live root. MANIFEST is the
verified local channel file. The candidate holds the unpacked binaries
and, on servers, `web-bundle/asset-manifest.json` and its assets. Hooks must
leave signed contents unchanged. Use the transaction's unique candidate
name to identify the gate's own records. Never store credentials in a
release directory. Exit zero on success, 75 from `fence` for busy, any
other failure nonzero. Actions must be safe to retry after interruption.

| Action | Host responsibility |
| --- | --- |
| `preflight` | Check reviewed commit, host policy and installed baseline. On Linux prepare the exact admitted shim config and any mount handoff. For servers verify the staged release, inventory, prior rollback compatibility and protected upgrade prerequisites. No live change here. |
| `fence` | Atomically exclude new work and confirm all turns idle. On servers fence writers and close browser admission and active streams. Keep the fence until resume. A busy result must leave existing users alone. |
| `backup`, `migrate`, `answers` | Server only, in order. Verify the protected backup and restore rehearsal, qualify required migrations with the staged code on an owned copy and run the deployed page and answer compatibility checks for Mac and web. Preserve protected rollback records. |
| `schema` | Print only the six-digit verified migration of the qualified candidate database or, for a client, the actual paired server. The updater requires at least the signed minimum. |
| `stop`, `start` | Server only. Stop all old services while fenced. Start the coherent set from `current`, applying qualified database changes through the approved service procedure. Stop must tolerate partial startup. |
| `health`, `restored` | Check the selected or restored release under the fence. Verify server, both edges, gateway, web assets and identity, or verify authenticated client admission on the new sockets. |
| `rollback` | Undo any started qualification or protected upgrade, including compatible data restoration if needed. Never manually edit a live store. |
| `resume` | Release only this transaction's admission fence. Verify web reopening where approved. Be safe when the fence was never acquired. |

The custom server hook path first runs [the preparation suite](../deploy/nalgrove/check-preparation.py)
with `--require-web`, including [web closure](../deploy/nalgrove/check_web_preparation.py).
Those fixtures alone cannot qualify live storage. The live hooks above
are mandatory and specific to the installed service. Follow the
[protected upgrade procedure](../skills/checklist/references/deploy.md).
The separate web archive must match every embedded web byte. One atomic
pointer replacement selects server, gateway, transfer edge, integration
edge and web assets together. Keep all service paths under this pointer.

## Sessions, service managers and recovery

- [Linux and WSL2](../deploy/clients/linux/README.md) use systemd.
  On [Pennyford](../deploy/clients/pennyford/README.md) set `pennyford`
  to true. The former sender only prints retirement guidance.
- [macOS](../deploy/clients/macos/README.md) uses `darwin-universal`,
  launchd, the hardened CLI signature check and the account's managed Trash.
- [Windows](../deploy/clients/windows/README.md) uses `windows-amd64`,
  Task Scheduler, two NTFS executables and local managed Trash.

Use [session.py](../deploy/updater/session.py) for operator launches. It holds
a shared lease for the entire process. Before launch it reads the durable
installation state under that lease. Missing, malformed or pending state
blocks both programs, even after an updater crash releases the OS lock.
The updater requires exclusive access.
Pinned MCP shims must keep their verified native launch path. For these and
all launches outside the wrapper, integrate the host's own admission lock in
`fence` and `resume`. Socket snapshots alone cannot prevent a new turn from
starting. The updater also checks busy files, Unix connections or Windows
processes and the WSL2 Fleet usage signal. Linux and Mac check for fresh
socket identities, service readiness and CLI and relay startup. The relay
supports `--help` and the CLI supports `--version`.

Fixed-path updates use same-volume hard links to keep the original
executables as `.old` and atomic replacement per file under the exclusive
fence. A locked Windows executable defers the pair after restoration.
A failed switch restores the old pointer or binaries, restarts and verifies
the old service and leaves the sequence unchanged. The local journal
retains unfinished recovery for the next poll before any download. If
recovery fails keep the installation fenced, preserve the journal and
repair the failing gate. While still fenced, the updater saves its healthy
or restored decision as `resume_pending`. From that point a retry only
resumes admission and finalizes the journal. It never rolls back writes
accepted after reopening. Success atomically records the new floor before
retiring superseded files and staging to managed Trash. A retirement error
leaves a retry record. Never lower a floor for manual rollback. Ship a
reviewed fix with a higher sequence.

## Browser behavior and verification

[Workspace startup](../apps/web/workspace-boot.js) already calls
`watchRelease(release)` on the existing [CL-1026 notice](../apps/web/release-notice.js).
A visible idle tab asks the notice to check once a minute, on page show,
visibility return, online and the `checklist:sse-reconnect` event. These
calls use `look(false)`, which respects the notice's one-minute throttle.
A final page hide stops the watcher. A cached page keeps it for restoration.

The live notice compares the Wasm ETag with a HEAD request for
`/checklist_web_core_bg.wasm`. Once shown, it stops probing. The user
chooses Reload. If there is unsent text, the first click warns and
preserves the text. Only a second, explicit **Reload anyway** discards it.
The standalone manifest probe and alternate notice exports are separate
from this path. Desktop shells retain their native update route.

Run the following in disposable Fleet task scratch. Native Windows lock
tests run separately with `python -IB deploy/clients/windows/test_windows_native.py`
on Pennyford and retire their own NTFS fixture directories.

```sh
/shared/bin/fleet-task -- python3 -B -m unittest discover -s deploy/updater -v
/shared/bin/fleet-task -- python3 -B -m unittest discover -s deploy/clients/pennyford -p test_relay.py -v
/shared/bin/fleet-task -- node --test apps/web/release-reload.test.js apps/web/release-notice-browser.test.js
```
