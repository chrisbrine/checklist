# Local server development

Install Rust through rustup. The workspace pins Rust 1.96.0 with rustfmt and
Clippy. Install Python 3.8 or later for the affected-crate script and a C
toolchain, CMake and Perl for the native dependencies. Run Cargo from `server/`
so rustup uses the pin and Cargo reuses `server/target/`.

```sh
cd server
./scripts/affected.sh                         # print the Clippy and test plan
./scripts/affected.sh --mode build --run      # build affected packages and compile edited gates
./scripts/check.sh                            # format check, then affected Clippy and tests
./scripts/check.sh --base origin/main         # compare with a different Git commit
./scripts/check.sh --all                      # full workspace check
cargo test --locked -p checklist-difftest --test server_base
```

The default base is `HEAD`. The selector reads staged and working-tree changes
relative to that commit, plus untracked files that Git includes. It uses Cargo
metadata to follow workspace dependencies in reverse. Changes to `Cargo.toml`,
`Cargo.lock`, `rust-toolchain.toml`, or `.cargo/config.toml` at the workspace
root select the whole workspace. Documentation-only changes run the format
check. Use `--mode test --run` to run just the affected tests.

The selector groups a differential test file and the inputs under its named
test directory, including Markdown fixtures, into one `--test` target.
Shared differential code and fixtures select every differential gate for
testing. Build mode compiles edited gates with `cargo test --no-run` and builds
the affected production packages or an edited harness library. Edits to the
Linux transfer-edge qualification source also compile the edge library test
binary. The shared qualification module keeps its production and wrapper
builds. Production source edits select their dependent gates in check and test
modes. When you add a gate from [the work breakdown](work-breakdown.md), or let one
use another crate, add the owning crates in `scripts/affected_store.py` (combined
passes: `scripts/affected_store_passes.py`), or source paths in `scripts/affected.py`.
A change of a differential source or a crate manifest runs `test_affected_store.py`,
which names a gate without an owner and a crate that a gate uses and the planner
does not know. Until then, a change to a workspace dependency of the differential
harness selects a gate without a mapping.

Local builds use Cargo's default dev profile, which includes incremental
compilation, and the system linker on macOS. The Linux container builder uses
lld. Cargo's stable resolver can produce different transitive feature sets for
different package selections. See the
[Cargo resolver reference](https://doc.rust-lang.org/stable/cargo/reference/resolver.html).
The server executable is `target/debug/checklist-server`.

On Nalgrove, `affected.sh --run` uses the current Fleet task or starts one.
Run direct Cargo tests under `/shared/bin/fleet-task --` too. Test fixtures use
the task's private temporary directory. Fleet moves that directory to managed
Trash on exit, including test failures and handled signals. Its host sweep
handles abandoned tasks and cold incremental sessions.

Before an affected run in the shared checkout, Checklist checks for more than
40 GB of recognized debug test executables. It keeps the two newest builds
of each test configuration and any used or changed in the past 72 hours.
These protections can keep the total above 40 GB.

Workspace libraries are checked separately on every run, even below that
threshold. A matching pair of newer Cargo builds is necessary but insufficient.
A Rust input listed by all three units must have changed after the old build
and before both newer compilations. Check each successor's file signatures
and output dates against its invocation and fingerprint. Every emitted target
must have exactly one depfile rule with the same inputs. Recheck workspace
and crate manifest identities before moving files. Compiler, flags, features, target, profile,
dependency identities and configuration must match. Checks (metadata only)
are separate from builds (metadata and archive). Keep both newest versions,
hard-linked outputs, third-party crates, unknown layouts, and library units
whose outputs, depfile or fingerprint files were read or changed within 72 hours. A migration that resets inode timestamps restarts
this idle period. Preview eligible builds with `python3 -B scripts/retire_test_builds.py` from `server/`. With `--apply`
the script takes the Cargo locks, checks for users and moves verified test
executables or workspace libraries with depfiles and fingerprints to
`/workspaces/.trash/`. A busy profile stays in place. It leaves custom targets,
incremental caches, releases and unknown outputs alone. It moves fingerprints
first so Cargo rebuilds a unit if the move is interrupted. The sweep pins
regular outputs, including fingerprint files, with write leases. It checks
their identities and directory contents before and after each move. An
interrupted sweep reports a pending plan in the profile on each run.
Compare its recorded paths and inode stamps with the corresponding
Trash directory before reconciling any remaining files. Never overwrite a
rebuilt unit. Completed plans live in the Trash directory as `plan.jsonl`.

## Workspace storage migrations

Deploy server support for the new storage IDs before enabling a new broker.
Inventory active scopes and frozen batches before moving any volume. When
a whole volume changes identity but retains its physical paths, install
`/etc/checklist-container-host/storage-alias.json` before the first new
claim on every broker serving that volume. Use a root-owned regular file
with mode 0600, one link and a root-owned directory with no group or other
write access. The JSON object has two strings. Set `observed` to the exact
new descriptor-derived storage ID and `reserved` to the previous namespace.
Verify the new ID independently and check that no competing reservations
or frozen scopes already use it. Keep the old volume offline.

The broker pins one optional rule at first use. Invalid rules stop file
proofs. The rule applies to all aliases of that volume and does not translate
paths. Restart the broker through the deployment procedure for changes.
Keep the mapping until every live scope and outstanding frozen batch in the
old namespace is resolved. Coordinate all brokers together. If paths change
or both namespaces already have users, resolve those scopes before switching.

## Service gates

`identity`, `owner_slice`, `store_admission`, and `s3_backend` use
`CHECKLIST_TEST_DATABASE_URL` for disposable PostgreSQL 19. Use
`postgresql://postgres@127.0.0.1:<port>/checklist_2b?sslmode=disable`.
`store_admission` creates an empty `checklist_2b` database from the server's
`postgres` database when it is missing, then creates one disposable database
per case.
`s3_backend` also uses `CHECKLIST_TEST_S3_ADDR` for the Garage 2.6.0 loopback
address in `127.0.0.1:<port>` form. A gate with a missing service variable
prints `<gate> skipped: <variable> unset` and exits successfully before running
its cases. The harness keeps the older environment names internal to the
underlying Rust suites.

From `server/`, with SSH access as the Docker-enabled user on `Nalgrove`:

```sh
./scripts/service-gates.sh                    # service gates selected by affected.sh
./scripts/service-gates.sh --base origin/main # compare with a different Git commit
./scripts/service-gates.sh --all              # every registered service gate
```

The runner syncs the current Git working-tree server inputs to
`/srv/scratch/checklist-gates/` and runs the Linux gate binaries there. The
fixtures listen on loopback. PostgreSQL starts for every selected service run.
Garage and the transfer-edge binary are added when `s3_backend` is selected.
The runner provisions their synthetic fixtures, supplies the Linux runner's
`CHECKLIST_TEST_S3_EDGE_BIN` and `CHECKLIST_TEST_S3_SCRATCH_DIR`, and verifies
removal of its containers on exit, including failure and Ctrl-C. The remote
Cargo target and downloaded dependencies stay warm between runs. Local
`check.sh` prints the command to run skipped service gates.

Docker can need half a minute to remove a container on a busy computer. The cleanup waits up to
60 seconds for the containers and 60 for the network, and goes on as soon as they are gone. Each
group says how its tests and its cleanup ended, and the summary repeats it. A failed test keeps its
exit code. A cleanup that is not confirmed never ends with 0, and names each container, network and
folder that it left. The next gate run finishes it: `runs/<run>/worker.lock` stays, and nobody holds
it any more once the worker and its children are gone.

Repeated gate runs reuse passed quality-audit receipts (`server/scripts/service_gates_audit.py`)
on both the caller side (`server/target/checklist-quality-receipts/`) and the Nalgrove
gate root (`/srv/scratch/checklist-gates/audit-receipts/`, shared across slots 1–4).
Each receipt is keyed fail-closed by the SHA-256 digests of every audited file,
`server/` sources, the quality checker and scripts, the Rust/Clippy toolchain and
container image ID, and the exact audit flags and environment. A 1-byte change in any
input forces a full audit, and failed or interrupted audits never write a receipt.
Gate and `--linux-audit` containers run a content-addressed local image built from
`server/scripts/service-gates-rust.Dockerfile` with `clippy` and `rustfmt` preinstalled
and rustup network endpoints disabled so no container downloads Rust components at
runtime. Pre-commit, the Stop hook, `server/scripts/check.sh`, and
`./scripts/service-gates.sh --linux-audit` always run full audits with receipt reuse
disabled.

To add a service gate, register it in `affected.py` or an `affected_*.py` module and
give it a label in `configure_gates` of `service-gates-remote.sh`.
`test_affected_service_gates.py` fails until both lists match. The launcher refuses a
gate that the runner does not know before it checks, uploads or builds anything.

### Running `incremental_backups` and `move_verify` from an agent session

Agent sessions on Nalgrove run tests as `studio` (which has no Docker access), so
`./scripts/service-gates.sh` cannot launch containers directly. Outside the full
service-gate layout:

- `incremental_backups` skips only when a required gate environment variable
  (`CHECKLIST_TEST_DATABASE_URL`, `CHECKLIST_TEST_S3_ADDR`,
  `CHECKLIST_TEST_S3_SCRATCH_DIR`, or `CHECKLIST_4B_PG_TOOLS`) is unset,
  emitting `incremental_backups::<case> skipped: <reason>` on stderr (visible
  even without `--nocapture`). Inside `service-gates-remote.sh`
  (`CHECKLIST_GATE_RUN_DIR` set), any missing prerequisite fails instead of
  skipping; setting `CHECKLIST_4B_PG_TOOLS` without the required PostgreSQL 19
  utilities (`pg_dump`, `pg_restore` for `b4`; `psql` for `b5`;
  `pg_basebackup`, `pg_ctl`, and `postgres` for `b3`) also fails loudly rather
  than skipping. When `PGDATA` is not directly visible to the test process, `b3`
  falls back to copying WAL segments over SQL (`pg_ls_waldir()` +
  `pg_read_binary_file()`). Note that `b3` asserts WAL capture finishes within
  5 s, which can be sensitive to heavy concurrent host disk I/O.
- `move_verify` runs its 6 non-destination cases everywhere and skips its 11
  destination cases with an explicit stderr reason (visible even without
  `--nocapture`) unless all gate variables (`CHECKLIST_TEST_DATABASE_URL`,
  `CHECKLIST_TEST_S3_ADDR`, `CHECKLIST_TEST_S3_SCRATCH_DIR`,
  `CHECKLIST_5B_SHIM`, `CHECKLIST_7AB_S3_ACCESS`, `CHECKLIST_7AB_S3_SECRET`,
  `CHECKLIST_MOVE_FIXTURE_GARAGE_ADMIN`,
  `CHECKLIST_MOVE_FIXTURE_GARAGE_ADMIN_TOKEN_FILE`) and `python3` `boto3` are
  available. Inside `service-gates-remote.sh` (`CHECKLIST_GATE_RUN_DIR` set),
  missing prerequisites fail instead of skipping.

To reproduce the full service-gate layout on Nalgrove from an agent session
(using disposable containers as root, matching `server/scripts/service-gates-remote.sh`):

For ad hoc PostgreSQL on Nalgrove, run the test command inside the
lifetime of one fixture. For example, from the host checkout's `server/` directory

```bash
./scripts/disposable_pg.sh -- bash -ec '
  docker exec "$CHECKLIST_PG_CONTAINER" psql -U postgres -d checklist_2b -c "SELECT 1"
'
```

The runner creates a fresh private HDD directory and starts PG 19 with no
published ports. Set `CHECKLIST_PG_NETWORK` to your disposable network when
sharing the namespace with a runner. Use `--durable` before `--` for the
durability guards below. Keep all fixture consumers in the command's
private process group. Do not daemonize or start a detached consumer.
On exit, failure, HUP, INT or TERM the runner stops this group before removing
its container with volumes. It checks for survivors before sending the run
directory to Fleet Trash. Uncertain Docker registration or a still-running
consumer blocks retirement and reports the resources to inspect.
A cleanup error fails the run and prints the run label and directory.
After an untrappable kill, match the exact `org.checklist.test.pg-run`
label, container name and HDD bind to the recorded run. Verify the owner
and consumers have stopped before recovering the leftover by ID. Never sweep
by the shared test label alone.

For custom gates, get each container's caps from the helper (CL-775).
Check the command status before passing its output to Docker.

```bash
caps_text=$(python3 -B scripts/disposable_caps.py flags --role pg) || exit 1
mapfile -t caps <<< "$caps_text"
```

Use `docker run "${caps[@]}" ...`. The PG role includes `--rm`, test labels
and one bounded tmpfs at the image's declared volume `/var/lib/postgresql`.
Changing `PGDATA` or mounting only a child directory can otherwise create an
anonymous Docker volume. Bind data at `/fixture-pg` as below. On Nalgrove
the PG role sets 4 GiB memory, 4,296,015,872 bytes combined memory and swap,
a 256 MiB tmpfs, 48 MiB/s on md0 and 96 MiB/s on md127. The 1 MiB swap
allowance keeps systemd from resetting the limit to unlimited on reload.
Use `--role garage` (512 MiB, tmpfs 448 MiB) and `--role runner`
(6 GiB, tmpfs 4 GiB) for the other two, and pass
each `--tmpfs` through the helper instead of straight to Docker.
`disposable_caps.py describe --role <role>` prints the caps for your notes and
`disposable_caps.py readback --pid <container PID>` reads the applied cgroup
`io.max`, `memory.max` and `memory.swap.max`; record them next to every timing.
Run fixture loads over about 1 GB, rehearsals and multi-GB copies through
`server/scripts/heavy-job -- <command>` ([rule](../agents/project-rules-cleanup.md#build-and-check-efficiency-owner-direction-29-november-2026)).

Bulk test data goes on the HDD, not the SSD array or a large tmpfs (owner
direction, 19 December 2026; tmpfs spills into the swap files on `md0`).
`disposable_caps.py bulk-dir <run>` creates and prints
`/mnt/pool/scratch/checklist-tests/<run>` (btrfs, copy-on-write off; its Trash
is `/mnt/pool/scratch/.trash`, so retire it with `sudo fleet-trash`). Put the
PostgreSQL data directory and any multi-GB fixture files there; the caps
include a write cap on the HDD array (`/dev/md127`) too. Start disposable
PostgreSQL with the arguments from `disposable_caps.py pg-args`
(`-c fsync=off -c synchronous_commit=off -c full_page_writes=off`) unless the
run reaches a production PostgreSQL durability guard, which refuses such a
server: protected upgrade (`backup_records`), the move importer (`move_import`,
`move_verify`, `scenarios`), and `move_verify`'s PostgreSQL readiness check
(`move_verify`, `scenarios`). The cutover owner grant is tested in
`checklist-server` unit tests rather than in `service-gates-remote.sh`. The
gate runner keeps this list in `service-gates-remote.sh` (`has_durable_pg`).

Keep the WAL off the capped HDD for `browser_reader` and `browser_owner_writes`
(CL-812). All databases in a server share one WAL, so a queued WAL write stalls
every test past the store's 1,500 ms lock timeout (`55P03`) or 5 s statement
timeout (`57014`). Add `-e POSTGRES_INITDB_WALDIR=/var/lib/postgresql/wal`,
`-c max_wal_size=96MB` and `-c min_wal_size=32MB` in step 2: the WAL then stays in
the `pg` role's 256 MB tmpfs and the data directory stays on the HDD. A full tmpfs
stops the server, so do not use this for bulk loads. Recreating the container
loses the WAL, so start again with an empty data directory.

1. Create a disposable scratch directory under `/srv/scratch/studio/<run>` (`<work>`)
   for small files and inspect existing Docker bridges (`docker network ls` and
   `docker network inspect`) so you pick an unused `/29` subnet outside gate
   slots 1–4 (`198.19.255.0/29`–`198.19.255.24/29`) and other active agent runs
   (for example `--subnet 198.19.254.192/29` if free).
2. Create `<bulk>/pgdata` (mode `0755`, `<bulk>` from `bulk-dir`) and start disposable
   `postgres:19.0-alpine` on that network with the `pg` caps (which bound
   `--tmpfs /var/lib/postgresql`), `-v <bulk>/pgdata:/fixture-pg`, `-e PGDATA=/fixture-pg/data`,
   `-e POSTGRES_HOST_AUTH_METHOD=trust`, `-e POSTGRES_DB=checklist_2b`, and
   `-c listen_addresses=127.0.0.1 -p <pg_port>` plus the `pg-args` when allowed. Wait for `pg_isready` on
   `127.0.0.1:<pg_port>`.
3. Write `<work>/garage-admin-token` (`checklist-service-gates-fixture`,
   explicitly `chmod 0600` and owned by the test UID, e.g. `1002:1002`) and
   `<work>/garage.toml` with `metadata_dir = "/var/lib/garage/meta"`,
   `data_dir = "/var/lib/garage/data"`, `db_engine = "sqlite"`,
   `replication_factor = 1`, `rpc_bind_addr` / `rpc_public_addr` on
   `127.0.0.1:<rpc_port>`, `[s3_api]` (`s3_region = "us-east-1"`) on
   `127.0.0.1:<s3_port>`, and `[admin]` on `127.0.0.1:<admin_port>` with
   `admin_token_file = "/run/checklist-gate-garage-admin"`. Start
   `dxflrs/garage:v2.6.0` with `--network container:<pg-container>`,
   `GARAGE_RPC_SECRET=$(printf '%064x' 1)`, `-e RUST_LOG=off`,
   `--tmpfs /var/lib/garage`, `-v <work>/garage.toml:/etc/garage.toml:ro`, and
   `--mount type=bind,src=<work>/garage-admin-token,dst=/run/checklist-gate-garage-admin,readonly`.
   Assign a single-node layout (`layout assign -z test -c 1G` +
   `layout apply --version 1`), import the public qualification key and secret
   (`KEY` and `SECRET` from
   `server/crates/checklist-transfer-edge/src/transfer_edge/qualification/mod.rs`),
   and create/allow `checklist-exports` and `checklist-managed`.
4. For `incremental_backups`, extract the PostgreSQL 19 tools by running the
   `if $has_pg_tools; then ... fi` block directly from
   `server/scripts/service-gates-remote.sh` (from `\nif $has_pg_tools; then\n`
   up to `\nif $has_client; then\n`) with `work=<work>`, `pg=<pg-container>`,
   `has_pg_tools=true`, `has_s5=false`, `has_pg_cluster_tools=true`,
   `cargo_mounts=()`, and `cargo_env=()`. This extracts `pg_dump`, `pg_restore`,
   `psql`, `pg_basebackup`, `pg_ctl`, `postgres`, the musl loader/libraries, and
   `usr/local/{share,lib}/postgresql` into `<work>/pg19`, and wraps
   `usr/local/bin/postgres` (`postgres.real`) so `pg_ctl` invokes it via
   `ld-musl`. Because root extraction writes `chmod 700` wrapper scripts under
   `<work>/pg19/{bin,usr/local/bin}`, run `chown -R 1002:1002 <work>/pg19` (the
   test UID) before starting the runner, or `b3` fails with permission denied.
5. Build in the warm tree (`cargo test --locked -p checklist-difftest --test
   incremental_backups --test move_verify --no-run` and `cargo build --locked
   -p checklist-cli --bin checklist`), then run both prebuilt binaries inside an
   ephemeral `--rm` container (`fleet/agent:latest`, `--network
   container:<pg-container>`) with these mounts:
   - `--tmpfs /gate-run:exec,mode=1777`
   - `-v /srv/ai/workspaces/checklist:/workspaces/checklist:ro`
   - `-v <work>/pg19:/pg19:ro`
   - `--mount type=bind,src=<work>/garage-admin-token,dst=/run/checklist-gate-garage-admin,readonly`

   Inside the runner, install `python3-boto3` (for `move_verify`), create
   `/gate-run/home` owned by `1002:1002`, `cd /gate-run`, and execute the
   prebuilt test binaries with `--test-threads=1` under
   `setpriv --reuid 1002 --regid 1002 --clear-groups -- env -i` with `PATH`,
   `HOME=/gate-run/home`, `LANG=C.UTF-8`, and these gate variables:
   - `CHECKLIST_GATE_RUN_DIR=/gate-run`
   - `CHECKLIST_TEST_DATABASE_URL=postgresql://postgres@127.0.0.1:<pg_port>/checklist_2b?sslmode=disable`
   - `CHECKLIST_TEST_S3_ADDR=127.0.0.1:<s3_port>`
   - `CHECKLIST_TEST_S3_SCRATCH_DIR=/gate-run`
   - `CHECKLIST_4B_PG_TOOLS=/pg19/bin`
   - `CHECKLIST_5B_SHIM=/workspaces/checklist/server/target/debug/checklist`
   - `CHECKLIST_7AB_S3_ACCESS=<KEY>` and `CHECKLIST_7AB_S3_SECRET=<SECRET>` (from `qualification/mod.rs`)
   - `CHECKLIST_7AB_S3_BUCKET=checklist-managed`
   - `CHECKLIST_MOVE_FIXTURE_GARAGE_ADMIN=http://127.0.0.1:<admin_port>`
   - `CHECKLIST_MOVE_FIXTURE_GARAGE_ADMIN_TOKEN_FILE=/run/checklist-gate-garage-admin`
6. After each test batch against a PostgreSQL that outlives the batch, drop the
   idle fixture databases (no connections, no recent writes, never FORCE;
   templates, `postgres` and `checklist_2b` stay):
   `python3 -B server/scripts/fixture_db_cleanup.py --dry-run -- docker exec -i <pg-container> psql -h 127.0.0.1 -p <pg_port> -U postgres -d postgres`,
   then the same without `--dry-run`. The service-gate runner does this after
   each prebuilt gate binary. A failed database command or an idle survivor
   reports an error. The watcher retries the pending batch while the gate is
   still running. A failed batch notification, abnormal watcher exit or unresolved
   helper failure at shutdown fails the run. The final trap still verifies
   container and scratch cleanup.
7. Install exit and signal traps before creating resources. Use `--rm` and a
   unique run label on every container. On success, failure or interruption,
   stop your consumers first, then the fixture. Remove remaining owned
   containers by ID with `docker container rm --volumes`. Confirm the run
   has no survivors before removing its network and retiring scratch with
   `sudo fleet-trash <work>` and `sudo fleet-trash <bulk>`. Report failures
   and leave any still-mounted scratch alone.
   Record root actions in `/evidence/nalgrove/`.

## Build timings

Measured 1 December 2026 on an arm64 MacBook Pro with Rust 1.96.0. The final
runs used a fixed snapshot of `dd84ba0`, which has the same committed server
tree as the original baseline `3499487`, and the existing `server/target/`.
Each edit added a one-line comment after priming the matching build and test
commands. The test column sums the affected Cargo test commands after the
build. The PostgreSQL fixture was absent. The earlier build timings included
the differential harness library for the no-edit, store and server rows.
The final no-edit row builds `checklist-server` alone.

| Mac case | Build before 2E | Final build | Tests before 2E | Final tests |
| --- | ---: | ---: | ---: | ---: |
| Warm, no source edit | 0.29 s | 0.29 s | — | — |
| `checklist-domain` | 0.19 s | 0.29 s | 0.88 s | 1.16 s |
| `checklist-store` | 2.38 s | 2.55 s | 13.93 s | 12.42 s |
| `checklist-server` | 1.10 s | 0.99 s | 7.88 s | 8.05 s |

The full `./scripts/check.sh --all` took 30.71 s with the final settings.
The earlier baseline full check took 22.10 s. The final full check compiled
additional registry artifacts for the workspace-wide selection. The warm edit
runs compiled only workspace crates. Warm client-to-server build switches
reused their cached artifacts with both the original and expanded reqwest
features. The expanded features added seven packages to the client build
graph without a measured warm speedup, so the workspace kept the original
features.

In the 2E Nalgrove amd64 benchmark, a one-line server edit took 12.88 s with a
warm target cache and 29.25 s with a fresh target cache seeded with prebuilt
dependencies. Those figures apply to the previous Dockerfile. The current
release build keeps Cargo artifacts across manifest and lockfile changes.
The Linux release build enables incremental compilation, disables link-time
optimization (`lto = "off"`), and compiles workspace crates at `opt-level = 1`
while keeping external dependencies at `opt-level = 3`. The Dockerfile defaults to
16 Cargo jobs on Nalgrove; pass `--build-arg CHECKLIST_RELEASE_JOBS=4` on a
smaller host. On Nalgrove amd64 with a warm cache, a one-line `checklist-server`
edit takes about 12 s and a `checklist-store-core` edit rebuilding 38 crates
takes about 34 s, keeping static linking (`readelf` checks) and `COPY --link`
export layers.

## Start the local HTTPS bundle

Use Docker Compose 2.23.1 or later. From the repository root, create a private
environment file for a new bundle.

```sh
cd deploy/local
(umask 077; cp -n .env.example .env)
```

Fill in `.env` with the following values. Keep it mode 0600. Use plain
assignments with shell-safe values so the setup commands can load the file.

| Compose variable | Value |
| --- | --- |
| `POSTGRES_PASSWORD` | A random URL-safe password using letters, digits, hyphens or underscores. |
| `CHECKLIST_S3_BUCKET` | 3–63 lowercase ASCII letters, digits, hyphens or dots. Start and end labels with a letter or digit. Avoid empty labels, IPv4-shaped names, labels starting with `xn--` and names ending in `-s3alias`. |
| `CHECKLIST_S3_ACCESS_KEY` | `GK` followed by 24 lowercase hex characters. |
| `CHECKLIST_S3_SECRET_KEY` | A random 64-character hex secret. |
| `GARAGE_RPC_SECRET` | A separate random 64-character hex secret. |
| `GARAGE_ADMIN_TOKEN` | A separate random 64-character hex token. |
| `CHECKLIST_LOCAL_UID`, `CHECKLIST_LOCAL_GID` | The owner of the files under `data/server`. Use the outputs of `id -u` and `id -g` as a non-root user. |
| `CHECKLIST_PORT` | Optional host HTTPS port. Defaults to 8080. Use an unprivileged port. |

Create the mounted credential files and a 30-day local test certificate. The
certificate covers `localhost` on any port. Rerun the OpenSSL command when the
certificate expires.

```sh
(
  umask 077
  . ./.env
  mkdir -p data/server
  printf 'postgresql://checklist:%s@postgres:5432/checklist\n' "$POSTGRES_PASSWORD" > data/server/postgres-url
  printf '%s\n' "$CHECKLIST_S3_ACCESS_KEY" > data/server/s3-access
  printf '%s\n' "$CHECKLIST_S3_SECRET_KEY" > data/server/s3-secret
  chmod 600 data/server/postgres-url data/server/s3-access data/server/s3-secret
)
(umask 077; openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
  -days 30 -subj '/CN=localhost' -addext 'subjectAltName=DNS:localhost' \
  -addext 'basicConstraints=critical,CA:FALSE' -addext 'extendedKeyUsage=serverAuth' \
  -keyout data/server/server-key.pem -out data/server/server.pem)
```

Start a disposable bundle from `deploy/local`. The launcher prints its unique
Compose project name. It requires Python 3.11 or later and `uuidgen`.

```sh
bash ./run-test.sh
```

From another terminal in `deploy/local`, substitute the printed name for
`PROJECT` and your configured port for 8080.

```sh
curl --fail --cacert data/server/server.pem https://localhost:8080/healthz
docker compose -p PROJECT exec -T server wget -q -O - http://127.0.0.1:8081/readyz
```

Exit with Ctrl-C. The launcher removes its containers, network, database
volumes and project image on exit. On startup it checks for abandoned labelled
test projects older than one hour. It leaves projects with running containers alone.
Use `bash ./run-test.sh --check` for a one-shot HTTPS liveness check with `curl`.
If you need to clean up a specific test project manually, run
`docker compose -p PROJECT down -v --remove-orphans` from `deploy/local`.

Readiness checks the migration ledger and writable installation admission.
Set `CHECKLIST_MIGRATE_ON_START=true` to apply migrations on a disposable
development database. A fresh database returns 503 until an installation has
been initialized in writable mode through the store bootstrap path.

Compose publishes HTTPS on host IPv4 loopback and probes readiness on port
8081 inside the server container. PostgreSQL and the Garage 2.6.0 S3 API stay
on the Compose network. Garage RPC and admin listeners stay in Garage's
network namespace. The initializer has 45 seconds to validate the bucket,
provision a single-node layout and grant the configured key access. Keep the
same Garage credentials and bucket for the life of the test project.

## Start the server from source

Settings come from compiled defaults, the TOML file selected by
`CHECKLIST_SERVER_CONFIG`, then `CHECKLIST_SERVER_` environment overrides.
Use uppercase versions of the TOML keys for overrides. File paths are relative
to the working directory unless absolute. Secret files and the TLS key must
be regular files with no group or world permissions on Unix. Use a
single-line value for each dependency credential.

```toml
profile = "tls"
listen_addr = "127.0.0.1:8080"
operator_listen_addr = "127.0.0.1:8081"
authority = "localhost:8080"
tls_certificate_file = "server-chain.pem"
tls_key_file = "server-key.pem"
database_url_file = "postgres-url"
s3_endpoint = "http://127.0.0.1:3900"
s3_access_key_file = "s3-access"
s3_secret_key_file = "s3-secret"
s3_bucket = "checklist-managed"
s3_region = "us-east-1"
```

```sh
CHECKLIST_SERVER_CONFIG=server.toml cargo run --locked --bin checklist-server
curl --fail --cacert local-ca.pem https://localhost:8080/healthz
curl --fail http://127.0.0.1:8081/readyz
```

Use a certificate for the configured HTTPS name and the authority that clients
send. To roll the certificate on Unix, update the chain and key files and send
SIGHUP to the server. A failed reload keeps the previous certificate. The
replacement leaf must cover the configured DNS name or IP address. New
connections have 3 seconds for the TLS handshake and 3 seconds for HTTP
headers. HTTP/1 connections have a 15-second socket idle deadline. Once the
service authorizes the scoped operation receipt, it suspends that idle deadline
through receipt hydration and retries until the wait ends. The 15-second idle
window then resumes. Each server allows 96 client and 8 operator connections.
SIGTERM and Ctrl-C allow 5 seconds to drain.

`local_http` explicitly enables a loopback development listener. The
`private_proxy` profile offers a loopback HTTP backend to a proxy and requires
the configured client authority. The proxy must preserve that authority and
strip forwarded identity. The client listener serves liveness through
`/health/live` and `/healthz`. The loopback operator listener serves
`/health/ready`, `/readyz`, and `/metrics`.

The PostgreSQL URL file requires a TCP host, database, user and password.
Percent-encode reserved characters in credentials. Configure remote
PostgreSQL trust with `database_ca_file`. The server uses VerifyFull.
S3 uses HTTPS outside the private dependency network. Set `s3_ca_file` to
pin trust to an endpoint-specific CA bundle. Plaintext dependencies are
allowed on numeric loopback and for the exact Compose names `postgres` and
`garage` when `private_compose_dependencies = true`. The server requires
private IP addresses for both Compose names and pins the checked addresses.

Readiness needs the current migration ledger, a writable PostgreSQL primary,
writable installation admission and a successful signed S3 list request.
Readiness returns 503 when checks fail, during startup migrations and during
shutdown drain. Dependency probes run in parallel for up to 3 seconds, and
the S3 readiness response is limited to 16 KiB. Set `migrate_on_start = true`
only for an operator-approved forward migration. The store still requires
its installation identity and admission mode to be initialized through the
store bootstrap path.

## Build static Linux binaries

Run from `server/` with Docker Buildx and a running daemon.

```sh
./scripts/build-linux.sh
./scripts/build-linux.sh x86_64
CHECKLIST_BUILD_SERVER_BASE_TEST=1 ./scripts/build-linux.sh x86_64
```

The first command builds for both x86_64 and aarch64. The second builds one
architecture. The script includes the checked-in PostgreSQL query metadata
for the offline build. The Alpine builder uses musl and lld and checks each ELF
binary for a dynamic interpreter and shared libraries. The build syncs changed
input files into a locked BuildKit workspace cache for that architecture. It
keeps the timestamps of identical files and retains Cargo's target directory.
Cargo uses its fingerprints to select work, including after a lockfile or
manifest change. A new cache or an evicted cache requires a cold build. Keep
the same builder and cache IDs between releases of the same architecture.
The crates that expand SQLx query macros track `.sqlx` through Cargo build
scripts. Adding, changing or removing query metadata invalidates those crates
and their dependents in the warm lane. The input sync still invalidates all
workspace Rust sources before copying an unrecognized metadata input.

The `binaries` target builds the server and CLI and exports them stripped to
`target/linux/<arch>/` through the script. The `fix35-binaries` target exports
the stripped server and transfer edge at the root of the export directory.
Each binary uses a `COPY --link` export layer so an unchanged binary reuses its
export layer.
Both targets share the build of the transfer edge, server and CLI in the same
workspace and registry caches. The server records the stripped edge digest,
and both targets export identical server bytes. For deploy prep that uses
`.next.Dockerfile`, copy the reviewed `server/Dockerfile` into the frozen server
context under that name. Record its hash in the context manifest and verify the
manifest before building.

The optional third command also exports the static `server_base` test binary
and uses the same workspace cache. Use an isolated native Linux container with
the artifact directory mounted read-only and a writable fixture directory. Set
`CHECKLIST_SERVER_BASE_BINARY` to the exported server and
`CHECKLIST_SERVER_BASE_WORK` to the fixture directory for the process tests.
