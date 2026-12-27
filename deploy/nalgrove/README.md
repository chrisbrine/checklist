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
the intended target with the staged candidate before starting the runtime.

### Initialize or migrate the intended target

In `server/server.toml`, set `migration_database_url_file` to
`/run/fleet/migration-database-url` and keep `migrate_on_start = false`.
In the one-shot invocation, mount the slot's `migration/database-url` at
that path as a private read-only file. The API and recovery mounts omit it.
The URL must name the same database as the runtime URL and use its separate
migration login. Grant only that role database `CREATE` and `CREATE` on
`public` for the application schema and ledger. Use the configured database
CA or the same private PostgreSQL dependency network as the runtime.

Run this with the verified release binary, the same API settings file, and
no published ports. Capture stdout only after the command exits successfully.

```sh
CHECKLIST_SERVER_CONFIG=/run/fleet/server.toml \
  /release/checklist-server --migrate-only > migration-ledger
```

The command applies embedded migrations and emits the same ledger rows as the
verification query below. It leaves installation identity and admission state
to the approved initialization or move procedure. A new database still needs
its pinned installation identity before runtime startup.

Before upgrading an existing production store through migration `070230` (CL-691
Batch B4), run `deploy/nalgrove/pre-070230-concurrent-indexes.sql` online as the
migration role (outside a transaction block, e.g. `psql -X -v ON_ERROR_STOP=1 -f
deploy/nalgrove/pre-070230-concurrent-indexes.sql`). Every statement is idempotent
(`CREATE INDEX CONCURRENTLY IF NOT EXISTS`) so the large FK indexes build online
before the deploy fence and `070230_schema_hygiene_fk_indexes.sql` finishes in
under 1 s during `--migrate-only` (well inside the CL-697 20 s migration ceiling).

Before upgrading through migration `070252` (CL-778), you may also run
`deploy/nalgrove/pre-070252-concurrent-indexes.sql` online as the migration role
outside a transaction block (`psql -X -v ON_ERROR_STOP=1 -f
deploy/nalgrove/pre-070252-concurrent-indexes.sql`). It heals any invalid prior
index, builds `storage_jobs_active_ticket_idx` and
`storage_jobs_active_auto_clear_idx` concurrently, and verifies both have
`indisvalid = true`. While migration `070241` is still pending (for example on a
store at `070233` where `objects_retention_idx` is live with ~108k scans and
`objects_retention_state_idx` is absent), the helper runs CREATE-only and refuses
to drop `objects_retention_idx` until `070241`'s `objects_retention_state_idx`
exists and is valid; migration `070252` then drops `objects_retention_idx` inside
the fence right after `070241`, heals any invalid index if needed, and re-verifies
both partial indexes are valid.

Migrations `070243`-`070247` (CL-769) added the empty compact L3 reference layout and
started dual writing it; `070254`-`070257` (CL-782) added the runtime reader switch and
retirement receipt gate; `070258`-`070261` (CL-803, phase C) stop L0 writes, drop
`checklist.epic_incoming_refs` (instant inside the deploy fence, refusing with `55000` on
populated stores unless `epic_ref_retirement_receipts` has a row and
`epic_ref_l0_retirement_check()` passes), add the online L0 rollback rebuild from L3
(`epic_ref_l0_rebuild_prepare` / `CALL checklist.epic_ref_l0_rebuild_run`), and add orphan
dictionary/shape garbage collection (`CALL checklist.epic_ref_gc_orphans_run`). See
[reference-l3-backfill.md](reference-l3-backfill.md).

The embedded migrations create schema objects without deployment role grants.
After every successful migration, apply the following in the target database
as its PostgreSQL administrator. Supply psql variables `api`, `recovery`,
`dump`, `migration` and `api_login`. For an objects release also supply
`edge` for the login in `CHECKLIST_EDGE_DATABASE_URL_FILE`. For an API-only
release, leave `edge` unset and retire any old edge login's access to this
database before qualifying. Use distinct roles, with `api` marked NOLOGIN
and granted to `api_login`. The migration login owns the Checklist schema
and objects, including the partition maintenance function. Fleet's
`postgres` superuser is the administrator and readiness probe identity.
Keep it out of service settings. Use `psql -X -v ON_ERROR_STOP=1`.

```sql
BEGIN;
SELECT current_database() AS target_db \gset
REVOKE CONNECT ON DATABASE :"target_db" FROM PUBLIC;
GRANT CONNECT ON DATABASE :"target_db" TO :"migration", :"api_login", :"recovery", :"dump";
GRANT CREATE ON DATABASE :"target_db" TO :"migration";
GRANT CREATE ON SCHEMA public, checklist TO :"migration";
REVOKE TEMPORARY ON DATABASE :"target_db" FROM PUBLIC, :"migration", :"api", :"api_login", :"recovery", :"dump";
REVOKE CREATE ON DATABASE :"target_db" FROM PUBLIC, :"api", :"api_login", :"recovery", :"dump";
REVOKE CREATE ON SCHEMA public FROM PUBLIC, :"api", :"api_login", :"recovery", :"dump";
REVOKE CREATE ON SCHEMA checklist FROM PUBLIC, :"api", :"api_login", :"recovery", :"dump";
ALTER ROLE :"api_login" IN DATABASE :"target_db" SET role TO :"api";

-- Existing deployments can still have API-owned event tables.
ALTER TABLE ONLY checklist.events OWNER TO :"migration";
SELECT format('ALTER TABLE %s OWNER TO %I', inhrelid::regclass, :'migration')
FROM pg_inherits WHERE inhparent = 'checklist.events'::regclass
\gexec
REVOKE :"api" FROM :"migration";
ALTER DEFAULT PRIVILEGES FOR ROLE :"api" IN SCHEMA checklist
    REVOKE SELECT ON TABLES FROM :"dump";

GRANT USAGE ON SCHEMA checklist TO :"api", :"recovery", :"dump";
GRANT SELECT ON public._sqlx_migrations TO :"api", :"recovery", :"dump";
GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA checklist TO :"api";
GRANT USAGE ON ALL SEQUENCES IN SCHEMA checklist TO :"api", :"recovery";
GRANT SELECT ON ALL TABLES IN SCHEMA checklist TO :"recovery", :"dump";
GRANT SELECT ON ALL SEQUENCES IN SCHEMA checklist TO :"dump";

-- Keep retirement approval and backup evidence outside API write authority.
REVOKE ALL ON checklist.event_partition_retirement_approvals FROM :"api", :"api_login";
REVOKE INSERT, UPDATE, DELETE, TRUNCATE ON checklist.backup_generations,
    checklist.backup_sealed_objects, checklist.backup_generation_deltas FROM :"api", :"api_login";
GRANT UPDATE (revision, details, pinned, upgrade_protection) ON checklist.backup_generations TO :"api";
-- CL-782: the compact reference layout's rollout state is written only by operator commands.
REVOKE INSERT, UPDATE, DELETE, TRUNCATE ON checklist.epic_ref_layout, checklist.epic_ref_backfill,
    checklist.epic_ref_validation_runs, checklist.epic_ref_validation_diffs,
    checklist.epic_ref_retirement_receipts FROM :"api", :"api_login";
-- The objects trigger protects both old and new recovery rows. Its EXECUTE grant identifies the backup writer.
REVOKE EXECUTE ON FUNCTION checklist.guard_recovery_object_writes() FROM PUBLIC, :"api", :"api_login", :"dump";
GRANT EXECUTE ON FUNCTION checklist.guard_recovery_object_writes() TO :"recovery";
REVOKE TRUNCATE ON checklist.objects FROM PUBLIC, :"api", :"api_login", :"recovery", :"dump";

-- New monthly partitions receive the same table grants as existing ones.
ALTER DEFAULT PRIVILEGES FOR ROLE :"migration" IN SCHEMA checklist
    GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO :"api";
ALTER DEFAULT PRIVILEGES FOR ROLE :"migration" IN SCHEMA checklist
    GRANT SELECT ON TABLES TO :"recovery", :"dump";
-- pg_dump reads every sequence. A new identity column must not stop backups.
ALTER DEFAULT PRIVILEGES FOR ROLE :"migration" IN SCHEMA checklist
    GRANT USAGE ON SEQUENCES TO :"api", :"recovery";
ALTER DEFAULT PRIVILEGES FOR ROLE :"migration" IN SCHEMA checklist
    GRANT SELECT ON SEQUENCES TO :"dump";
REVOKE EXECUTE ON FUNCTION checklist.maintain_event_partition(date, boolean, uuid, uuid, uuid, bigint)
    FROM PUBLIC, :"api_login", :"recovery", :"dump";
GRANT EXECUTE ON FUNCTION checklist.maintain_event_partition(date, boolean, uuid, uuid, uuid, bigint)
    TO :"api";

-- The private worker updates its queues, recovery state and storage journals.
GRANT INSERT, UPDATE ON checklist.commands, checklist.worker_jobs,
    checklist.internal_receipts, checklist.backup_capture_barriers,
    checklist.backup_capture_locators, checklist.backup_generation_deltas,
    checklist.backup_generations, checklist.backup_object_pins, checklist.backup_objects,
    checklist.backup_sealed_objects, checklist.clear_schedules,
    checklist.event_fence_counters, checklist.object_removal_intents, checklist.objects, checklist.storage_holds,
    checklist.storage_jobs, checklist.storage_job_items TO :"recovery";
GRANT INSERT ON checklist.event_ids, checklist.events, checklist.portable_exports,
    checklist.portable_export_items, checklist.payloads, checklist.payload_parts TO :"recovery";
GRANT INSERT, DELETE ON checklist.epic_unproven_sources TO :"recovery";
-- CL-769 / CL-803: the reference trigger maintains the compact L3 layout (epic_incoming_refs retired in 070258).
GRANT INSERT, UPDATE, DELETE ON checklist.epic_ref_targets, checklist.epic_ref_shapes,
    checklist.epic_ref_shape_keys, checklist.epic_ref_sources, checklist.epic_ref_edges TO :"recovery";
GRANT INSERT, UPDATE, DELETE ON checklist.ticket_category_counters,
    checklist.retention_record_proofs TO :"recovery";
GRANT UPDATE ON checklist.installation, checklist.object_references, checklist.operations,
    checklist.promotion_boundary, checklist.tickets TO :"recovery";
GRANT UPDATE (last_backup_proof_order) ON checklist.storage_job_descriptor_pages TO :"recovery";
GRANT UPDATE (expires_at) ON checklist.transfer_grants TO :"recovery";
GRANT UPDATE (id) ON checklist.projects TO :"recovery";
GRANT UPDATE (epoch) ON checklist.store_removal_fence,
    checklist.project_removal_fences TO :"recovery";
GRANT UPDATE (singleton) ON checklist.epic_reference_fence TO :"recovery";
GRANT INSERT, UPDATE (project_id) ON checklist.project_work_fences TO :"recovery";
-- Row locks during operation authority and event publication need column UPDATE.
GRANT UPDATE (display_label) ON checklist.issuer_bindings TO :"recovery";
GRANT UPDATE (project_id) ON checklist.project_grants TO :"recovery";
GRANT UPDATE (challenge_id) ON checklist.owner_proofs TO :"recovery";
GRANT UPDATE (issuer_id) ON checklist.identity_machines TO :"recovery";
GRANT UPDATE (id) ON checklist.workspace_grants, checklist.sessions TO :"recovery";
GRANT UPDATE (workspace_id) ON checklist.identity_workspace_capabilities TO :"recovery";
GRANT UPDATE (session_id) ON checklist.identity_broker_sessions TO :"recovery";
GRANT DELETE ON checklist.backup_capture_locators, checklist.backup_generation_deltas,
    checklist.backup_object_pins, checklist.backup_objects, checklist.backup_sealed_objects,
    checklist.clear_schedules TO :"recovery";
GRANT EXECUTE ON FUNCTION pg_catalog.pg_create_restore_point(text),
    pg_catalog.pg_switch_wal() TO :"recovery";

\if :{?edge}
GRANT CONNECT ON DATABASE :"target_db" TO :"edge";
REVOKE TEMPORARY, CREATE ON DATABASE :"target_db" FROM :"edge";
REVOKE CREATE ON SCHEMA public, checklist FROM :"edge";
REVOKE EXECUTE ON FUNCTION checklist.guard_recovery_object_writes() FROM :"edge";
REVOKE TRUNCATE ON checklist.objects, checklist.backup_generations,
    checklist.backup_sealed_objects, checklist.backup_generation_deltas,
    checklist.event_partition_retirement_approvals FROM :"edge";
GRANT USAGE ON SCHEMA checklist TO :"edge";
-- Admission, authority checks and retained object lookups.
GRANT SELECT ON checklist.installation, checklist.promotion_boundary,
    checklist.transfer_grants, checklist.transfer_admissions, checklist.objects,
    checklist.object_removal_intents, checklist.issuer_bindings, checklist.project_grants,
    checklist.sessions, checklist.identity_broker_sessions, checklist.workspace_grants,
    checklist.identity_machines, checklist.identity_workspace_capabilities,
    checklist.storage_holds, checklist.uploads, checklist.portable_exports,
    checklist.portable_export_items, checklist.epic_reference_fence TO :"edge";
-- FOR SHARE needs UPDATE on at least one column of each locked relation.
GRANT UPDATE (id) ON checklist.transfer_grants, checklist.objects, checklist.sessions,
    checklist.workspace_grants, checklist.storage_holds, checklist.uploads,
    checklist.portable_exports TO :"edge";
GRANT UPDATE (display_label) ON checklist.issuer_bindings TO :"edge";
GRANT UPDATE (project_id) ON checklist.project_grants TO :"edge";
GRANT UPDATE (session_id) ON checklist.identity_broker_sessions TO :"edge";
GRANT UPDATE (issuer_id) ON checklist.identity_machines TO :"edge";
GRANT UPDATE (workspace_id) ON checklist.identity_workspace_capabilities TO :"edge";
GRANT UPDATE (export_id) ON checklist.portable_export_items TO :"edge";
-- BEGIN PROJECT ICON EDGE GRANTS
-- FOR SHARE uses the reference predicate and needs one column UPDATE privilege.
GRANT SELECT (project_id, ref_id, object_id, ticket_id, ref_kind, representation, active),
    UPDATE (linked_at) ON checklist.object_references TO :"edge";
-- END PROJECT ICON EDGE GRANTS
-- The admission write trigger locks the retention proof fence.
GRANT UPDATE (singleton) ON checklist.epic_reference_fence TO :"edge";
GRANT INSERT (id, grant_id, started_at, deadline),
    UPDATE (edge_ended_at, proxy_ended_at, finished_at) ON checklist.transfer_admissions TO :"edge";
GRANT EXECUTE ON FUNCTION checklist.object_authority(text, text, boolean, text, text, boolean),
    checklist.lock_portable_transfer(uuid, uuid, text, bigint) TO :"edge";
\endif
COMMIT;
```

For an existing objects installation whose migration ledger and other
deployment grants have already been verified, extract the marked project
icon grant from the transaction above. Save it as the reviewed operator
input. Apply only that input as the database administrator using the same
target and existing edge role. Check the effective column privileges
through a read-only query before opening the icon route.

```sh
awk '
    /^-- BEGIN PROJECT ICON EDGE GRANTS$/ { inside = 1; next }
    /^-- END PROJECT ICON EDGE GRANTS$/ && inside { inside = 0; found++; next }
    inside { print }
    END { if (inside || found != 1) exit 1 }
' deploy/nalgrove/README.md > "$GRANTS_SQL"
psql -X --single-transaction -v ON_ERROR_STOP=1 -v edge="$EDGE_ROLE" \
  --dbname="$TARGET_DATABASE" --file="$GRANTS_SQL"
```

The read-only dump login uses these grants through the `checklist-backup`
libpq service. Before writing the verification record, run the following
checks on the intended database for each login and for the API role. Leave the
API login's automatic role selection in effect. Compare effective privileges,
including inherited grants, against this table.

| Role | Database TEMPORARY | Database CREATE | public CREATE | checklist CREATE | Checklist writes |
| --- | --- | --- | --- | --- | --- |
| Fleet administrator (`postgres`) | Yes | Yes | Yes | Yes | Unrestricted superuser. Administration and readiness probe only |
| Migration | No | Yes | Yes | Yes | Owns Checklist objects and the ledger |
| API role and API login | No | No | No | No | Application DML and sequence USAGE. Backup updates are limited to the listed columns on `backup_generations`; `backup_sealed_objects` and `backup_generation_deltas` are read-only. Recovery object writes are refused. The API role can execute partition maintenance and has no approval-table access. |
| Recovery | No | No | No | No | Listed table and column grants, SELECT on `public._sqlx_migrations`, EXECUTE on `pg_create_restore_point(text)` and `pg_switch_wal()`, and USAGE on sequences |
| Dump | No | No | No | No | None |
| Transfer edge (objects release) | No | No | No | No | Listed row-lock column UPDATE, and column INSERT and UPDATE on `transfer_admissions` |

First run this inventory check as `postgres`, with the same psql variables.
PostgreSQL roles are cluster-wide. A login belongs to this database when it
has effective CONNECT, including through role membership or superuser
privilege. The check fails on missing, duplicate or unlisted database logins
and on a login-enabled API group.

```sql
\if :{?edge}
\else
\set edge ''
\endif
WITH expected(login) AS (
    SELECT login FROM (VALUES ('postgres'), (:'migration'), (:'api_login'),
        (:'recovery'), (:'dump'), (:'edge')) AS listed(login) WHERE login <> ''
), actual(login) AS (
    SELECT rolname::text FROM pg_roles
    WHERE rolcanlogin AND has_database_privilege(oid, current_database(), 'CONNECT')
), mismatch AS (
    (SELECT login FROM expected EXCEPT ALL SELECT login FROM actual)
    UNION ALL
    (SELECT login FROM actual EXCEPT ALL SELECT login FROM expected)
)
SELECT NOT EXISTS (SELECT FROM mismatch) AND EXISTS (
    SELECT FROM pg_roles WHERE rolname = :'api' AND NOT rolcanlogin
) AS login_matrix_matches \gset
\if :login_matrix_matches
\else
DO $$ BEGIN RAISE EXCEPTION 'Checklist database login inventory differs from grant matrix'; END $$;
\endif
```

Then, as `postgres`, check that the dump login can read every Checklist
table and sequence. `pg_dump` stops at the first one that it cannot read, and
the backup fails with `OBJECT_EFFECT_UNPROVED`. The check must return no row.

```sql
SELECT c.oid::regclass AS unreadable
FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
WHERE n.nspname = 'checklist' AND c.relkind IN ('r', 'p', 'S')
    AND NOT has_table_privilege(:'dump', c.oid, 'SELECT')
ORDER BY 1;
```

Connect as each login and use these queries. Confirm the API login starts with
the API role, then run the checks again with `SET ROLE NONE`. The login's own
effective grants must stay within the API row. Compare every returned table,
column and sequence with the grants above. Among service logins, only migration
may own Checklist tables, truncate them or write the ledger. The partition
function must be executable only by migration and the API among service roles.
Only migration and recovery may execute the recovery object write guard.
For the edge, verify SELECT on the listed relations, execution of the two
authority functions, and the exact column grants above. The edge has no
sequence privileges and no ledger access.

```sql
SELECT session_user, current_user,
    has_database_privilege(current_database(), 'TEMPORARY') AS temp,
    has_database_privilege(current_database(), 'CREATE') AS database_create,
    has_schema_privilege('public', 'CREATE') AS public_create,
    has_schema_privilege('checklist', 'CREATE') AS checklist_create,
    has_function_privilege('checklist.maintain_event_partition(date,boolean,uuid,uuid,uuid,bigint)',
        'EXECUTE') AS partition_maintenance,
    has_function_privilege('checklist.guard_recovery_object_writes()', 'EXECUTE') AS recovery_object_write,
    has_function_privilege('checklist.object_authority(text,text,boolean,text,text,boolean)',
        'EXECUTE') AS managed_authority,
    has_function_privilege('checklist.lock_portable_transfer(uuid,uuid,text,bigint)',
        'EXECUTE') AS portable_authority;

SELECT c.oid::regclass AS relation, pg_get_userbyid(c.relowner) AS owner,
    p.privilege
FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
CROSS JOIN (VALUES ('SELECT'), ('INSERT'), ('UPDATE'), ('DELETE'), ('TRUNCATE'), ('TRIGGER'), ('REFERENCES'), ('MAINTAIN')) p(privilege)
WHERE ((n.nspname = 'checklist' AND c.relkind IN ('r', 'p', 'v'))
    OR c.oid = 'public._sqlx_migrations'::regclass)
    AND has_table_privilege(c.oid, p.privilege)
ORDER BY 1, 3;

SELECT c.oid::regclass AS relation, a.attname, p.privilege
FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped
CROSS JOIN (VALUES ('SELECT'), ('INSERT'), ('UPDATE'), ('REFERENCES')) p(privilege)
WHERE ((n.nspname = 'checklist' AND c.relkind IN ('r', 'p', 'v'))
    OR c.oid = 'public._sqlx_migrations'::regclass)
    AND has_column_privilege(c.oid, a.attnum, p.privilege)
    AND NOT has_table_privilege(c.oid, p.privilege)
ORDER BY 1, 2, 3;

SELECT c.oid::regclass AS sequence, p.privilege
FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
CROSS JOIN (VALUES ('SELECT'), ('USAGE'), ('UPDATE')) p(privilege)
WHERE n.nspname = 'checklist' AND c.relkind = 'S'
    AND has_sequence_privilege(c.oid, p.privilege)
ORDER BY 1, 2;
```

In a disposable database, qualify monthly partition creation and retirement
through the API login. The trusted retention/restore verifier uses the migration
login to record `month_start`, `server_id`, `incarnation`, `backup_id` and
`covered_head` in `checklist.event_partition_retirement_approvals` after checking
history policy and that the named backup contains the exact month. Pass those
values to the retirement call. Verify that an unapproved request, an unverified
backup, an unavailable recovery manifest and a month ending less than 48 hours
ago each leave the partition and stream fence intact. Confirm the dump login can
read existing and new partitions. Check that the API login can still write
ordinary objects and that the database refuses its recovery object writes,
proof-field changes and partition DDL. Keep the migration and recovery roles
outside the API and transfer-edge role memberships.

After verifying the release, its settings and its target, record the
qualification in the release directory at `verified-settings/SETTINGS_SLOT`.
Use one root-controlled line with six space-delimited fields
`api|objects SERVER_TOML_SHA256 RECOVERY_TOML_SHA256 EDGE_SHA256_OR_DASH LEDGER_SHA256 GUARD_SHA256`.
Use `-` for an API-only release. For an objects release, include the staged
`checklist-transfer-edge` binary digest and qualify the edge unit with the
same release and slot. The ledger digest comes from the exact candidate's
verified PostgreSQL database. On that target, hash this query's unaligned,
tuples-only `psql -XAtqw -v ON_ERROR_STOP=1` output with SHA-256. Use a
pipeline with `set -o pipefail`. Require the digest to match the captured
`--migrate-only` output before recording the receipt.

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

The object origin uses the dedicated host listener on port 9443 (`checklist-objects.nalgrove.home.arpa:9443`, bound to the configured host IPv4 address), a compatible Caddy build with
`checklist_transfer_guard`, the dedicated Unix socket and Rust edge. The
shared Caddy port-443 profiles serve no object GET or PUT and keep the separate `:443` `prep.caddy` maintenance probes for `checklist.{$DOMAIN}` and `checklist-objects.{$DOMAIN}` intact. The dedicated edge owns TLS on `:9443` and
enforces the 15 min transfer deadline, the 64 KiB two-hop pending-output cap
and authority checks before each write.
The ordinary DNS wildcard points to Fleet Caddy on 443 today. Qualify the dedicated `:9443`
listener, certificate, firewall and database authority before enabling
`transfer_origin`. Use `checklist-object-listener.service` for the dedicated `:9443`
listener and `checklist-transfer-edge@RELEASE_SHA256_SETTINGS_SLOT.service`
for the exact release and edge settings. If the private hook or operator
channel has a separate ingress process, run it on its own non-conflicting address/port under
`checklist-private-ingress.service`. Keep that ingress separate from the
client, web and object origins. The prep deployment's shared Caddy binds TCP and UDP 443 on
all host addresses. Qualify the dedicated listener addresses and shared-route binding
before enabling dedicated ingress.

Keep `/srv/appdata/checklist/ingress.conf` current. It is the root-owned
inventory for the running deployment, including during rollback to a
candidate with different topology. Set `shared enabled` for the Fleet `:443` maintenance site and `web disabled` (or `web enabled` only after explicit `web-open`) for the separate `checklist-web.{$DOMAIN}` site.
For each enabled dedicated listener, replace `disabled` with its actual host IPv4
address and port, for example `objects 192.0.2.10 9443` and
`private-hooks 127.0.0.1 9444` (or `private-hooks disabled`). Keep the IPv4 addresses assigned when the
units stop. Rollback checks for listening sockets, requires a refused
TCP connection at each configured dedicated listener address (`:9443`, etc.), and preserves the separate `:443` maintenance probes for `checklist.{$DOMAIN}`, `checklist-objects.{$DOMAIN}` and the closed `checklist-web.{$DOMAIN}` site. Update the inventory before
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

## Browser migration grants and qualification

These grants are the [CL-552 browser release contract](../../docs/server/web-client.md#web-release-and-operator-lifecycle). Apply only the milestone deltas present in the selected release. Install the migration-role default privileges above before running migrations. Verify the effective table and column grants on the migrated database. For an existing installation apply any missing defaults' table grants explicitly. `api_login` uses the automatic `SET ROLE` to `api`. Give it no direct browser DML or function grant.

| Migration | `api` | `recovery` | `dump` | `edge` |
| --- | --- | --- | --- | --- |
| `070214_browser_reader.sql` | SELECT/INSERT/UPDATE/DELETE on `identity_browser_readers` by migration defaults and existing identity/grant DML. | SELECT on `identity_browser_readers`. No new lock or write. | SELECT on `identity_browser_readers`. | No new privileges in M1. |
| `070215_browser_object_read.sql` | SELECT/INSERT/UPDATE/DELETE on `identity_browser_read_holds` and EXECUTE on the browser-aware seven-argument `object_authority`. The API issues and closes browser holds. | SELECT on `identity_browser_read_holds`. Expiration and reference cleanup use existing storage/transfer privileges and honor its conservative deadline. No write/row lock on the new binding. | SELECT on `identity_browser_read_holds`. | Exact read and lock columns below and EXECUTE on the new overload. Existing object, grant and admission privileges still apply. |
| `070216_browser_session_writes.sql` | Adds `owner_proofs.proof_kind` and the `browser_session_owner` challenge purpose. Existing proof and challenge privileges cover both. | No changes. | Existing table SELECT covers the new column. | No changes. |

Use the deployment's actual `api`, `recovery`, `dump`, `edge` and `api_login` psql role variables. Run as the fenced database administrator in one transaction after applying the selected migrations. The existing six-argument authority function keeps its native implementation and required actor EXECUTE grants. Both signatures run with invoker rights. The migration creating the overload revokes default PUBLIC EXECUTE before commit, even if the deployment grant step has not run. Preserve the ACL and check it at activation.

**070215 grant delta** (objects profile)

```sql
REVOKE EXECUTE ON FUNCTION checklist.object_authority(text,text,boolean,text,text,boolean)
    FROM PUBLIC, :"api_login", :"dump";
GRANT EXECUTE ON FUNCTION checklist.object_authority(text,text,boolean,text,text,boolean)
    TO :"api", :"recovery", :"edge";
REVOKE ALL ON FUNCTION checklist.object_authority(text,text,boolean,text,text,boolean,uuid)
    FROM PUBLIC, :"api_login", :"recovery", :"dump";
GRANT EXECUTE ON FUNCTION checklist.object_authority(text,text,boolean,text,text,boolean,uuid)
    TO :"api", :"edge";

GRANT SELECT (id, archived), UPDATE (id) ON checklist.projects TO :"edge";
GRANT SELECT (issuer_id), UPDATE (issuer_id)
    ON checklist.identity_browser_readers TO :"edge";
GRANT SELECT (id, issuer_id, incarnation, authority_epoch, revoked_at), UPDATE (id)
    ON checklist.identity_token_families TO :"edge";
GRANT SELECT (hold_id, issuer_id, family_id, project_id, grant_generation,
    object_id, object_version, object_sha256, parent_capability,
    delivery_deadline, admissions_closed_at), UPDATE (hold_id)
    ON checklist.identity_browser_read_holds TO :"edge";
```

**070216 schema delta**

Migration 070216 creates no tables and changes no grants beyond 070214 and 070215. Verify that the API can write the new proof kind, that historical rows retain `owner_device`, and that dump and restore preserve both proof kinds. Keep `recovery` and `edge` on their existing grants, including the object authority and copy fences.

For each edge lock, the one-column UPDATE grant enables PostgreSQL row locking. Keep those operations limited to the typed read/recheck paths. The browser transfer branches use only these new columns plus the existing allowlist on `transfer_grants`, `storage_holds`, `objects`, `uploads`, `issuer_bindings`, `project_grants`, `installation`, and other relations already in the qualified native guard. Keep browser-specific locks ordered with the existing issuer, grant and object fences. A changed SQL predicate or lock touching another column/relation requires an explicit reviewed grant delta and repeat qualification. Browser token families have no audience field. Revoke PUBLIC privileges on new browser tables and browser-specific SQL functions. Check role memberships and negative access as well as the explicit ACL, including edge denial for `release_verifier` and recovery/dump denial for browser authority entry points.

**Deploy gate**

1. Rehearse the exact staged server, ledger and ACL delta on an owned, consistent copy of the actual existing store, including its retained record families, Garage managed files and recovery prerequisites. Keep the original store and working release intact. Qualify the full candidate startup and protected pre-upgrade backup path with the exact settings, time budget and managed object inventory. Record durable copy and sealed backup readback/verification with the real recovery task and a restore witness. A superuser ledger rehearsal, synthetic fixture or managed-file inventory alone does not qualify that path. [Protected-upgrade rule](../../AGENTS.md)
2. Exercise the real connections as `api_login` (including the effective role and a `SET ROLE NONE` negative probe), `recovery`, `dump` and `edge`. For M1 prove actual reader enrollment/refresh/revocation, worker startup, pg_dump and a native transfer using the existing edge role when the objects profile is active. For M3 exercise the edge admission and per-send row locks, family/scope revoke, release and protection after restart against verified managed files. For M4 exercise Authelia and CSRF, prompt-free signed browser proof admission for the four commands, replay refusal and historical proof retention. Run the actual dump and restore paths with all relevant record families and an edge denial for changed scope. Without objects enabled, prove edge credentials and privileges are absent for that profile and rehearse the M3 object gates with the actual edge role and qualified listener.
3. Keep all ingress closed at switch. For any schema advance, **as an explicit precondition before running `run_additive_migration` / `checklist-server --migrate-only` or advancing the live PostgreSQL migration ledger**, the privileged switch helper must verify and durably write (atomic write + `fsync`, verified readback) the **live protected pre-upgrade rollback receipt** — naming the exact verified pre-upgrade `backup_id` / generation, its `upgrade_protection` / pin state (confirming retention cannot prune it), its sealed manifest digest, PostgreSQL dump digest, separate `capture_event_head` (matching `backup_generations.applied_event_head = backup_capture_barriers.source_head` and the sealed manifest `event_head`) and `live_event_head` (verifying every post-capture event in `(capture_event_head, live_event_head]` is solely backup publication/retention metadata with zero intervening non-backup domain commands), and exact managed-file inventory covering the fenced pre-upgrade store. Refuse to invoke `run_additive_migration` and stay fenced if no verified protected pre-upgrade generation covers the current live store or if durable receipt persistence fails (a confidentiality/header scan alone is insufficient). Only after that durable receipt is persisted on disk may the switch helper run `run_additive_migration`, verify the resulting migration ledger, and apply and verify the effective grants while ingress remains closed. Record the digest of the ledger, grant input and verification evidence alongside the protected pre-upgrade rollback receipt and the exact selected runtime. Enforce the live ledger and effective browser grant verification before every startup and gate reopen (including manual `manage.sh start`, `api-open`, `objects-open`, `gates-reopen`, and `rollback`). Do not start or restore service using an older release unless it was qualified for the actual ledger and grant state. If the ledger advanced and no compatible release is qualified, stay fenced and use the [verified protected restore procedure](#back-up-stop-and-roll-back) from that recorded protected pre-upgrade generation. Never edit applied migration rows to choose a prior binary. Preserve historical proofs and fence old browser authority by installation epoch/incarnation when restoring.

## Back up, stop, and roll back

The API server starts a verified backup every 24 hours when its slot's
`server.toml` has `backup_interval_hours = 24` (see the architecture notes).
Add the line with `prepare-object-release.py --backup-interval-hours 24` for the
first release whose server accepts it. An older server refuses the setting and
does not start. Later slots carry it forward. Before the second scheduled
backup, pin or protect any generation you want to keep as a fixed rollback
point: with `keep_count = 2`, retention removes older verified generations.

Work health notes stay off by default (`work_health_notes = false`, omitted in
`server.toml`). Switching them on or off through the release route uses
`prepare-object-release.py --work-health-notes` or `--no-work-health-notes`
(requires the companion Fleet `stacks/checklist/api_release_settings.py` /
`prepare-object-release.py` option; omitting it carries the prior slot's
setting). Check the read-only production switch-day count first
([work health notes switch](../../docs/work-health.md#notes-switch-cl-829-cl-834)).

For an extra backup, from an enrolled owner request, issue `POST /v1/commands/backup_create`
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

A server older than CL-829 has no switch for work health notes. Once a server
with CL-829 has run, the older one sends these notes. Before a rollback to it:

1. Turn **Check active work** off in every project, while the newer server
   still runs.
2. Wait one minute, then roll back.
3. Leave it off until the newer server is back. A project that is created in
   the meantime has the check on by default, so turn it off there too.

This is enough only while `work_health_notes` was never on. After that, the
older server still sends an outcome note for each open request that ends. The
same is true for each request that the older server itself has already sent.
[Work health](../../docs/work-health.md#roll-back-to-a-server-older-than-cl-829)
has the command, the query that shows every project, and the way to put the
earlier values back.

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


## Copy budgets and heavy-job coordination (CL-777)

Owner direction, 19 December 2026, 2:48 PM MST: backups must never take every
resource on the host and must be far more efficient. Fleet `stacks/checklist`
(`copy_budget.py`, README "Copy budgets") gives every backup and deploy copy a
budget:

- The deploy runner runs in its own scope `checklist-deploy-run-<run>.scope`
  with a 64 MiB/s write cap on md0 and on the HDD pool, `MemoryHigh=8G`,
  `MemorySwapMax=0`, nice 10 and best-effort I/O priority 7. It lifts the budget
  right before the switch, so the backup check and the fence run as before.
  Restore drills (`wal-drill`, `rollback protected ... --drill`) get their own
  scope; the outage-path protected rollback stays unthrottled. On Nalgrove a copy
  never runs uncapped: without `/usr/bin/systemd-run`, or with a target that is
  neither a block device nor a memory filesystem, it refuses instead.
- Restore witness, drill, standby and dump-check containers, `pg_combinebackup`
  and `pg_verifybackup` write at most 64 MiB/s to their work directory's device
  and get 4 GiB of memory without swap. The rehearsal PostgreSQL that times the
  migration gets 8 GiB and no write cap, so the forecast measures what
  production will see.
- The rehearsal snapshot and base backups read production at
  `pg_basebackup --max-rate=64M`. The scheduled base, standby-dump, standby and
  scrub units carry the same caps (`IOWriteBandwidthMax`/`IOReadBandwidthMax`,
  `MemoryHigh`, `MemorySwapMax=0`).

Fewer full copies: the runner parks a verified restore witness at
`/srv/scratch/checklist-witness-parked`, and a retry or a later migration deploy
with the same sealed base resumes it and replays only new WAL. A witness counts as
verified only after it caught up; any witness failure in the prepare, the pre-fence
check or the fence moves it to the Trash instead. A park is resumed only when its
base identity and digests match, it is a real standby directory and its staged WAL
runs contiguously from the base's start segment to a segment that hashes to the
ledger digest. Since CL-781,
`checklist-witness-prestage.service` restores each new nightly base into the park
right after `checklist-wal-base.service` succeeds (about 51 GiB at 64 MiB/s, idle
priority, about 3:20 AM), so the first deploy against a new base resumes it too and
writes one full copy, the rehearsal snapshot. The prestage never runs beside an
active deploy (it probes the deploy lock). A deploy that finds no prestaged
park of its base still restores inside its prepare and says so in its log. The
rehearsal keeps its own writable copy because the witness must stay an untouched
restore of the sealed archive until the fence.

The deploy no longer refuses itself on its own load. The fence forecast waits
up to 180 s for the copy load to decay before it judges host I/O pressure
(still refusing above 40 %), and the rehearsal waits for the snapshot's load to
settle before it times the migration (still refusing above 20 s).
`manage.sh check-backup` first writes back the pool's dirty data and commits
(`BTRFS_IOC_SYNC`, md127 only), so even unflushed in-place writes are visible, then
resumes from a btrfs anchor of the backup subvolume and re-verifies only the files
and directories changed since its last verified state (CL-781); a daily sweep at
2:30 AM walks the whole pool and re-anchors it. Without a
usable anchor the runner walks the pool's metadata once before the switch, as
before; the check keeps its own deadline and still refuses when it runs out.

Heavy disposable test jobs run only through `server/scripts/heavy-job`
(CL-775). Both sides keep one lock order on `/srv/scratch/studio/checklist-heavy.lock`,
so neither waits on the other while holding it:

- The deploy takes a free lock before it publishes its active status and writes
  `checklist-deploy run <id> pid <pid> since <time>` into the lock file. When a job
  admitted earlier holds the lock, the deploy publishes first, so no new job starts,
  and logs that job's holder line while it waits. A deploy without migrations gives
  the lock back right after its permit; a migration deploy keeps it until its switch
  ends. It releases the lock on every exit path, refusals and cleanup errors
  included, and logs hold and release in Vancouver time. If the runner dies mid-run,
  the deploy daemon marks the run failed in the public status so waiting jobs resume.
- The launcher waits without the lock until pressure allows a job and no deploy run
  is active, then takes the lock and checks again under it.
- A job that already runs under the lock delays a deploy by at most 15 minutes;
  after that the deploy goes on beside it, since both run under their caps.


## External integration edge (CL-759)

External integrations (GitHub, Sentry and Fleet Gitea; [external-integrations.md](../../docs/external-integrations.md))
run all credential encryption/decryption and outbound HTTPS requests inside the
dedicated `checklist-integration-edge` container (`stacks/checklist/compose.yml`,
`--profile integrations`) rather than in `checklist-server`.

### Network topology and egress isolation

`manage.sh prepare` (`ensure_checklist_integration_networks` in Fleet's
`lib/common.sh`) creates three dedicated bridges enforced by
`host/app-access.nft` (`checklist_integration_forward`,
`checklist_integration_output` and `host_input`):

| Network | Bridge | Subnet | Internal | Allowed traffic |
| --- | --- | --- | --- | --- |
| `checklist-integration-bridge` | `fl-cl-int-br` | `10.203.7.0/29` | Yes | `checklist-server` (`10.203.7.2`) -> `checklist-integration-edge` (`10.203.7.3`) TCP `8445` only (TLS + HMAC) |
| `checklist-integration-egress` | `fl-cl-int-eg` | `10.203.8.0/29` | No | `checklist-integration-edge` (`10.203.8.2`) -> public IPv4 TCP `443` only, plus Docker-DNATed Fleet Caddy (`@LAN_IP@:443` on `@PROXY_BRIDGE@` for Fleet Gitea) and AdGuard DNS (`@LAN_IP@:53` on `@PROXY_BRIDGE@`). Drops IPv6, non-443 ports, LAN, host ports, other Docker bridges, Tailscale CGNAT (`100.64.0.0/10`), metadata (`169.254.0.0/16`) and all RFC 1918 / bogon / multicast ranges. |
| `checklist-integration-vault` | `fl-cl-int-vt` | `10.203.9.0/29` | Yes | `checklist-integration-edge` (`10.203.9.2`) -> `checklist-integration-vault` (`10.203.9.3`) TCP `8446` only (TLS + bearer token) |

`checklist-server` keeps zero internet route, never joins `integration-egress`
or `integration-vault`, and never mounts `integration-key` or the public CA
bundle. `checklist-integration-edge` runs as UID/GID `65530`, `read_only: true`,
`cap_drop: [ALL]`, `no-new-privileges:true`, `mem_limit: 256m`, `memswap_limit: 256m`,
and mounts `/etc/ssl/certs/ca-certificates.crt` read-only solely inside the edge.

### Secret custody, Backrest backup and vault machine identity

- **`integration_key_file`:** Fleet's `stacks/checklist/init.sh` idempotently
  generates `/srv/appdata/.secrets/checklist/integration-key` (mode `0600`,
  UID/GID `65530:65530`, versioned `v1:<base64url-no-pad 32 bytes>` keyring)
  outside git. It is mounted read-only at `/run/fleet-integration-key` ONLY in
  `checklist-integration-edge`. Because Nalgrove's nightly Backrest `appdata`
  plan snapshots `/sources/appdata` (`/srv/appdata`) excluding only `immich/*`,
  `backrest/cache` and `sillytavern.img`, this key file and
  `/srv/appdata/.secrets/checklist/integration-vault/` are included in encrypted
  Backrest restic snapshots automatically.
- **Per-slot bridge secret and TLS:** `manage.sh integration-edge-init-slot`
  (`stacks/checklist/integration_edge.py init-slot`) provisions a per-slot
  `bridge-secret` (mode `0600` in both `integration-edge/bridge-secret` for UID
  `65530` and `server/integration-bridge-secret` for UID `65532`), a Fleet-CA
  leaf for `checklist-integration-edge` (`10.203.7.3`), `edge.env`, and
  `server/integration-edge.env` (consumed by `checklist-server` via `env_file`
  to wire `CHECKLIST_INTEGRATION_EDGE_URL`,
  `CHECKLIST_INTEGRATION_EDGE_SECRET_FILE` and
  `CHECKLIST_INTEGRATION_EDGE_CA_FILE`). Subsequent deploys carry the slot
  files forward via `integration_edge.py carry-slot`.
  `manage.sh integration-edge-verify <slot>` fails closed if any edge-only file
  (`integration-key`, `public-ca.pem`, `vault-token`, `vault-identity.env`)
  appears in `server/`.
- **Optional Fleet Secrets (Infisical) machine identity:** When using `vault_ref`
  credentials, create a Viewer-only Infisical machine identity
  (`checklist-integration-vault`, org role `no-access`, project role `viewer`
  only on the `checklist-integrations` project, `prod` environment), write its
  credentials into `/srv/appdata/.secrets/checklist/integration-vault/vault-identity.env`
  (mode `0600`, UID/GID `65529:65529`, outside git), run
  `integration_edge.py init-vault /srv/appdata/.secrets/checklist/integration-vault <slot>`,
  and start `--profile integrations-vault` (`checklist-integration-vault-1`).
  The adapter translates `GET /v1/secrets/<name>` to Infisical Universal Auth
  with `Cache-Control: no-store` and redacted JSON audit logs.

### PostgreSQL connections, Gitea webhooks and GitHub write exception

- **PostgreSQL `max_connections >= 64`:** Live Nalgrove previously ran at
  `max_connections = 50` (47 non-superuser slots, ~40 observed connections).
  `stacks/checklist/compose.yml` raises `max_connections=64` (61 non-superuser
  slots) as a prerequisite before enabling `checklist-server`'s dedicated
  4-connection `integration_pool`. Because `compose.yml` and `host/app-access.nft`
  are pinned in `prepare-object-release.py` (`PUBLIC_PINS`) and `web_release.py`
  (`PROFILE_FILES`), roll out the Fleet update in a planned window and re-stamp
  and qualify a standalone web release before activating `checklist-integration-edge`.
- **Gitea webhook allowlist (`CL-754`):** Fleet's `stacks/gitea/init.sh` sets
  `[webhook] ALLOWED_HOST_LIST = checklist.${DOMAIN}` and
  `SKIP_TLS_VERIFY = false` (no other webhook host is opened). `stacks/gitea/entrypoint.sh`
  already combines `/run/fleet/ca.pem` (Fleet CA) into `SSL_CERT_FILE`, and
  `host/app-access.nft` admits `@GITEA_EGRESS_BRIDGE@` in `checklist_api_sources`
  to reach `https://checklist.${DOMAIN}:8443/v1/integrations/webhooks/gitea/{link_id}`.
- **GitHub issue-write exception:** Fleet's `stacks/ai-agents/shared/AGENTS.md`
  records the narrow dated owner exception (19 December 2026: *"For git I
  primarily want to support github"*): only the Checklist service, through its
  own GitHub App or configured token, may comment on, close or reopen GitHub
  issues of linked repos; agents still never write to GitHub with `git` or `gh`.

### Deploy runner, Uptime Kuma and live probes

- **Deploy runner:** `deploy_build.py`, `deploy_common.py`, `deploy_runner.py`,
  `deploy_switch.sh` and `manage.sh` build (when the release exports
  `checklist-integration-edge`), install at mode `0555`, verify secret custody,
  start `--profile integrations`, run `--probe-health` and check
  `severe_log_count=0` during switches, and stop `integration-edge` cleanly on
  fence/rollback.
- **Web edge & route-set probes:** `web-active.caddy.tmpl` (`@M4@`) allows
  `GET /v1/integrations` with closed `limit` (`1..50`) and `cursor` parameters
  while unconditionally returning `403` on `/v1/integrations/credentials/*`,
  `/v1/integrations/app-flow/*`, `/v1/integrations/webhooks/*`,
  `/v1/commands/integration_*` and `/internal/*`.
  Run `stacks/checklist/probe-integration-routes.py` after deploy to verify the
  Client API (`:8443`), Web (`:8444`) and Maintenance (`:443`) route-set and
  browser-token `403` refusals.
- **Uptime Kuma & §8.4 log filtering:** `manage.sh monitors` registers the 8th
  push monitor `"Checklist integration edge"` (`7200 s` interval, `122`-beat
  resend, default notifications). Install `checklist-integration-edge-probe.{service,timer}`
  to run `manage.sh integration-edge-probe --push` every minute (container
  liveness, authenticated `--probe-health` readiness and §8.4 log-boundary check).
- **Live egress/SSRF verification:** Once `checklist-integration-edge-1` is live
  on Nalgrove, run `sudo /opt/fleet/stacks/checklist/probe-integration-edge-egress.sh`
  to prove public HTTPS 443 and Fleet Gitea succeed while non-443 ports, LAN,
  host services, Docker bridges, Tailscale CGNAT, metadata `169.254.169.254`,
  reverse `edge -> server` connections, and `checklist-server` internet egress
  are all refused.
