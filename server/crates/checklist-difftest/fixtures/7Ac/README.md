# 7Ac independent move verification

Use Python 3.11 or newer and isolated synthetic fixtures for local checks.

```sh
PYTHONPATH=server/crates/checklist-difftest/src/move_verify \
  python3 -B -m unittest discover -s server/crates/checklist-difftest/fixtures/7Ac
```

The Rust gate provisions fictional PostgreSQL and Garage inputs for the
destination cases when the disposable L2 services are configured.

## Private operator flow

Invoke `move_verify/cli.py rehearse --profile /absolute/private/profile.json`
on a copy of the newest protected Swift backup. Use `cutover` only for the
authorized offline move. The operator keeps legacy processes stopped and
production traffic and workers disconnected until the driver publishes its durable cutover record.

The profile supplies an absolute owner-private `scratch` workspace,
`preserved.root`, and `commands` mapping each hook below to an argument
vector. Optional `preserved.database` defaults to `checklist.sqlite`.
Set `preserved.managed_prefix` to `managed/` when the files are under that
directory. An owned copy whose SQLite rows retain original absolute paths
can set `preserved.source_root` to the verified original root from the backup.
The workspace must be below `~/Library/Application Support/Checklist Move` on
the Mac or `/srv/appdata/checklist/move` on Nalgrove. The workspace and source
use native APFS on macOS and ext4 for the Linux fixture, and must be disjoint
by file identity. The first
`source_offline` check and source baseline run before the attempt path exists.

Give the driver the isolated mover PostgreSQL login through libpq. The driver
uses read-only transactions. Pin the non-login service role as `service_role`
and the SHA-256 from `schema_audit.acl_digest` on a reviewed installation with
deployment grants as `schema_acl_sha256`. The pin includes the current database's
ACL, relevant role attributes, membership options and effective inherited and
`SET ROLE` privileges. Regenerate the pin from the reviewed deployment before
using this verifier. The mover must be able to assume the
service role for the read smoke test. Review and pin the event parent's table
defaults together with the other deployment grants. Every monthly event
partition uses that owner and the global and schema table defaults in the pin.
The mover must be able to set `synchronous_commit=on`. Keep `fsync` and
`full_page_writes` enabled. The private importer sets synchronous commit in its
transactions. Both SQL clients clear inherited statement, transaction, idle and
transport timer overrides at login and locally. The mover retains the startup
admission lock deadline. The mover and verifier pin PostgreSQL text rendering and
input settings at connection startup so the proof uses one representation.
If the mover uses a separate login, it needs permission to assume the parent
owner's role for partition creation. The owner role needs `CREATE` on the schema.
Both the driver through the AWS SDK and
the private importer use the audited mover's Garage key.
Keep credentials in private files. Hook stdout contains a bounded JSON object.

| Hook | Effect and required output |
|---|---|
| `source_offline` | Check the service manager and SQLite state. Return `stopped: true`, `launch_agent_disabled: true` and `checkpointed: true`. Rehearsals also require `newest_protected_backup_copy: true`. Optionally return the same-host monotonic stop time in `offline_since.monotonic_ns` and its UTC wall time in `offline_since.wall_utc`. The driver checks the filesystem independently. |
| `capture` | Produce the protected filesystem-inclusive capture and an out-of-store fence marker in the supplied paths. Normalize the copy's SQLite header. Return `protected_capture_verified: true`. |
| `export` | Run the private exporter with the exact capture and fence. Create the supplied bundle path as a new directory. |
| `preflight_import` | Run the pinned `checklist-server move-import preflight --bundle … --manifest-sha256 …` with the supplied bundle path and digest. Return its JSON receipt. This hook runs before provisioning and needs no destination services or credentials. |
| `provision` | Initialize fresh PostgreSQL storage and create an empty Garage bucket. Return the exact `attempt`, `service_stopped: true` from checking the runtime, the Garage creation response ID as `created_bucket_id`, the writer's `mover_access_key_id` and the native GetBucketInfo result as `garage_bucket`. Write the supplied `MOVE_VERIFY_GARAGE_PROBE` as bytes at `system/move-preflight/<nonce>` using the mover key. Include the native InspectObject result as `garage_probe`. Return a `destination` with `server`, `incarnation`, `build`, `endpoint`, `bucket` and `region`. The driver verifies and deletes the probe before import. Keep the service stopped and workers and ingress disabled. |
| `garage_durability` | Use `move_verify/garage_durability.py --container checklist-garage-1` on the Garage host. Forward `MOVE_VERIFY_GARAGE_BUCKET_ID`, `MOVE_VERIFY_ATTEMPT` and the command's standard streams. With Checklist stopped the helper checks the configured binds, recreates only Garage, and records the new container and process. It holds both filesystem descriptors and the pidfd. It returns a receipt at preflight and for `after_probe`, `before_readback`, `after_readback` and `before_promotion`. The final receipt follows validation and a flush of both ext4 backing paths. The driver requires all receipts and a clean exit. |
| `db_import` | Run the private operator's `project` path. Forward its exact invocation receipt. Measurements are optional observations. |
| `begin_verification` | Run `checklist-server move-import ... begin-verification`. Forward the supplied `--verifier-build` and the operator's registration JSON. |
| `promote` | Cutover only. Invoke the private operator with the approved fence, `signed-verification.json` and `owner-approval.json`. Enrollment uses the pinned owner keys and commits in the same transaction as promotion. Keep traffic and workers disconnected through the independent delta check. |
| `discard` | Idempotently remove the isolated resources for the exact attempt, including incomplete Garage uploads. If it exists, check ownership and that no semantic write or external effect was admitted before removing it. Return the exact `attempt` and `discarded: true`. A refusal leaves the attempt for operator resolution. |

Mover hooks receive `MOVE_VERIFY_WORK`, `MOVE_VERIFY_ATTEMPT`,
`MOVE_VERIFY_PHASE`, `MOVE_VERIFY_PRESERVED`, capture and bundle paths,
and the fence and manifest SHA-256 once available. Import also receives the
fresh UUID in `MOVE_VERIFY_INVOCATION`. Hooks run synchronously while the
workspace lock stays held. Use one workspace for each isolated destination
configuration and retain its profile for cleanup after interruption.
S5 requires `CHECKLIST_3I_SCRATCH` on a disposable ext4 mount below
`/srv/appdata/checklist/move` and the JSON command array in
`CHECKLIST_7AC_GARAGE_DURABILITY_HOOK`. In the isolated Garage environment,
provide the rendered bind paths and enable both Garage fsync flags. Give the
scenario its own deployment and bucket. The service gate runs S5 in a separate
lease when the selection includes other scenarios and reuses the same built
test executable.
Set `owner_confirmation_url` to the independent HTTPS signer and optionally
set `owner_confirmation_ca` to its trust file. The driver POSTs only the signed
proof and accepts a signed JSON owner decision. The signer has its own identity
and does not share mover credentials, filesystem access or private network
routes. The approval digest covers the canonical request without its newline.
The request binds the decision to this attempt, manifest and graph. The
decision's legacy signed `expires_at` field has no effect on promotion.

Cutover also needs `verifier_key` as the private P-256 signing key path, and
`owner` with the expected `device`, `principal`, uncompressed hexadecimal `signing_key` and
`recovery_key`. Enrollment creates generation 1. The private operator profile
uses `cutover_owner` with the same device and principal and absolute public
`signing_key_file` and `recovery_key_file`. It also pins the independent
verifier public key. The driver checks pristine authority before promotion and
verifies the new owner state, signing binding and key afterward. Worker re-enrollment and continuity links use
their ordinary authority checks after cutover.

A failed move loses its attempt and target. When interruption prevents cleanup,
the next invocation runs the same discard hook before creating a new attempt.
It syncs the attempt directory before checking the records. Discard syncs the
removal of the completion witness before dropping the target and removes local
files after the drop.
Rehearsal writes a timing summary only after discarding its isolated destination.
A successful cutover keeps `cutover.json`, `cutover.fsync.json` and signed
evidence in the private attempt directory. After the workspace lock releases,
route production only to the exact target identified by both records. The
run log reports elapsed and stop-to-durable time when available. A cutover
retry rechecks the destination object inventory and bytes before reporting a
completed attempt. It leaves the elapsed clocks unset.

S5 needs the Python S3 SDK, `psql`, and access to the isolated Garage v2 admin
listener via `CHECKLIST_MOVE_FIXTURE_GARAGE_ADMIN` and
`CHECKLIST_MOVE_FIXTURE_GARAGE_ADMIN_TOKEN_FILE`. Its dedicated Garage fixture
starts with no `checklist-managed` bucket. S5 creates that bucket during the
run, then uses it for the assembled attachment read.

For standalone source validation of an already sealed export, run
`cli.py verify-source --profile /absolute/private/source.json` with `scratch`,
`capture`, `fence`, `fence_sha256`, `bundle` and `manifest_sha256`.
