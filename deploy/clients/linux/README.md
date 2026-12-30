# Linux Checklist client release

Build the `checklist` CLI for Fleet's `linux/amd64` agents after both native
provider changes are present in the reviewed source. The output contains one
stripped, statically linked CLI and two receipts. The builder pins the Dockerfile
frontend and the official Rust 1.96 Alpine amd64 image by digest. It verifies
each additional Alpine package archive against `apk-amd64.sha256` before an
offline installation. The release receipt binds both that lock and the captured
Cargo lockfile. The Alpine 3.24 main and community mirrors supplied the locked
archives on 5 December 2026. A changed or unavailable archive fails the build.
It retains a separate, locked CLI workspace on the builder. The content sync
preserves timestamps for unchanged files and retains Cargo's target directory.
Manifest and lockfile changes reuse this cache. Keep the same builder and
cache IDs between CLI releases.

From the repository root, use a new context archive and a new output directory.
The capture records current contents of tracked and new nonignored Cargo source
files in `server/` and the build recipe from the same selected root. Finish
edits before capturing. The SHA-256 records the exact input archive. Keep that
archive with the receipts.

```sh
set -eu
client=deploy/clients/linux
context_sha=$(python3 "$client/release.py" capture . /var/tmp/checklist-cli-context.tar)
timeout -k 10 1200 docker buildx build --platform linux/amd64 --target release \
  --build-arg "CONTEXT_SHA256=$context_sha" \
  --output type=local,dest=/var/tmp/checklist-cli-release - </var/tmp/checklist-cli-context.tar
```

On Nalgrove, use a native builder. Export with `--output type=tar,dest=-`
if running over SSH. Record the reviewed CLI digest in launcher config before
delivery. Verify the staged bytes against that independent pin using
`release.py verify RELEASE CONTEXT --binary-sha256 SHA256`. Verification inspects
the staged ELF headers for architecture, an executable entry point and dynamic
dependencies without invoking the CLI.

Install the verified executable under
`/opt/fleet/releases/checklist/linux-amd64/<cli_sha>/checklist` or the authorized
qualification release directory. Set the executable to mode `0555` and the
owner and group to `root`. Keep its canonical parent directories root-owned
and writable only by root. The digest directory is outside Fleet's stack sync.
Keep installed digest directories intact. A new candidate uses a new directory.

Bind that exact executable to `/opt/checklist/bin/checklist` read-only in the
new launcher service. Use a file bind with `create_host_path: false`. Verify
ownership, execute access, the kernel's read-only bind flag and the pin inside
the exact installed Fleet image without starting a provider or the shim.

```sh
sh deploy/clients/linux/check-fleet-mount.sh "$fleet_image_id" "$cli_file" "$cli_sha" "$provider_uid"
```

The mount check uses its own disposable, networkless Compose project with a
container labeled `org.checklist.test=1`. It disables the image health check,
refuses inherited volumes and runs `down -v --remove-orphans` on exit. Retain
the Fleet image's full image ID, provider UID, context digest and CLI digest with
the check result. A CLI build and mount check establish delivery. Enrollment
and native operations are separate launcher checks.

## Signed pull updates for enrolled container hosts

Follow the [channel guide](../../../docs/auto-update.md). Use
`linux-amd64-musl` on Nalgrove and Pennyford WSL2. Keep the systemd service,
its exact shim configuration, and launches on the same managed `current`
pointer. Do not change the inode behind the pinned read-only file mounts
described above. Qualify new mounts and shim paths in the host gate before
switching. The WSL2 adapter prepares a matching broker configuration and
preserves its previous admitted shim.

Install [the service](checklist-update@.service) and [timer](checklist-update@.timer)
as root-owned files in the system unit directory. Use a protected
`/etc/checklist-updater/relay.json` and the reviewed tree under
`/usr/local/lib/checklist`. Run `systemctl daemon-reload`. After separate
approval, start a single check with `systemctl start checklist-update@relay.service`
and inspect its journal. To schedule checks enable and start
`checklist-update@relay.timer`. Disable and stop the timer to pause.
The `server` instance uses its own config, root, gates and authorization.
