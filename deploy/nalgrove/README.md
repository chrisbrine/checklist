# Checklist on Nalgrove

Fleet owns the stack in `stacks/checklist/`. This runbook covers deployment
and handoff. The prep installs only PostgreSQL and Garage when their Fleet
credential files are present. It puts a closed Caddy site in front of the
future API and registers paused monitors.

## Prepare and start infrastructure

From the Fleet checkout, copy only the Checklist stack. Fleet's normal
all-stack sync can overwrite unrelated files.

```sh
ssh Nalgrove sudo install -d -m 0755 /opt/fleet/stacks/checklist
rsync -rlc --chmod=Dgo+rx,Fgo+r --rsync-path='sudo rsync' \
  stacks/checklist/ Nalgrove:/opt/fleet/stacks/checklist/
(cd stacks/checklist && shasum -a 256 compose.yml garage.toml init.sh manage.sh \
  ingress.conf.example managed-lifecycle.json prep.caddy probe.sh \
  recovery-entrypoint.sh recovery-guard.c check-backup.py install-age.py \
  checklist-api-cert.path checklist-api-cert.service stage-api-tls.py test-api-tls.py \
  kuma.md kuma-monitors.cjs README.md) |
  ssh Nalgrove 'cd /opt/fleet/stacks/checklist && sha256sum -c'
ssh Nalgrove sudo chmod 0755 /opt/fleet/stacks/checklist/init.sh /opt/fleet/stacks/checklist/manage.sh
ssh Nalgrove sudo /opt/fleet/stacks/checklist/manage.sh prepare
ssh Nalgrove 'if ! sudo test -e /srv/appdata/checklist/ingress.conf; then
  sudo install -o root -g root -m 0644 /opt/fleet/stacks/checklist/ingress.conf.example /srv/appdata/checklist/ingress.conf
fi'
ssh Nalgrove sudo /opt/fleet/stacks/checklist/init.sh
ssh Nalgrove sudo /opt/fleet/stacks/checklist/manage.sh infra
ssh Nalgrove sudo /opt/fleet/stacks/checklist/manage.sh route
ssh Nalgrove sudo /opt/fleet/stacks/checklist/manage.sh monitors
ssh Nalgrove sudo /opt/fleet/stacks/checklist/manage.sh status
```

Fleet's `init.sh` creates `checklist/postgres-password` and
`checklist/garage-rpc` once in its runtime secrets directory. The RPC key is
32 random bytes encoded as hex. The containers consume read-only mounts and
publish no host ports. PostgreSQL uses SCRAM on TCP and peer authentication
over the local socket. The runtime profiles receive separate least-privilege
database roles and bucket-scoped credentials when they are deployed.

PostgreSQL 19.0 keeps its data in `/srv/appdata/checklist/postgres`, which
`manage.sh prepare` makes private to the pinned Alpine image's UID and GID 70.
Garage 2.6.0 keeps metadata and blobs in `/srv/appdata/checklist/garage`.
Both pins include the publisher's image index SHA-256. Verify each tag and
its `linux/amd64` manifest with `docker buildx imagetools inspect` before
updating a pin. The stack caps PostgreSQL at 2 GiB and Garage at 256 MiB.
The API and recovery each have a 256 MiB memory reservation and a 768 MiB cap.
Measure actual loaded RSS during qualification. Postgres uses 256 MiB shared
buffers, 4 MiB work memory, and 64 MiB maintenance work memory.

The Fleet helper checks the canonical `/mnt/pool/backups/checklist` path
against Btrfs UUID `1263c0b5-99be-4bd5-a837-2c438ab73cfa` on the Nalgrove HDD
pool (`/dev/md127`). Inside the container, the recovery guard checks the
opened directory's ownership, mode and Btrfs UUID and passes that same
directory to the worker as fd 3. The worker uses UID and GID 65531 and owns
the directory and its SSD scratch at mode 0700. The API uses UID and GID
65532 and separate mounts.

The two Homepage services and Beszel retain their pool disk metrics. Each
has an empty, read-only tmpfs over its view of the backup directory. Run the
Fleet check before qualifying a candidate.

```sh
ssh Nalgrove sudo /opt/fleet/stacks/checklist/manage.sh check-backup
```

Backups and the backup key must be no more exposed than the live data.
The check examines running namespaces of the local Docker daemon, including
parent binds. Privileged containers and containers with host PID or Docker
socket access are inside the host trust boundary because they can already
reach live data and the backup key. Only the Compose project and service
pairs in Fleet's `host-control.allow` may have host control or raw access
to the HDD pool. The check names each accepted service and inspects device
mappings and cgroup rules for access to `md127`, its disks and partitions,
and any device-mapper or loop devices layered on them. It refuses unmasked
backup views and files without a binary age X25519 header. The worker must
decrypt the backup and verify its digests to establish recoverability.

The initializer generates one X25519 identity at
`/srv/appdata/.secrets/checklist/backup-age-key` (mode 0600, in a 0700
directory). Compose mounts the identity read-only only in the recovery
worker at `/run/fleet-backup-age-key`. Read the public recipient from
`/srv/appdata/checklist/backup-age-recipient`. Keep the identity for as long
as any retained backup depends on it. Verify that Backrest's encrypted
nightly `appdata` snapshot includes the identity and can restore it.
Checklist recovery snapshots contain the PostgreSQL dump, exact object bytes
and manifest as encrypted files on the HDD pool. The default
`backup_keep_count` is 2. There is no WAL archive or off-box copy.

Apply Fleet's `managed-lifecycle.json` to the new managed bucket through
Garage's local admin RPC on Nalgrove. This replaces the bucket's lifecycle
configuration. Run the commands from a Bash shell after `manage.sh infra`.

```sh
(
  set -euo pipefail
  cd /opt/fleet/stacks/checklist
  garage_admin() { sudo timeout -k 2 8 docker exec -i checklist-garage-1 /garage json-api "$1" -; }
  managed_bucket() { printf '%s\n' '{"globalAlias":"checklist-managed"}' | garage_admin GetBucketInfo; }
  bucket_id=$(managed_bucket | jq -er .id)
  jq -c --arg id "$bucket_id" '{id:$id,body:{lifecycleRules:.Rules}}' managed-lifecycle.json |
    garage_admin UpdateBucket >/dev/null
  managed_bucket |
    jq -ce --slurpfile policy managed-lifecycle.json '.lifecycleRules | select(. == $policy[0].Rules)'
)
```

Only released objects under `trash/expire/` are eligible for this rule.
Garage stays on the data network with `RUST_LOG=off`, the Docker log driver
disabled and no admin trace sink. Portable export and quarantine use their
own bucket roles. Keep recovery images out of S3 client reach.

## Start after 3I

Build only the necessary Linux artifacts from the exact reviewed commit.
From the Checklist root run `server/scripts/build-linux.sh x86_64` with a
time limit. Stage the static `server/target/linux/x86_64/checklist-server`
read-only under a digest-addressed release directory and verify its SHA-256
on Nalgrove. The pinned Alpine PostgreSQL image supplies the matching
`pg_dump` for the recovery profile.

From Fleet, build the companion guard with an x86_64 Linux C toolchain and
Linux Btrfs headers. Stage it executable beside the server and record its
SHA-256 in the release receipt.

```sh
timeout -k 2 30 cc -std=c11 -O2 -static -Wall -Wextra -Werror \
  stacks/checklist/recovery-guard.c -o RELEASE_DIR/checklist-recovery-guard
```

The server candidate must implement `--private-backup-worker-btrfs-fd`.
That mode adopts fd 3 and uses only descriptor-relative backup I/O. It
publishes `ready\n` at `/run/checklist-recovery/ready` in the per-start tmpfs
after verifying database authority, acquiring the worker locks, initializing
recovery storage and checking the advisory-lock connection. The current
server source still needs those worker hooks before a release can qualify.
The candidate must also use the mounted age identity, write only binary age
X25519 files under fd 3, then decrypt and verify their digests before marking
the backup verified.

Create a new root-controlled settings slot under the Fleet runtime secrets
directory at `checklist/runtime/SETTINGS_SLOT/`. Place the settings in
`server/server.toml` and `recovery/recovery.toml`. Use the non-secret paths in
`runtime.env.example`. Keep credentials in separate files referenced from
the settings and use a private password file for the worker's
`checklist-backup` libpq service. Keep recovery credentials out of the API
settings. Retain the qualified release and slot together and give new settings
a new slot. Compose disables server startup migrations. Initialize or migrate
the intended target through the approved procedure before starting the runtime.

After verifying the release, its settings and its target, record the
qualification in the release directory at `verified-settings/SETTINGS_SLOT`.
Use one root-controlled line with six space-delimited fields
`api|objects SERVER_TOML_SHA256 RECOVERY_TOML_SHA256 EDGE_SHA256_OR_DASH LEDGER_SHA256 GUARD_SHA256`.
Use `-` for an API-only release. For an objects release, include the staged
`checklist-transfer-edge` binary digest and qualify the edge unit with the
same release and slot. The ledger digest comes from the exact candidate's
verified PostgreSQL database. On that target, hash this query's unaligned,
tuples-only `psql -XAtqw -v ON_ERROR_STOP=1` output with SHA-256. Use a
pipeline with `set -o pipefail`.

```sql
SELECT version::text || ':' || encode(checksum,'hex') || ':' || success::text
FROM public._sqlx_migrations ORDER BY version;
```

Keep ingress closed during runtime startup. Use the Fleet helper for every
runtime start, including after a host reboot. Install the rendered Fleet firewall
first. Its direct API gate starts closed and closes on each firewall reload.

```sh
ssh Nalgrove sudo /opt/fleet/stacks/checklist/manage.sh start RELEASE_SHA256 SETTINGS_SLOT
```

The helper verifies the release, settings and guard digests. It stages the
verified Fleet leaf before starting the published API container. After API
readiness it rechecks backup confidentiality, starts recovery and waits for
the worker's readiness signal. The mount check is a point-in-time gate at
startup.
If recovery exits or misses the startup deadline, the helper stops both
runtime profiles and reports failure. Docker does not restart recovery
automatically. Use the helper in place of direct
Compose create, up, start or restart for the runtime profiles.

The helper attaches Kuma to the monitoring bridge. Provision the three
Kuma push files and resume the monitors as described in Fleet's `kuma.md`.
Readiness stays on operator loopback.

The API origin is `https://checklist.nalgrove.home.arpa:8443`. Set
`authority = "checklist.nalgrove.home.arpa:8443"` in the verified
`server/server.toml`. Keep the TLS listener on `0.0.0.0:8443` and point
both TLS PEM settings to `/run/fleet/client-tls.pem`. Provision
`server/client-ca.pem` with the trusted Fleet public CA used by Caddy.
The root-owned certificate helper checks the name, validity, CA chain and
key, then atomically replaces the matched PEM bundle with mode `0600` for
UID `65532`. The API settings directory is mounted read-only. The root
systemd path unit invokes `manage.sh reload-cert` on Caddy leaf changes.
It signals the running API after staging and checks the served fingerprint
on container loopback. Run the activation steps in the Fleet stack README.

Docker publishes the existing LAN address on TCP 8443 to container TCP
8443. The firewall admits the LAN, the approved tailnet subnet path and
`fl-r-*` agent bridges through kernel DNAT. Run `manage.sh api-open` at
the approved qualification step. Run `manage.sh api-close` to fence both
directions of the direct route. Shared Caddy continues to serve maintenance
on 443 for the Checklist names.

Both render profiles use the same closed site and need only Fleet's
`prep.caddy`.

```sh
python3 deploy/nalgrove/render-api-site.py --profile application /path/to/Fleet/stacks/checklist/prep.caddy
python3 deploy/nalgrove/render-api-site.py --profile recovery /path/to/Fleet/stacks/checklist/prep.caddy
```

Both full Caddyfiles discard site access logs and exclude access, reverse-proxy,
HTTP error and handler trace namespaces from the default runtime sink at every
level. The HTTP error logger can hold the original request, and the reverse-proxy
logger can hold the forwarded headers and URI. For a Fleet import, add the line
from `python3 deploy/nalgrove/render-api-site.py --log-exclude` to `log default`
in Fleet's global options and to every other persistent runtime sink. Check
that no more specific include re-enables these namespaces. These exclusions
also affect the other sites in that Caddy process. Qualify the merged config
as part of the 8A qualification. Fleet's `manage.sh route` installs the same
maintenance site from its stack and validates the shared configuration before
reload.

The object origin needs a dedicated IP:443, a compatible Caddy build with
`checklist_transfer_guard`, the dedicated Unix socket and Rust edge. The
shared profiles serve no object GET or PUT. The dedicated edge owns TLS and
enforces the 15 min transfer deadline, the 64 KiB two-hop pending-output cap
and authority checks before each write.
The ordinary DNS wildcard points to Fleet Caddy today. Qualify the dedicated
listener, certificate, firewall and database authority before enabling
`transfer_origin`. Use `checklist-object-listener.service` for the dedicated
listener and `checklist-transfer-edge@RELEASE_SHA256_SETTINGS_SLOT.service`
for the exact release and edge settings. If the private hook or operator
channel has a separate ingress process, run it under
`checklist-private-ingress.service`. Keep that ingress separate from the
client origin. The prep deployment's shared Caddy binds TCP and UDP 443 on
all host addresses. Qualify the dedicated address and shared-route binding
before enabling dedicated ingress.

Keep `/srv/appdata/checklist/ingress.conf` current. It is the root-owned
inventory for the running deployment, including during rollback to a
candidate with different topology. Set `shared enabled` for the Fleet site.
For each enabled listener, replace `disabled` with its actual host IPv4
address and port, for example `objects 192.0.2.10 443` and
`private-hooks 127.0.0.1 9443`. Keep the IPv4 addresses assigned when the
units stop. Rollback checks for listening sockets and requires a refused
TCP connection at each configured address. Update the inventory before
opening an ingress. Record it as disabled after proving it closed. Qualify
the rollback against the actual listeners. Each unit must own its process group
(`KillMode=control-group`) and start only through explicit operator action.

Run the 8A deployed gate from `server/` on the exact candidate once its test
exists. Capture the live mount and private ingress negative checks, allowed
and refused operations, per-send revocation at both hops, and counts of
signature markers in all configured logs and trace sinks.

```sh
cargo test --locked -p checklist-difftest --test deployed_edge
```

## Back up, stop, and roll back

From an enrolled owner request, issue `POST /v1/commands/backup_create`
using the normal Checklist signing and command admission. Wait for the
returned operation and verify the scoped backup receipt via
`GET /v1/backups/{backup_id}`. The worker owns capture and readback
verification. The operator restore procedure uses the sealed manifest
and the verified 7Ab importer in an isolated destination.

For manual recovery, use a root shell on the recovery host or in the
isolated restore environment. If needed, recover the matching identity
from the encrypted Backrest snapshot and give it mode 0600 in a 0700
directory. Use a private directory on the isolated restore filesystem
for plaintext. Set `encrypted` to the encrypted artifact and choose a new
output filename in that directory.

```sh
umask 077
set -C
identity=/srv/appdata/.secrets/checklist/backup-age-key
age=/srv/appdata/checklist/tools/age-v1.3.2/age
encrypted=/mnt/pool/backups/checklist/BACKUP_ID/ENCRYPTED_ARTIFACT
output=/path/to/private-restore-directory/DECRYPTED_ARTIFACT
"$age" -d -i "$identity" "$encrypted" >"$output"
```

Use the stock `age -d -i` command from the isolated host if the Fleet tool is
unavailable there. Decrypt the manifest and each required artifact. Continue
only after each decrypt succeeds and the isolated verifier confirms digests,
counts and target identity. Keep plaintext out of the HDD backup tree. Move
private restore scratch to the Trash according to the host recovery procedure
after preserving the verification receipt.

For a compatible rollback, pass the previous verified release and settings
slot that use this Fleet stack's PostgreSQL and Garage. Run one command from
the operator shell.

```sh
ssh Nalgrove sudo /opt/fleet/stacks/checklist/manage.sh rollback compatible RELEASE_SHA256 SETTINGS_SLOT
```

The script reads ingress from the current deployment inventory and closes the
direct API firewall gate in both directions. It stops
each configured dedicated listener and requires closure at its own
address. If shared ingress is enabled, it installs the maintenance site and
checks both shared hosts over HTTP and HTTPS at the shared address.
Missing inventory, an enabled unit that is missing, or an unproved closure
stops rollback before fencing storage.
It stops PostgreSQL and Garage to fence durable work, then stops and verifies
the old API, recovery worker and transfer edge. It compares the live
PostgreSQL migration ledger with the approved previous candidate before
starting that runtime. The previous API and recovery worker must both pass
startup readiness. An objects release also starts its verified
transfer edge behind closed ingress. If any step fails, inspect the reported
step before retrying. The script leaves every route closed after a successful
replacement.

For an incompatible or unknown schema, stop behind maintenance and keep
the existing data and Fleet credentials intact.

```sh
ssh Nalgrove sudo /opt/fleet/stacks/checklist/manage.sh rollback isolate
```

Restore the sealed backup into an isolated database and object target.
Verify the hashes, counts and target identity using the approved importer and
verifier. Qualify the previous release and its isolated settings against that
target before promotion. Keep the old stack fenced during this procedure.
For either branch, verify the runtime, enabled ingress and recovery checks
against the selected target before reopening client, object or private ingress.
Pause this stack's Kuma monitors when both runtime profiles stay stopped.
Move retired deployment files to the Trash after preserving verified recovery
evidence.

Run the offline preparation checks from the Checklist checkout. They cover
both configured listeners open and closed, a missing enabled unit, rollback
ordering, startup failures, the mount change fixture, schema comparison,
a repeat Caddy install, the backup manifest file check and the refusal of
unsafe backup files. The guard fixture
requires a C compiler and writes a scratch folder inside this runbook's
directory. Move the printed scratch folder to the Trash after the check.

```sh
python3 -B deploy/nalgrove/check-preparation.py /path/to/Fleet/stacks/checklist
```
