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
reports `updated`, `unchanged` or `deferred` as JSON. Deferred hosts retry
on the next tick. A nonzero exit needs investigation. Check the local
gate logs without exposing credentials. Keep one persistent state per
installation across provider, channel, tool and config changes.

## Host gate contract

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

The server adapter first runs [the preparation suite](../deploy/nalgrove/check-preparation.py)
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
a shared lease for the entire process. The updater requires exclusive access.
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
repair the failing gate. Success atomically records the new floor before
retiring superseded files and staging to managed Trash. A retirement error
leaves a retry record. Never lower a floor for manual rollback. Ship a
reviewed fix with a higher sequence.

## Browser wiring and verification

After the concurrent workspace changes land, insert this line immediately
after the existing `release = new ReleaseNotice(...)` in
[workspace-boot.js](../apps/web/workspace-boot.js), before callbacks capture it.

```js
release = (await import("./release-reload.js")).watchRelease(release);
```

The watcher checks every minute when visible, on visibility or connectivity
return and at stream reconnect. It reads the manifest build digest, ETag or
SHA-256. An edge that keeps the manifest private uses deployed JS, Wasm and
CSS ETags. A notice offers reload only on a clean click. Unsent forms,
hidden drafts, file selections, ongoing writes and composition block reload.
A rollback removes the notice. Desktop shells keep their native update route.

Run the following in disposable Fleet task scratch. Native Windows lock
tests run separately with `python -IB deploy/clients/windows/test_windows_native.py`
on Pennyford and retire their own NTFS fixture directories.

```sh
/shared/bin/fleet-task -- python3 -B -m unittest discover -s deploy/updater -v
/shared/bin/fleet-task -- python3 -B -m unittest discover -s deploy/clients/pennyford -p test_relay.py -v
/shared/bin/fleet-task -- node --test apps/web/release-reload.test.js
```
